//! Destination size terms (`abm/tables/size_terms.py`) and the size tables
//! `add_size_tables` writes during `initialize_households`
//! (`abm/tables/shadow_pricing.py:1355-1508`).
//!
//! The location choice models will need the same size terms; they live here
//! because `initialize_households` writes `school_destination_size` and
//! `workplace_destination_size`.

use tm_core::table::{Column, Table};

use crate::config::TourLocationSettings;
use crate::error::{Error, Result, bail};
use crate::pandas_csv::CsvColumn;
use crate::pipeline::Pipeline;
use crate::yaml::Value as Yaml;

/// `destination_choice_size_terms.csv` read with `index_col="segment"`:
/// one row per segment, the model selector, and the coefficient of each
/// land use column (in file order).
#[derive(Clone, Debug)]
pub struct SizeTerms {
    /// Land use column names (every column but `model_selector` and `segment`).
    pub columns: Vec<String>,
    pub rows: Vec<SizeTermRow>,
}

#[derive(Clone, Debug)]
pub struct SizeTermRow {
    pub model_selector: String,
    pub segment: String,
    pub coefficients: Vec<f64>,
}

impl SizeTerms {
    /// `size_terms` (`abm/tables/size_terms.py:14-16`).
    pub fn read(p: &Pipeline) -> Result<SizeTerms> {
        let f = p.config().csv("destination_choice_size_terms.csv")?;
        let text = |name: &str| -> Result<Vec<String>> {
            match f.column(name) {
                Some(CsvColumn::Str(v)) => {
                    Ok(v.iter().map(|s| s.clone().unwrap_or_default()).collect())
                }
                _ => bail!("destination_choice_size_terms.csv: '{name}' must be a text column"),
            }
        };
        let selectors = text("model_selector")?;
        let segments = text("segment")?;
        let mut columns = Vec::new();
        let mut values: Vec<Vec<f64>> = Vec::new();
        for (name, c) in f.names.iter().zip(&f.columns) {
            if name == "model_selector" || name == "segment" {
                continue;
            }
            let v = match c {
                CsvColumn::Int(v) => v.iter().map(|&x| x as f64).collect(),
                CsvColumn::Float(v) => v.clone(),
                other => bail!(
                    "destination_choice_size_terms.csv: '{name}' is {}, not numeric",
                    other.dtype_name()
                ),
            };
            columns.push(name.clone());
            values.push(v);
        }
        let rows = (0..f.len())
            .map(|r| SizeTermRow {
                model_selector: selectors[r].clone(),
                segment: segments[r].clone(),
                coefficients: values.iter().map(|v| v[r]).collect(),
            })
            .collect();
        Ok(SizeTerms { columns, rows })
    }
}

/// `tour_destination_size_terms(land_use, size_terms, model_selector)`
/// (`abm/tables/size_terms.py:57-115`): for each segment of the selector,
/// `land_use[columns].dot(coefficients)`, one float64 column per segment in
/// file order, indexed by zone ID in increasing order.
///
/// pandas computes the dot product with BLAS, whose summation order is not
/// specified; this sums the terms left to right. The difference is within
/// a few ulps (`docs/dtype-census.md` section 4).
pub fn tour_destination_size_terms(
    land_use: &Table,
    size_terms: &SizeTerms,
    model_selector: &str,
) -> Result<Table> {
    let mut order: Vec<usize> = (0..land_use.len()).collect();
    if !land_use.index().windows(2).all(|w| w[0] <= w[1]) {
        order.sort_by_key(|&i| land_use.index()[i]);
    }
    if land_use.index_name() != "zone_id" {
        bail!(
            "land_use index is '{}', expected zone_id",
            land_use.index_name()
        );
    }
    let mut lu_cols: Vec<Vec<f64>> = Vec::new();
    for c in &size_terms.columns {
        if !land_use.has(c) {
            bail!("size term column '{c}' is missing from land use");
        }
        let v = land_use
            .column(c)?
            .to_f64()
            .ok_or_else(|| Error::new(format!("land use column '{c}' is not numeric")))?;
        lu_cols.push(order.iter().map(|&i| v[i]).collect());
    }
    let index: Vec<i64> = order.iter().map(|&i| land_use.index()[i]).collect();
    let mut out = Table::new(&size_table_name(model_selector), "zone_id", index);
    for row in size_terms
        .rows
        .iter()
        .filter(|r| r.model_selector == model_selector)
    {
        let mut v = vec![0.0f64; order.len()];
        for (z, x) in v.iter_mut().enumerate() {
            let mut s = 0.0f64;
            for (k, c) in row.coefficients.iter().enumerate() {
                s += lu_cols[k][z] * c;
            }
            *x = s;
        }
        if v.iter().any(|x| x.is_nan()) {
            bail!(
                "tour_destination_size_terms with NAN values for segment {}",
                row.segment
            );
        }
        out.set(&row.segment, Column::F64(v))?;
    }
    Ok(out)
}

/// `size_table_name` (`abm/tables/shadow_pricing.py:72-84`).
pub fn size_table_name(model_selector: &str) -> String {
    format!("{model_selector}_destination_size")
}

/// `add_size_tables(state, suffixes)` without disaggregate accessibility
/// suffixes: for each model in `shadow_pricing_models`, the raw size terms
/// of its selector become table `<selector>_destination_size`. With shadow
/// pricing on, a full run, and `SCALE_SIZE_TABLE`, each segment's column is
/// scaled to the number of choosers in that segment
/// (`abm/tables/shadow_pricing.py:1450-1496`).
pub fn add_size_tables(p: &mut Pipeline) -> Result<()> {
    add_for_population(p, false)
}

