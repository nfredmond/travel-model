//! Regional use of ActivitySim's optional school escorting model.
//! The pack keeps the source behavior for comparison. Regional runs
//! override the treatment of a trip with an empty passenger list.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tm_core::table::{Column, Table};

use crate::{Result, RunError, Stage, tables::cell};

pub const KEY: &str = "school_escorting";
pub const FILE: &str = "trip_mode_choice_annotate_trips_preprocessor.csv";
pub const TEXT: &str = "Estimate school drop-offs and pickups by household members. ActivitySim's MTC extended example considers up to three students under 16 and two adults per household. The coefficients are borrowed and uncalibrated. The source does not identify the survey year. The model groups schools into zones and uses morning driving times for both directions.";
pub const CORRECTION: &str = "The regional model counts an empty school passenger list as zero children. The original expression counts one child, which rules out driving alone even on unrelated trips.";
pub const CONFLICT: &str = "Run school escorting separately from household vehicles and hybrid work. These options change the same model files, and a combined model has not been tested.";

const SOURCE: &str =
    "num_escortees,df.escort_participants.fillna('').apply(lambda x: len(x.split('_')))";
const REGIONAL: &str = "_participant_count,df.escort_participants.fillna('').apply(lambda x: len(x.split('_')))\n,num_escortees,\"np.where(df.escort_participants.fillna('') == '', 0, _participant_count)\"";

/// Only the source expression checked against the reference can be replaced.
/// A different donor must state its own treatment of empty passenger lists.
pub fn write_override(pack_dir: &Path, out: &Path) -> Result<()> {
    let dir = tm_abm::pack::Pack::open(pack_dir)
        .and_then(|p| p.option_dir(KEY))
        .map_err(|e| RunError::stage(Stage::FeedbackLoop, e))?;
    let source = dir.join(FILE);
    let text = std::fs::read_to_string(&source)
        .map_err(|e| RunError::io(&source, e))?
        .replace("\r\n", "\n");
    if text.matches(SOURCE).count() != 1 {
        return Err(RunError::stage(
            Stage::FeedbackLoop,
            format!(
                "The school passenger count in {FILE} has changed. Select the original model pack or turn off school escorting."
            ),
        ));
    }
    crate::context::write_file(&out.join(FILE), text.replace(SOURCE, REGIONAL))
}

/// The raw table has a zero-based row number that restarts in every
/// batch. Use ActivitySim's household-based bundle ID for the export.
pub fn results_table(raw: &Table) -> std::result::Result<Table, String> {
    let ids = if raw.is_empty() {
        vec![]
    } else {
        raw.column("bundle_id")
            .map_err(|e| e.to_string())?
            .to_i64()
            .ok_or("School escort bundle IDs must be integers")?
    };
    let mut t = Table::new("escort_bundles", "bundle_id", ids);
    for name in [
        "household_id",
        "home_zone_id",
        "school_escort_direction",
        "escort_type",
        "chauf_id",
        "chauf_tour_id",
        "num_escortees",
        "escortees",
        "school_destinations",
        "school_tour_ids",
    ] {
        // The source omits the chauffeur's tour column in an empty batch.
        let col = if raw.is_empty() && name == "chauf_tour_id" {
            Column::F64(vec![])
        } else {
            raw.column(name).map_err(|e| e.to_string())?.clone()
        };
        t.set(name, col).map_err(|e| e.to_string())?;
    }
    Ok(t)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscortStats {
    pub households: usize,
    pub students: usize,
    pub drop_offs: usize,
    pub pickups: usize,
    pub students_to_school: usize,
    pub students_from_school: usize,
    pub dedicated: usize,
    pub on_another_tour: usize,
}

/// One bundle represents one adult accompanying one or more children in
/// one direction. Count students once for the day and once per direction.
pub fn summarize(t: &Table) -> std::result::Result<EscortStats, String> {
    let col = |name| t.column(name).map_err(|e| e.to_string());
    let hh = col("household_id")?;
    let children = col("escortees")?;
    let sizes = col("num_escortees")?;
    let directions = col("school_escort_direction")?;
    let kinds = col("escort_type")?;
    let mut stats = EscortStats::default();
    let mut households = BTreeSet::new();
    let mut students = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for (r, &id) in t.index().iter().enumerate() {
        if !seen.insert(id) {
            return Err(format!("Duplicate school escort group {id}"));
        }
        households.insert(cell(hh, r));
        let ids = cell(children, r);
        let n = ids.split('_').filter(|x| !x.is_empty()).count();
        if n == 0 || n.to_string() != cell(sizes, r) {
            return Err(format!(
                "School escort group {id} has an inconsistent student count"
            ));
        }
        for child in ids.split('_').filter(|x| !x.is_empty()) {
            students.insert(child.to_owned());
        }
        match cell(directions, r).as_str() {
            "outbound" => {
                stats.drop_offs += 1;
                stats.students_to_school += n;
            }
            "inbound" => {
                stats.pickups += 1;
                stats.students_from_school += n;
            }
            d => {
                return Err(format!(
                    "Unexpected school escort direction {d} for group {id}"
                ));
            }
        }
        match cell(kinds, r).as_str() {
            "pure_escort" => stats.dedicated += 1,
            "ride_share" => stats.on_another_tour += 1,
            k => return Err(format!("Unexpected school escort type {k} for group {id}")),
        }
    }
    stats.households = households.len();
    stats.students = students.len();
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_shared_rides_count_students_and_directions_separately() {
        let mut t = Table::new("escort_bundles", "bundle_id", vec![11, 12, 21]);
        t.set("household_id", Column::I64(vec![1, 1, 2])).unwrap();
        t.set("num_escortees", Column::I64(vec![2, 1, 1])).unwrap();
        for (key, values) in [
            ("escortees", ["5_6", "6", "9"]),
            (
                "school_escort_direction",
                ["outbound", "inbound", "outbound"],
            ),
            ("escort_type", ["pure_escort", "ride_share", "pure_escort"]),
        ] {
            t.set(
                key,
                Column::Str(values.into_iter().map(|v| Some(v.to_owned())).collect()),
            )
            .unwrap();
        }
        assert_eq!(
            summarize(&t).unwrap(),
            EscortStats {
                households: 2,
                students: 3,
                drop_offs: 2,
                pickups: 1,
                students_to_school: 3,
                students_from_school: 1,
                dedicated: 2,
                on_another_tour: 1,
            }
        );
        assert_eq!(summarize(&t.take(&[])).unwrap(), EscortStats::default());
        assert!(
            summarize(&t.take(&[0, 0]))
                .unwrap_err()
                .contains("Duplicate")
        );
        t.set("num_escortees", Column::I64(vec![1, 1, 1])).unwrap();
        assert!(summarize(&t).unwrap_err().contains("inconsistent"));
    }
}
