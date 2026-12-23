//! Bind measurements and pairing keys to the same verified files.
//! Load one study at a time. Only small records survive across studies.

use super::{Frame, Measurement, Run, Study, problem};
use crate::{Result, RunError, adjust, context::read_file, outputs::verify_manifest};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};
use tm_check::traffic::{self, CountSection};
use tm_data::sha256::sha256_hex;

#[derive(Deserialize)]
struct Comparisons {
    comparisons: Vec<tm_check::Comparison>,
    traffic_detail: Option<Traffic>,
}

#[derive(Deserialize)]
struct Traffic {
    count_sections: Vec<CountSection>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Source {
    dataset_id: String,
    vintage: String,
    sha256: String,
    size_bytes: u64,
}

fn signature(value: &impl Serialize) -> Result<String> {
    let data = serde_json::to_vec(value).map_err(|_| problem("Invalid comparison record."))?;
    Ok(sha256_hex(&data))
}

struct Verified<'a> {
    path: &'a Path,
    hashes: BTreeMap<&'a str, &'a str>,
}

impl Verified<'_> {
    fn hash(&self, name: &str) -> Result<&str> {
        self.hashes
            .get(name)
            .copied()
            .ok_or_else(|| problem(format!("The study lacks verified {name}.")))
    }

    fn read<T: DeserializeOwned>(&self, name: &str) -> Result<T> {
        let path = self.path.join(name);
        let expected = self.hash(name)?;
        let bytes = read_file(&path)?;
        if sha256_hex(&bytes) != expected {
            return Err(problem(format!("{name} changed during the comparison.")));
        }
        serde_json::from_slice(&bytes).map_err(|e| RunError::io(&path, e))
    }

    fn sources(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Ledger {
            records: Vec<Source>,
        }
        #[derive(Deserialize)]
        struct Provenance {
            ledger: Ledger,
        }
        let mut records = self.read::<Provenance>("provenance.json")?.ledger.records;
        if records.is_empty()
            || records.iter().any(|r| {
                r.dataset_id.is_empty()
                    || r.vintage.is_empty()
                    || r.sha256.len() != 64
                    || !r.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            return Err(problem("Missing source identity, vintage or checksum."));
        }
        records.sort();
        signature(&records)
    }

    fn inputs(&self) -> Result<String> {
        for name in [
            "inputs/households.csv",
            "inputs/persons.csv",
            "inputs/land_use.csv",
            "inputs/zone_connectors.csv",
            "inputs/skims_summary.csv",
        ] {
            self.hash(name)?;
        }
        let inputs: BTreeMap<_, _> = self
            .hashes
            .iter()
            .filter(|(name, _)| {
                name.starts_with("inputs/") && !name.starts_with("inputs/adjusted_constants/")
            })
            .collect();
        signature(&inputs)
    }
}

type Measures = BTreeMap<String, Measurement>;

#[test]
fn missing_transit_group_needs_a_complete_inventory_to_establish_zero() {
    use serde_json::json;
    let share = |summary: &Value| {
        let mut m = Measures::new();
        outcomes(summary, &mut m);
        m["transit_share_pct"].value
    };
    let zero = json!({"totals":{"person_trips":100}, "mode_shares":{
        "person_trips":{"drive_alone":0.9,"walk":0.1},
        "person_trips_by_mode":{"DRIVEALONEFREE":90,"WALK":10}}});
    assert_eq!(share(&zero), Some(0.));
    for invalid in [
        Value::Null,
        json!({}),
        json!({"WALK":99}),
        json!({"WALK":101}),
        json!({"WALK":101,"BIKE":-1}),
        json!({"WALK":99,"WALK_LOC":1}),
        json!({"DRIVE_LOC":100}),
        json!({"":100}),
        json!({"WALK":"100"}),
    ] {
        let mut broken = zero.clone();
        broken["mode_shares"]["person_trips_by_mode"] = invalid;
        assert_eq!(share(&broken), None, "{broken}");
    }
    for total in [Value::Null, json!(0), json!(-1)] {
        let mut broken = zero.clone();
        broken["totals"]["person_trips"] = total;
        assert_eq!(share(&broken), None);
    }
    for inconsistent in [
        json!(null),
        json!({"drive_alone":0.9, "transit":null}),
        json!({"drive_alone":1.0}),
        json!({"drive_alone":0.9,"walk":0.1,"transit":0.02}),
    ] {
        let mut broken = zero.clone();
        broken["mode_shares"]["person_trips"] = inconsistent;
        assert_eq!(share(&broken), None, "{broken}");
    }
}

