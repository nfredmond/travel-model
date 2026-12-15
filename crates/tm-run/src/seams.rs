//! Students whose kind of school has no enrollment in the region.
//!
//! A county with no college (or no high school) in the NCES data has
//! university (or high school) students with nowhere to go. ActivitySim
//! stops location choice with "No destination with available size terms";
//! with the engine's no-destination option the students get no school zone,
//! but the coordinated daily activity pattern can still give them a
//! mandatory day, and mandatory tour frequency then has no alternative
//! (every school tour is unavailable without a school zone), which stops
//! the run too.
//!
//! The run settles this before the demand model: their school lies outside
//! the region, and external travel is not modeled yet, so inside the region
//! they are modeled as non-students. The engine itself decides who they are:
//! a probe runs `initialize_landuse` and `initialize_households` on the
//! inputs, which annotates each person's `school_segment` and builds the
//! school size table; every segment whose size is zero in every zone is
//! empty. Each such person gets `pstudent` 3 (not attending) and a person
//! type by employment: full-time worker (1) or part-time worker (2) when
//! employed, retired (5) at 65 or older, otherwise non-working adult (4).
//! Their original values stay in `inputs/persons.csv` as `ptype_synthesized`
//! and `pstudent_synthesized`, and the count by segment is kept in
//! `work/state/students_recoded.json`, so a resumed run still lists the
//! change. The person-type rule is this program's
//! judgment; MTC's person types have no non-student category for a high
//! school age person, so a teenager recoded this way is modeled with a
//! non-working adult's behavior.

use std::collections::BTreeMap;

use tm_abm::los::SkimStore;
use tm_abm::pack::Pack;
use tm_abm::pipeline::Pipeline;

use crate::context::{RunContext, read_file, read_json, write_file, write_json};
use crate::skims::SkimSet;
use crate::{Result, RunError, Stage};

/// The change to the donor model's inputs that a recode is, for the run's
/// list of changes.
pub fn recode_change(segment: &str, persons: usize) -> String {
    format!(
        "Students recoded: {persons} persons the population builder made {segment} students are modeled as non-students (pstudent 3, and a person type by employment), because the region has no {segment} enrollment and travel to schools outside it is not modeled. Their synthesized values stay in inputs/persons.csv as ptype_synthesized and pstudent_synthesized."
    )
}

/// Recodes students with no school of their kind in the region. Does
/// nothing when every school segment has enrollment. Returns (segment,
/// persons) recoded, by this call or by an earlier one on the same inputs.
pub fn students_without_school(
    ctx: &mut RunContext<'_>,
    skims: &SkimSet,
) -> Result<Vec<(String, usize)>> {
    let stage = Stage::FeedbackLoop;
    let path = ctx.paths.inputs.join("persons.csv");
    let text = read_file(&path)?;
    let e = |m: tm_abm::Error| RunError::stage(stage, format!("checking school enrollment: {m}"));
    {
        let mut r = csv::ReaderBuilder::new().from_reader(text.as_slice());
        let h = r.headers().map_err(|er| RunError::io(&path, er))?;
        if h.iter().any(|c| c == "ptype_synthesized") {
            // Recoded by an earlier attempt of this run: what it recoded is
            // on record.
            return Ok(read_json(&ctx.state_path(RECORD)).unwrap_or_default());
        }
    }
    let pack = Pack::open(&ctx.opts.pack_dir).map_err(e)?;
    let config = pack
        .config_with_overrides(&[ctx.paths.configs_override()])
        .map_err(e)?;
    let school = config.model_settings("school_location.yaml").map_err(e)?;
    let segment_ids: Vec<(String, i64)> = match school.get("SEGMENT_IDS").and_then(|v| v.as_map()) {
        Some(m) => m
            .iter()
            .filter_map(|(k, v)| Some((k.as_str()?.to_string(), v.as_i64()?)))
            .collect(),
        None => {
            return Err(RunError::stage(
                stage,
                "school_location.yaml has no SEGMENT_IDS",
            ));
        }
    };
    let mut p = Pipeline::new(config, std::slice::from_ref(&ctx.paths.inputs)).map_err(e)?;
    let labels = p.time_periods().labels.clone();
    p.set_skims(SkimStore::load(skims, &labels).map_err(e)?);
    p.run_model("initialize_landuse").map_err(e)?;
    p.run_model("initialize_households").map_err(e)?;
    let size = p.table("school_destination_size").map_err(e)?;
    let mut empty: Vec<(String, i64)> = Vec::new();
    for (name, id) in &segment_ids {
        let total: f64 = size
            .column(name)
            .ok()
            .and_then(|c| c.to_f64())
            .map(|v| v.iter().sum())
            .ok_or_else(|| {
                RunError::stage(stage, format!("the school size table has no {name} column"))
            })?;
        if total <= 0.0 {
            empty.push((name.clone(), *id));
        }
    }
    if empty.is_empty() {
        return Ok(Vec::new());
    }
    let persons = p.table("persons").map_err(e)?;
    let seg = persons
        .column("school_segment")
        .ok()
        .and_then(|c| c.to_i64())
        .ok_or_else(|| RunError::stage(stage, "persons have no school_segment"))?;
    let mut who: BTreeMap<i64, String> = BTreeMap::new();
    for (r, s) in seg.iter().enumerate() {
        if let Some((name, _)) = empty.iter().find(|(_, id)| id == s) {
            who.insert(persons.index()[r], name.clone());
        }
    }
    drop(p);

    // The warning and the record first, then persons.csv, each written whole:
    // a run stopped between them recodes again from the unchanged file.
    let (out, counts) = recode_students(&text, &who).map_err(|m| RunError::stage(stage, m))?;
    let list: Vec<(String, usize)> = counts.into_iter().collect();
    for (seg, n) in &list {
        ctx.warning(
            "students-outside",
            format!(
                "The region has no {seg} enrollment, so {n} persons the population builder made {seg} students have no school in the region. The model assumes they attend school elsewhere and omits their school trips. For other activities, it uses nonstudent status (pstudent 3) and a person type by employment (full-time or part-time worker when employed, retired at 65 or older, otherwise non-working adult). Their synthesized person type and student status stay in inputs/persons.csv as ptype_synthesized and pstudent_synthesized. The engine decided who they are (school_segment after initialize_households) and which segments are empty (the school size table). This rule is this program's judgment."
            ),
        );
    }
    write_json(&ctx.state_path(RECORD), &list)?;
    write_file(&path, out)?;
    Ok(list)
}

