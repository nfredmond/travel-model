//! Show one observation role at a time. This protects against accidental
//! disclosure in the interface. Whoever supplies the CSV can still read it.

use super::{AppState, arg_str};
use serde_json::{Value, json};
use tm_run::counts::{self, Role};

impl AppState {
    /// Check the full file without reading a study or returning reserved values.
    pub(super) fn counts_prepare(&self, args: &Value) -> Result<Value, String> {
        let plan = counts::prepare(arg_str(args, "csv")?.as_bytes()).map_err(|e| e.to_string())?;
        let mut view = json!(plan);
        for (i, row) in plan.rows.iter().enumerate() {
            if row.role == Role::Holdout {
                view["rows"][i]["weekday_vehicles"] = Value::Null;
            }
        }
        Ok(view)
    }

    pub(super) fn run_counts(&self, args: &Value, save: bool) -> Result<Value, String> {
        let (dir, folder) = self.run_dir(args)?;
        if !folder.finished {
            return Err("Choose a finished study to compare weekday counts.".into());
        }
        let expected = arg_str(args, "expected_results_sha256")?;
        // Always compare both roles together. Otherwise links that share a
        // road or group could appear on opposite sides of the split.
        let report = counts::compare(
            &dir,
            arg_str(args, "csv")?.as_bytes(),
            arg_str(args, "csv_sha256")?,
            Some(expected),
        )
        .map_err(|e| e.to_string())?;
        let reserved = report
            .rows
            .iter()
            .filter(|r| r.count.role == Role::Holdout)
            .count();
        let reviewing = args["review_holdout"] == true;
        let mapping = args.get("map_role").is_some();
        let (bytes, hash) = Self::report_bytes(&report, args, save || mapping || reviewing)?;
        if mapping {
            let (role, name) = match arg_str(args, "map_role")? {
                "calibration" => (Role::Calibration, "weekday-calibration"),
                "holdout" if reviewing => (Role::Holdout, "weekday-holdout"),
                "holdout" => return Err("Review the holdout before using its map.".into()),
                _ => return Err("Choose either calibration or holdout links.".into()),
            };
            let layer = counts::geojson(&dir, &report, role).map_err(|e| e.to_string())?;
            if !save {
                return Ok(layer);
            }
            let bytes = serde_json::to_vec(&layer).map_err(|e| e.to_string())?;
            return Self::save_export(&dir, name, "geojson", &bytes);
        }
        if save {
            if reserved > 0 && !reviewing {
                return Err("Review the holdout before saving a report with both roles.".into());
            }
            return Self::save_export(&dir, "weekday-counts", "json", &bytes);
        }
        // This view is a subset. The hash identifies the complete export,
        // including the reserved records, even at the first review.
        let role = if reviewing {
            Role::Holdout
        } else {
            Role::Calibration
        };
        Ok(json!({
            "report_sha256": hash, "reserved": reserved,
            "review": {
                "results_sha256": report.results_sha256,
                "network_sha256": report.network_sha256,
                "notes": report.notes,
                "rows": report.rows.iter().filter(|r| r.count.role == role).collect::<Vec<_>>(),
                "summaries": report.summaries.iter().filter(|r| r.role == role).collect::<Vec<_>>(),
                "screenlines": report.screenlines.iter().filter(|r| r.role == role).collect::<Vec<_>>(),
            }
        }))
    }
}