fn outcomes(summary: &Value, measures: &mut Measures) {
    let totals = &summary["totals"];
    for (key, unit) in [
        ("trips_per_person", "trips per person"),
        ("average_trip_miles", "miles"),
        ("road_demand_vehicle_trips_daily", "vehicles"),
        (
            "vehicle_miles_daily_assigned_inside_region",
            "vehicle miles",
        ),
        (
            "vehicle_miles_daily_assigned_inside_region_residents",
            "vehicle miles",
        ),
    ] {
        measures.insert(
            key.into(),
            Measurement {
                unit,
                value: totals[key].as_f64().filter(|v| *v >= 0.),
                target: None,
            },
        );
    }
    let share = crate::outputs::transit_share(summary);
    measures.insert(
        "transit_share_pct".into(),
        Measurement {
            unit: "percentage points",
            value: share.map(|v| 100. * v),
            target: None,
        },
    );
}

fn target_gaps(check: &Comparisons, adj: &Value, measures: &mut Measures) -> Result<()> {
    let mut m = adjust::Measures::default();
    let mut sources = BTreeMap::new();
    for comparison in &check.comparisons {
        match comparison.key.as_str() {
            "vehicles_available" => m.auto = adjust::auto_shares(comparison).unwrap_or_default(),
            "commute_mode" => m.mode = adjust::mode_shares(comparison).unwrap_or_default(),
            "commute_distance" => m.distance = adjust::distance_means(comparison).ok(),
            _ => continue,
        }
        if sources
            .insert(comparison.key.as_str(), adjust::dated_target(comparison))
            .is_some()
        {
            return Err(problem("The study has duplicate target comparisons."));
        }
    }
    let fit = adjust::fit::assess(&m);
    // In particular, a legacy study can contain observations refreshed
    // after the fit. Use a gap only when the original pair agrees.
    let original = adjust::fit::from_saved_summary(adj);
    for (i, row) in fit.rows.iter().enumerate() {
        let source = sources.get(row.group).and_then(|s| s.as_deref());
        let comparable = source.is_some()
            && (adj.is_null()
                || (adjust::saved_source(adj, row.group) == source
                    && original.as_ref().is_some_and(|f| {
                        let prior = &f.final_loop.rows[i];
                        prior.difference.is_some()
                            && prior.target == row.target
                            && prior.model == row.model
                    })));
        let unit = if row.group == "commute_distance" {
            "percent"
        } else {
            "percentage points"
        };
        measures.insert(
            format!("gap.{}.{}", row.group, row.key),
            Measurement {
                unit,
                target: row.target.zip(source.map(str::to_owned)),
                value: row.difference.filter(|_| comparable).map(f64::abs),
            },
        );
    }
    Ok(())
}

fn traffic_frame(check: &mut Comparisons, measures: &mut Measures) -> Result<(String, usize)> {
    let sections = check
        .traffic_detail
        .as_mut()
        .map(|t| t.count_sections.as_mut_slice())
        .unwrap_or_default();
    let eligible: Vec<_> = sections
        .iter()
        .filter(|s| s.direct_model_input == Some(false) && s.compared())
        .collect();
    let n = eligible.len();
    let values = (!eligible.is_empty()).then(|| traffic::measures(&eligible));
    for (key, v) in [
        (
            "hpms_vmt_difference_pct",
            values.as_ref().map(|v| v.vmt_difference_pct),
        ),
        ("hpms_percent_rmse", values.as_ref().map(|v| v.pct_rmse)),
    ] {
        measures.insert(
            key.into(),
            Measurement {
                value: v.filter(|v| v.is_finite()),
                unit: "percentage points",
                target: None,
            },
        );
    }
    // Keep section identity, coverage, observed volumes, direct use and
    // availability in the digest. Only the modeled volumes can change.
    for section in sections.iter_mut() {
        section.model_volume = section.model_volume.map(|_| 0.);
    }
    Ok((signature(&sections)?, n))
}