/// The file under `work/state/` that keeps who was recoded.
const RECORD: &str = "students_recoded.json";

/// Person type for a student recoded as a non-student, by employment
/// (`pemploy` 1 full-time, 2 part-time) and age.
pub fn non_student_ptype(pemploy: &str, age: i64) -> &'static str {
    match pemploy {
        "1" => "1",
        "2" => "2",
        _ if age >= 65 => "5",
        _ => "4",
    }
}

/// Rewrites persons CSV text (whose last column is `model_status`): the
/// persons in `who` (person ID to segment) get `pstudent` 3 and a
/// non-student person type; every row gets `ptype_synthesized` and
/// `pstudent_synthesized` before `model_status`. Returns the text and the
/// count by segment.
pub fn recode_students(
    text: &[u8],
    who: &BTreeMap<i64, String>,
) -> std::result::Result<(Vec<u8>, BTreeMap<String, usize>), String> {
    let mut r = csv::ReaderBuilder::new().from_reader(text);
    let header = r.headers().map_err(|e| e.to_string())?.clone();
    let col = |n: &str| {
        header
            .iter()
            .position(|h| h == n)
            .ok_or_else(|| format!("persons.csv has no {n} column"))
    };
    let (ci, ca, ce, ct, cs) = (
        col("PERID")?,
        col("age")?,
        col("pemploy")?,
        col("ptype")?,
        col("pstudent")?,
    );
    let status = col("model_status")?;
    if status + 1 != header.len() {
        return Err("model_status is not the last column of persons.csv".into());
    }
    let mut w = csv::Writer::from_writer(Vec::new());
    let mut out_header: Vec<&str> = header.iter().take(status).collect();
    out_header.extend(["ptype_synthesized", "pstudent_synthesized", "model_status"]);
    w.write_record(&out_header).map_err(|e| e.to_string())?;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for rec in r.records() {
        let rec = rec.map_err(|e| e.to_string())?;
        let mut f: Vec<String> = rec.iter().map(str::to_string).collect();
        let (pt, ps) = (f[ct].clone(), f[cs].clone());
        let id: i64 = f[ci]
            .parse()
            .map_err(|_| format!("persons.csv has a bad PERID {}", f[ci]))?;
        if let Some(seg) = who.get(&id) {
            let age: i64 = f[ca].parse().unwrap_or(0);
            f[ct] = non_student_ptype(&f[ce], age).to_string();
            f[cs] = "3".to_string();
            *counts.entry(seg.clone()).or_default() += 1;
        }
        let model_status = f[status].clone();
        f.truncate(status);
        f.push(pt);
        f.push(ps);
        f.push(model_status);
        w.write_record(&f).map_err(|e| e.to_string())?;
    }
    Ok((w.into_inner().map_err(|e| e.to_string())?, counts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recoded_students_keep_their_synthesized_values() {
        let text = b"PERID,household_id,age,pemploy,pstudent,ptype,model_status\n\
1,1,20,3,2,3,st\n\
2,1,22,2,2,3,st\n\
3,2,67,3,2,3,st\n\
4,2,16,3,1,6,st\n\
5,3,40,1,3,1,st\n";
        let mut who = BTreeMap::new();
        for (id, seg) in [
            (1, "university"),
            (2, "university"),
            (3, "university"),
            (4, "highschool"),
        ] {
            who.insert(id, seg.to_string());
        }
        let (out, counts) = recode_students(text, &who).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "PERID,household_id,age,pemploy,pstudent,ptype,ptype_synthesized,pstudent_synthesized,model_status\n\
1,1,20,3,3,4,3,2,st\n\
2,1,22,2,3,2,3,2,st\n\
3,2,67,3,3,5,3,2,st\n\
4,2,16,3,3,4,6,1,st\n\
5,3,40,1,3,1,1,3,st\n"
        );
        assert_eq!(counts["university"], 3);
        assert_eq!(counts["highschool"], 1);
    }
}