/// For the prototype population the chooser names are prefixed and
/// scale=False even when the main run will use shadow pricing.
pub(crate) fn add_for_population(p: &mut Pipeline, prototype: bool) -> Result<()> {
    let shadow = p.config().model_settings("shadow_pricing.yaml")?;
    let Some(models) = shadow.get("shadow_pricing_models") else {
        return Ok(());
    };
    let models = match models {
        Yaml::Null => return Ok(()),
        Yaml::Map(m) => m.clone(),
        other => bail!(
            "shadow_pricing_models must be a mapping, found {}",
            other.type_name()
        ),
    };
    let scale_size_table = shadow.opt_bool("SCALE_SIZE_TABLE")?.unwrap_or(false);
    let use_shadow_pricing = p.config().settings().use_shadow_pricing()?;
    let full_run = p.config().settings().households_sample_size()? == Some(0);
    let size_terms = SizeTerms::read(p)?;
    for (selector, model_name) in models.iter() {
        let (Some(selector), Some(model_name)) = (selector.as_str(), model_name.as_str()) else {
            bail!("shadow_pricing_models entries must be strings");
        };
        let file = if model_name.to_lowercase().ends_with(".yaml") {
            model_name.to_string()
        } else {
            format!("{model_name}.yaml")
        };
        let settings = TourLocationSettings::from_settings(&p.config().model_settings(&file)?)?;
        if settings.model_selector.as_deref() != Some(selector) {
            bail!(
                "{file}: MODEL_SELECTOR {:?} does not match shadow pricing selector {selector}",
                settings.model_selector
            );
        }
        // The chooser table is read upstream (shadow_pricing.py:1434) even
        // when sizes are not scaled.
        let choosers = match &settings.chooser_table_name {
            Some(chooser) if prototype => Some(p.dataframe(&format!("proto_{chooser}"))?),
            Some(chooser) => Some(crate::steps::tables::get_or_temp(p, chooser)?),
            None => None,
        };
        let land_use = p.dataframe("land_use")?;
        let raw = tour_destination_size_terms(&land_use, &size_terms, selector)?;
        let mut got: Vec<&String> = raw.column_names().iter().collect();
        let mut want: Vec<&String> = settings.segment_ids.iter().map(|(k, _)| k).collect();
        got.sort();
        want.sort();
        if got != want {
            bail!("{file}: size term segments {got:?} differ from SEGMENT_IDS {want:?}");
        }
        if !prototype && use_shadow_pricing && full_run && scale_size_table {
            let Some(choosers) = choosers else {
                bail!("{file}: CHOOSER_TABLE_NAME is required to scale size tables");
            };
            let scaled = scale_size_table_to_choosers(&raw, &choosers, &settings, &file)?;
            p.add_table(scaled)?;
        } else {
            p.add_table(raw)?;
        }
    }
    Ok(())
}

/// Scale each segment's size terms so they add to the segment's choosers
/// (`abm/tables/shadow_pricing.py:1455-1496`):
/// `chooser_count / max(sum of the column, 1)`, or 1 if that is not
/// positive; choosers are rows whose `CHOOSER_FILTER_COLUMN_NAME` is not 0.
fn scale_size_table_to_choosers(
    raw: &Table,
    choosers: &Table,
    settings: &TourLocationSettings,
    file: &str,
) -> Result<Table> {
    let keep: Vec<bool> = match &settings.chooser_filter_column_name {
        // :1435-1438 choosers_df[choosers_df[filter] != 0]
        Some(f) => {
            let c = choosers.column(f)?;
            match c {
                Column::Bool(v) => v.clone(),
                other => other
                    .to_f64()
                    .ok_or_else(|| Error::new(format!("{file}: filter column {f} is not numeric")))?
                    .iter()
                    .map(|&x| x != 0.0)
                    .collect(),
            }
        }
        None => vec![true; choosers.len()],
    };
    let Some(seg_col) = &settings.chooser_segment_column_name else {
        bail!("{file}: CHOOSER_SEGMENT_COLUMN_NAME is required to scale size tables");
    };
    let segments = choosers
        .column(seg_col)?
        .to_i64()
        .ok_or_else(|| Error::new(format!("{file}: {seg_col} is not an integer column")))?;
    let mut out = Table::new(raw.name(), raw.index_name(), raw.index().to_vec());
    for c in raw.column_names() {
        let Some((_, Yaml::Int(id))) = settings.segment_ids.iter().find(|(k, _)| k == c) else {
            bail!("{file}: SEGMENT_IDS has no integer id for {c}");
        };
        let v = match raw.column(c)? {
            Column::F64(v) => v,
            other => bail!("{file}: size column {c} is {}, not float64", other.dtype()),
        };
        // :1462 raw_size[c].astype(np.float64).sum(), pairwise as NumPy sums.
        let desired = tm_choice::numsum::np_row_sum(v);
        // :1465-1467
        let count = (0..segments.len())
            .filter(|&i| keep[i] && segments[i] == *id)
            .count();
        // :1469-1471, then :1487-1491
        let mut factor = count as f64 / if desired >= 1.0 { desired } else { 1.0 };
        if factor <= 0.0 {
            factor = 1.0;
        }
        // :1496 raw_size * segment_scale_factors
        out.set(c, Column::F64(v.iter().map(|&x| x * factor).collect()))?;
    }
    Ok(out)
}