pub(super) fn read(path: &Path) -> Result<Study> {
    let (verified, manifest, manifest_sha256) = verify_manifest(path, false)?;
    let mut hashes = BTreeMap::new();
    for item in manifest["files"].as_array().expect("verified inventory") {
        let name = item["path"].as_str().expect("verified path");
        hashes.insert(name, item["sha256"].as_str().expect("verified hash"));
    }
    let files = Verified { path, hashes };
    let mut run: Value = files.read("run.json")?;
    let summary: Value = files.read("summary.json")?;
    let seed = run["seed"]
        .as_u64()
        .filter(|_| run["seed"] == summary["seed"])
        .ok_or_else(|| problem("Missing or inconsistent seed."))?;
    let counties: Vec<String> = serde_json::from_value(run["counties"].clone())
        .map_err(|_| problem("Missing county codes."))?;
    if counties.is_empty() || run["counties"] != summary["region"]["counties"] {
        return Err(problem("Missing or inconsistent county codes."));
    }
    let build = run["build"]
        .as_str()
        .filter(|b| !b.is_empty())
        .ok_or_else(|| problem("Missing engine build."))?
        .to_owned();
    let pack = run["model_pack"]["sha256_of_files"]
        .as_str()
        .filter(|s| s.len() == 64)
        .ok_or_else(|| problem("Missing model pack hash."))?
        .to_owned();
    let status = run["model_status"]
        .as_str()
        .expect("verified status")
        .to_owned();
    if !run["feedback"].is_object()
        || !run["include_private_schools"].is_boolean()
        || !run["run_key"].is_string()
    {
        return Err(problem("Incomplete model settings."));
    }
    let obj = run.as_object_mut().expect("verified run");
    for key in ["model_status", "seed", "run_key"] {
        obj.remove(key);
    }
    let adjustment = obj.remove("constant_adjustment");
    let adj = &summary["constant_adjustment"];
    if adjustment.is_some() != adj.is_object()
        || adjustment
            .as_ref()
            .is_some_and(|s| !s.is_object() || s != &adj["settings"])
        || adjustment.is_none()
            && files
                .hashes
                .keys()
                .any(|k| k.starts_with("inputs/adjusted_constants/"))
    {
        return Err(problem(format!(
            "Seed {seed}. The adjustment settings and saved results disagree."
        )));
    }
    let mut check: Comparisons = files.read("reality_check.json")?;
    let mut measures = BTreeMap::new();
    outcomes(&summary, &mut measures);
    target_gaps(&check, adj, &mut measures)?;
    let (hpms_frame, hpms_n) = traffic_frame(&mut check, &mut measures)?;
    let frame = Frame {
        build,
        counties,
        pack,
        settings: signature(&run)?,
        sources: files.sources()?,
        network: files.hash("inputs/network_links.csv")?.to_owned(),
        geography: files.hash("inputs/zone_crosswalk.csv")?.to_owned(),
        hpms_frame,
        hpms_n,
    };
    let convergence = &summary["convergence"];
    Ok(Study {
        frame,
        seed,
        inputs: files.inputs()?,
        adjustment,
        measures,
        run: Run {
            model_status: status,
            results_sha256: verified.results_sha256,
            manifest_sha256,
            converged: convergence["converged"].as_bool(),
            assignment_converged: convergence["assignment_converged"].as_bool(),
            feedback_stable: convergence["feedback_stable"].as_bool(),
        },
    })
}
