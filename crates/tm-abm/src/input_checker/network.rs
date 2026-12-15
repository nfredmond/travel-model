//! ActivitySim 1.6.0, prototype_mtc_extended/data_model/input_checks.py:
//! NetworkLinks, and the raw CSV branch of input_checker.create_table_store.
//! Only the documented classes have a native implementation.
use super::{Field, Profile, Report, Severity, validate_field};
use crate::config::ModelSettings;
use crate::error::{Error, Result, bail, read_text};
use crate::inputs::{InputReader, to_column};
use crate::pandas_csv;
use crate::pipeline::Pipeline;
use crate::yaml::Value;
use tm_core::table::Table;

pub(super) const TABLE: &str = "example_hwy_data";

/// The shipped example can also run just the three ActivitySim tables.
/// Refuse extra options instead of silently skipping a custom validator.
pub(super) fn check_schema(s: &ModelSettings) -> Result<bool> {
    let code = s.opt_str("input_checker_code")?;
    if code.as_deref().unwrap_or("input_checks.py") != "input_checks.py"
        || s.values.len() != 1 + usize::from(code.is_some())
    {
        bail!(
            "input_checker.yaml: only the native prototype_mtc_extended input_checks.py schema is supported"
        );
    }
    let list = s
        .get("table_list")
        .and_then(Value::as_seq)
        .ok_or_else(|| Error::new("input_checker.yaml: expected table_list"))?;
    let allowed = [
        ("households", "Household"),
        ("persons", "Person"),
        ("land_use", "Landuse"),
        (TABLE, "NetworkLinks"),
    ];
    if !matches!(list.len(), 3 | 4) {
        bail!("input_checker.yaml: expected households, persons, land_use and optional {TABLE}");
    }
    for (entry, (name, class)) in list.iter().zip(allowed) {
        let check = entry.get("validation").and_then(Value::as_map);
        if entry.as_map().is_none_or(|m| m.len() != 3)
            || entry.get("name").and_then(Value::as_str) != Some(name)
            || entry.get("is_activitysim_input").and_then(Value::as_bool) != Some(name != TABLE)
            || check.is_none_or(|c| {
                c.len() != 2
                    || c.get("class").and_then(Value::as_str) != Some(class)
                    || c.get("method").and_then(Value::as_str) != Some("pandera")
            })
        {
            bail!("input_checker.yaml: expected the published {name} validation (pandera {class})");
        }
    }
    Ok(list.len() == 4)
}

/// The source regex is applied to the comma-joined fields of every CSV row.
/// It matches both skims['DIST'] and the tail of od_skims["SOV_TIME"].
fn skim_names(row: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut tail = row;
    while let Some((_, after)) = tail.split_once("skims[") {
        tail = after;
        let Some(key) = after.strip_prefix(['\'', '"']) else {
            continue;
        };
        let Some(end) = key.find(['\'', '"']) else {
            continue;
        };
        if end > 0 && key.as_bytes().get(end + 1) == Some(&b']') {
            names.push(&key[..end]);
            tail = &key[end + 2..];
        }
    }
    names
}

pub(super) fn validate(p: &Pipeline, report: &mut Report) -> Result<()> {
    let reader = InputReader::new(p.config(), p.data_dirs())?;
    let file = reader.data_file("example_hwy_data.csv")?;
    let frame = pandas_csv::read_plain(&read_text(&file)?).map_err(|e| e.in_file(&file))?;
    let mut table = Table::new(TABLE, "", (0..frame.len() as i64).collect());
    for (name, col) in frame.names.iter().zip(frame.columns) {
        table.set(name, to_column(col))?;
    }
    for (name, min, max) in [
        ("ID", 0, i64::MAX),
        ("Dir", -1, 1),
        ("Length", 0, i64::MAX),
        ("AB_LANES", 0, 10),
        ("BA_LANES", 0, 10),
        ("FENAME", i64::MIN, i64::MAX),
    ] {
        let field = Field {
            name,
            min,
            max,
            unique: name == "ID",
            warning: false,
        };
        validate_field(&table, &field, Profile::PrototypeMtcExtended, report);
    }
    let skims = p
        .skims()
        .ok_or_else(|| Error::new("NetworkLinks requires the source skim inventory"))?;
    let spec = p
        .config()
        .model_settings("tour_mode_choice.yaml")?
        .req_str("SPEC")?;
    let raw = read_text(&p.config().file_path(&spec)?)?;
    let mut missing = Vec::new();
    for record in pandas_csv::raw_records(&raw)? {
        for key in skim_names(&record.join(",")) {
            if !skims.has_source_base(key) {
                missing.push(key.to_owned());
            }
        }
    }
    if !missing.is_empty() {
        report.add(
            TABLE,
            "check_all_skims_exist",
            Severity::Warning,
            vec![],
            &format!("Missing skims in {spec}: {}", missing.join(", ")),
        );
    }
    Ok(())
}
