//! `initialize_landuse` and `initialize_households`
//! (`abm/models/initialize.py`).

use crate::config::InitializeTables;
use crate::error::{Result, bail};
use crate::pipeline::{Pipeline, rename_table};
use crate::steps::expressions::assign_columns;
use crate::steps::size_tables::add_size_tables;

/// `annotate_tables` (`abm/models/initialize.py:32-99`): for each entry in
/// order, take the table, rename columns (`column_map`), run its annotation
/// spec, and write it back.
pub fn annotate_tables(p: &mut Pipeline, settings: &InitializeTables) -> Result<()> {
    for info in &settings.annotate_tables {
        let mut df = p.dataframe(&info.tablename)?;
        if !info.column_map.is_empty() {
            let mut renamed =
                tm_core::table::Table::new(df.name(), df.index_name(), df.index().to_vec());
            for c in df.column_names() {
                let to = info
                    .column_map
                    .iter()
                    .find(|(from, _)| from == c)
                    .map_or(c.as_str(), |(_, to)| to.as_str());
                if renamed.has(to) {
                    bail!("renaming {} columns gives '{to}' twice", info.tablename);
                }
                renamed.set(to, df.column(c)?.clone())?;
            }
            df = renamed;
        }
        assign_columns(p, &mut df, &info.annotate, &[])?;
        rename_table(&mut df, &info.tablename);
        p.add_table(df)?;
    }
    Ok(())
}

/// `initialize_landuse` (`abm/models/initialize.py:116-142`): annotate the
/// land use table, then create the (empty) accessibility table so it is
/// checkpointed.
pub fn initialize_landuse(p: &mut Pipeline) -> Result<()> {
    let settings = p.config().initialize_landuse()?;
    annotate_tables(p, &settings)?;
    p.dataframe("accessibility")?;
    Ok(())
}

/// `initialize_households` (`abm/models/initialize.py:145-186`): load
/// households (sampled) and persons, which registers their random channels,
/// run the annotation specs, add the destination size tables, and create
/// `person_windows`.
pub fn initialize_households(p: &mut Pipeline) -> Result<()> {
    // initialize.py:154-164: loading households then persons registers the
    // households channel before the persons channel.
    p.dataframe("households")?;
    p.dataframe("persons")?;
    let settings = p.config().initialize_households()?;
    annotate_tables(p, &settings)?;
    // initialize.py:177-178
    add_size_tables(p)?;
    // initialize.py:181-182: transfer scores only after the ordinary
    // household and person annotation rules have been applied.
    if p.has_table("proto_disaggregate_accessibility") {
        super::disaggregate_accessibility::assign(p)?;
    }
    // initialize.py:185
    p.dataframe("person_windows")?;
    Ok(())
}
