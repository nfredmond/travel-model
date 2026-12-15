//! Disaggregate accessibility for ActivitySim 1.6.0's one-zone extended
//! example. Keep the prototype households on separate random channels.
//! The synthetic population gets scores only after its own initialization.

mod population;
mod product;
mod scores;
mod transfer;
pub use scores::{AccessibilityTrace, compute_disaggregate_accessibility, compute_with_trace};
pub(crate) use transfer::assign;
pub use transfer::find_nearest_accessibility_zone;

use std::rc::Rc;

use tm_expr::value::Frame;

use crate::config::{ModelSettings, Preprocessor};
use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;
use crate::steps::{expressions, initialize, size_tables};
use crate::yaml::Value;

const SETTINGS: &str = "disaggregate_accessibility.yaml";
const HH: &str = "proto_households";
const PP: &str = "proto_persons";
const TT: &str = "proto_tours";
const HID: &str = "proto_household_id";
const PID: &str = "proto_person_id";
const TID: &str = "proto_tour_id";
const MERGED: &str = "proto_persons_merged";
const SCORES: &str = "proto_disaggregate_accessibility";

fn read_settings(p: &Pipeline) -> Result<ModelSettings> {
    if p.config().network_settings()?.zone_system != 1 {
        bail!("Prototype accessibility requires a one-zone system");
    }
    let s = p.config().model_settings(SETTINGS)?;
    for key in [
        "suffixes",
        "zone_id_names",
        "explicit_chunk",
        "compute_settings",
    ] {
        if s.get(key).is_some_and(|v| !v.is_null()) {
            bail!("{SETTINGS}: custom {key} is unsupported");
        }
    }
    Ok(s)
}

/// core/expressions.py:73-105 and core/util.py:561-566 replace literal
/// substrings in the expression field in the configured order. The table
/// names and targets on the annotation settings are already prefixed.
fn annotate(p: &mut Pipeline, s: &ModelSettings, key: &str) -> Result<()> {
    let Some(entries) = s.get(key) else {
        return Ok(());
    };
    for entry in entries
        .as_seq()
        .ok_or_else(|| Error::new(format!("{key} must be a list")))?
    {
        let name = entry
            .get("tablename")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::new(format!("{key}: missing tablename")))?;
        let pre = Preprocessor::from_value(
            entry
                .get("annotate")
                .ok_or_else(|| Error::new(format!("{key}: missing annotate")))?,
        )?;
        let mut table = p.dataframe(name)?;
        let mut rows = expressions::assignment_rows(p, &pre.spec)?;
        for row in &mut rows {
            for root in [
                "persons",
                "households",
                "tours",
                "persons_merged",
                "person_id",
                "household_id",
                "tour_id",
            ] {
                row.expression = row.expression.replace(root, &format!("proto_{root}"));
            }
        }
        let result =
            expressions::compute_rows(p, Rc::new(Frame::from_table(&table)), &pre, &[], rows)?;
        expressions::assign_in_place(&mut table, &result)?;
        p.add_table(table)?;
    }
    Ok(())
}

/// abm/models/disaggregate_accessibility.py:218-259,881-888.
pub fn initialize_proto_population(p: &mut Pipeline) -> Result<()> {
    initialize::initialize_landuse(p)?;
    let s = read_settings(p)?;
    population::build(p, &s)?;
    annotate(p, &s, "annotate_proto_tables")?;
    population::merge_persons(p)?;
    if s.opt_bool("add_size_tables")?.unwrap_or(true) {
        size_tables::add_for_population(p, true)?;
    }
    Ok(())
}
