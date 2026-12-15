//! `write_trip_matrices` (`abm/models/trip_matrices.py`): trips annotated
//! by a spec and summed into zone-to-zone matrices by mode and time period,
//! expanded by the household sample rate.
//!
//! The matrices stay in memory ([`Pipeline::trip_matrices`]) and, when the
//! pipeline has an output folder, are written there in the plain format of
//! [`crate::trips::matrices`] instead of OMX.

use std::collections::HashMap;
use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::{ModelSettings, Preprocessor};
use crate::error::{Error, Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::pipeline::Pipeline;
use crate::steps::expressions::{assign_in_place, compute_columns};
use crate::trips::matrices::{MatrixFile, TripMatrices, write_trip_matrices as write_files};
use crate::yaml::Value as Yaml;

/// `MatrixTableSettings` (`trip_matrices.py:21-29`).
#[derive(Clone, Debug)]
pub struct MatrixTableSettings {
    pub name: String,
    pub data_field: String,
    pub origin: String,
    pub destination: String,
}

/// `MatrixSettings` (`trip_matrices.py:32-34`).
#[derive(Clone, Debug)]
pub struct MatrixSettings {
    pub file_name: String,
    pub tables: Vec<MatrixTableSettings>,
}

/// `WriteTripMatricesSettings` (`trip_matrices.py:37-52`).
#[derive(Clone, Debug)]
pub struct WriteTripMatricesSettings {
    pub raw: ModelSettings,
    pub save_trips_table: bool,
    /// `HH_EXPANSION_WEIGHT_COL`, default `sample_rate`; empty for none.
    pub hh_expansion_weight_col: String,
    pub matrices: Vec<MatrixSettings>,
    pub constants: crate::yaml::Mapping,
    pub preprocessor: Option<Preprocessor>,
}

impl WriteTripMatricesSettings {
    pub fn read(p: &Pipeline, file: &str) -> Result<WriteTripMatricesSettings> {
        let raw = p.config().model_settings(file)?;
        let mut matrices = Vec::new();
        match raw.get("MATRICES") {
            None | Some(Yaml::Null) => {}
            Some(Yaml::Seq(items)) => {
                for item in items {
                    let Some(m) = item.as_map() else {
                        bail!("{file}: MATRICES entries must be mappings");
                    };
                    let Some(file_name) = m.get("file_name").and_then(Yaml::as_str) else {
                        bail!("{file}: a MATRICES entry has no file_name");
                    };
                    let mut tables = Vec::new();
                    if let Some(Yaml::Seq(ts)) = m.get("tables") {
                        for t in ts {
                            let Some(t) = t.as_map() else {
                                bail!("{file}: tables entries must be mappings");
                            };
                            let s = |k: &str| t.get(k).and_then(Yaml::as_str).map(str::to_string);
                            let (Some(name), Some(data_field)) = (s("name"), s("data_field"))
                            else {
                                bail!("{file}: each table needs name and data_field");
                            };
                            tables.push(MatrixTableSettings {
                                name,
                                data_field,
                                origin: s("origin").unwrap_or_else(|| "origin".to_string()),
                                destination: s("destination")
                                    .unwrap_or_else(|| "destination".to_string()),
                            });
                        }
                    }
                    matrices.push(MatrixSettings {
                        file_name: file_name.to_string(),
                        tables,
                    });
                }
            }
            Some(other) => bail!(
                "{file}: MATRICES must be a list, found {}",
                other.type_name()
            ),
        }
        Ok(WriteTripMatricesSettings {
            save_trips_table: raw.opt_bool("SAVE_TRIPS_TABLE")?.unwrap_or(false),
            hh_expansion_weight_col: raw
                .opt_str("HH_EXPANSION_WEIGHT_COL")?
                .unwrap_or_else(|| "sample_rate".to_string()),
            matrices,
            constants: raw.constants()?,
            preprocessor: raw.preprocessor("preprocessor")?,
            raw,
        })
    }
}

/// `annotate_trips` (`trip_matrices.py:255-311`): add `trip_period` (the
/// skim period label of `depart`), run the preprocessor with the skims and
/// the constants, and add the household weight column.
fn annotate_trips(
    p: &mut Pipeline,
    trips: &mut Table,
    settings: &WriteTripMatricesSettings,
) -> Result<()> {
    // :277-278
    if !trips.has("trip_period") {
        let depart = trips
            .column("depart")?
            .to_f64()
            .ok_or_else(|| Error::new("trips.depart is not numeric"))?;
        // pd.cut(...).astype(str): a missing label prints as "nan".
        let labels: Vec<Option<String>> = p
            .time_periods()
            .label_series(&depart)
            .into_iter()
            .map(|l| Some(l.unwrap_or("nan").to_string()))
            .collect();
        trips.set("trip_period", Column::Str(labels))?;
    }
    // :279-292
    let mut locals: Vec<(String, Value)> = mapping_names(&settings.constants).into_iter().collect();
    locals.push((
        "od_skims".to_string(),
        skim_wrapper("origin", "destination", None, None),
    ));
    locals.push((
        "odt_skims".to_string(),
        skim_wrapper("origin", "destination", Some("trip_period"), None),
    ));
    if let Some(pre) = &settings.preprocessor {
        let df = Rc::new(Frame::from_table(trips));
        let results = compute_columns(p, df, pre, &locals)?;
        assign_in_place(trips, &results)?;
    }
    // :294-300 maps a text trip_period to period numbers only for sharrow's
    // skim dataset; the plain SkimDict has no map_time_periods_from_series.
    // :304-309
    let w = &settings.hh_expansion_weight_col;
    if !w.is_empty() && !trips.has(w) {
        let households = p.dataframe("households")?;
        let by_id = households.positions_by_id()?;
        let weights = households.column(w)?;
        let hh = trips
            .column("household_id")?
            .to_i64()
            .ok_or_else(|| Error::new("trips.household_id is not an integer column"))?;
        if hh.iter().all(|id| by_id.contains_key(id)) {
            let rows: Vec<usize> = hh.iter().map(|id| by_id[id]).collect();
            trips.set(w, weights.take(&rows))?;
        } else {
            // Series.map leaves NaN for a household that is not there.
            let v = weights
                .to_f64()
                .ok_or_else(|| Error::new(format!("households.{w} is not numeric")))?;
            trips.set(
                w,
                Column::F64(
                    hh.iter()
                        .map(|id| by_id.get(id).map_or(f64::NAN, |&r| v[r]))
                        .collect(),
                ),
            )?;
        }
    }
    Ok(())
}

/// A compensated (Kahan) running sum, as pandas' `group_sum` and
/// `group_mean` keep one per group (`pandas/_libs/groupby.pyx`).
#[derive(Clone, Copy, Default)]
struct Kahan {
    sum: f64,
    compensation: f64,
    count: u64,
}

impl Kahan {
    fn add(&mut self, val: f64) {
        if val.is_nan() {
            return;
        }
        self.count += 1;
        let y = val - self.compensation;
        let t = self.sum + y;
        self.compensation = t - self.sum - y;
        if self.compensation.is_nan() {
            self.compensation = 0.0;
        }
        self.sum = t;
    }
}

/// One group's sum of the data column: exact for integers and bools (pandas
/// sums them as int64), compensated for floats.
#[derive(Clone, Copy)]
enum GroupSum {
    Int(i64),
    Float(Kahan),
}

impl GroupSum {
    fn value(&self) -> f64 {
        match self {
            GroupSum::Int(i) => *i as f64,
            GroupSum::Float(k) => k.sum,
        }
    }
}

/// `write_matrices` (`trip_matrices.py:314-456`): for each `MATRICES` entry,
/// each table sums its data field by origin and destination
/// (`groupby(["_o", "_d"]).sum()`, `:408`), divides by the mean expansion
/// weight of the group (`:409-410`, 0 becomes NaN and then 0), and adds the
/// result into the matrix of that name (`:436-440`). Zones are the land use
/// zones in land use order; OD pairs outside them are dropped (`:421-433`).
fn build_matrices(
    trips: &Table,
    land_use: &Table,
    pos_index: &[i64],
    mapping_name: &str,
    mapping_zones: &[i64],
    settings: &WriteTripMatricesSettings,
) -> Result<TripMatrices> {
    let n = pos_index.len();
    let position: HashMap<i64, usize> =
        pos_index.iter().enumerate().map(|(i, &z)| (z, i)).collect();
    let w = &settings.hh_expansion_weight_col;
    let weights: Option<Vec<f64>> = if !w.is_empty() && trips.has(w) {
        Some(
            trips
                .column(w)?
                .to_f64()
                .ok_or_else(|| Error::new(format!("trips.{w} is not numeric")))?,
        )
    } else {
        None
    };
    // :383-398 to_domain_vals: zones already in the domain stay; otherwise
    // land use's TAZ column maps them, if it has one.
    let taz: Option<HashMap<i64, f64>> = if land_use.has("TAZ") {
        let v = land_use
            .column("TAZ")?
            .to_f64()
            .ok_or_else(|| Error::new("land_use.TAZ is not numeric"))?;
        Some(land_use.index().iter().copied().zip(v).collect())
    } else {
        None
    };
    let to_domain = |values: Vec<f64>| -> Vec<f64> {
        let in_domain = values
            .iter()
            .all(|v| v.fract() == 0.0 && position.contains_key(&(*v as i64)));
        if in_domain {
            return values;
        }
        if let Some(taz) = &taz {
            let mapped: Vec<f64> = values
                .iter()
                .map(|v| {
                    if v.fract() == 0.0 {
                        taz.get(&(*v as i64)).copied().unwrap_or(f64::NAN)
                    } else {
                        f64::NAN
                    }
                })
                .collect();
            if mapped.iter().any(|v| !v.is_nan()) {
                return mapped;
            }
        }
        values
    };
    let mut files = Vec::new();
    for matrix in &settings.matrices {
        let mut datasets: Vec<(String, Vec<f64>)> = Vec::new();
        for table in &matrix.tables {
            // :359-374: a missing column skips the table.
            if !trips.has(&table.data_field)
                || !trips.has(&table.origin)
                || !trips.has(&table.destination)
            {
                continue;
            }
            let col = |c: &str| -> Result<Vec<f64>> {
                trips
                    .column(c)?
                    .to_f64()
                    .ok_or_else(|| Error::new(format!("trips.{c} is not numeric")))
            };
            let o = to_domain(col(&table.origin)?);
            let d = to_domain(col(&table.destination)?);
            let data = trips.column(&table.data_field)?;
            let ints = match data {
                Column::F16(_) | Column::F32(_) | Column::F64(_) => None,
                other => Some(other.to_i64().ok_or_else(|| {
                    Error::new(format!("trips.{} is not numeric", table.data_field))
                })?),
            };
            let floats = data.to_f64().expect("numeric");
            // :404-412 groupby by OD pair in order of appearance.
            let mut groups: HashMap<(i64, i64), usize> = HashMap::new();
            let mut keys: Vec<(i64, i64)> = Vec::new();
            let mut sums: Vec<GroupSum> = Vec::new();
            let mut means: Vec<Kahan> = Vec::new();
            for r in 0..trips.len() {
                // :404 dropna(subset=["_o", "_d"])
                if o[r].is_nan() || d[r].is_nan() {
                    continue;
                }
                let key = (o[r] as i64, d[r] as i64);
                let g = *groups.entry(key).or_insert_with(|| {
                    keys.push(key);
                    sums.push(match ints {
                        Some(_) => GroupSum::Int(0),
                        None => GroupSum::Float(Kahan::default()),
                    });
                    means.push(Kahan::default());
                    keys.len() - 1
                });
                match &mut sums[g] {
                    GroupSum::Int(s) => *s += ints.as_ref().expect("ints")[r],
                    GroupSum::Float(k) => k.add(floats[r]),
                }
                if let Some(wv) = &weights {
                    means[g].add(wv[r]);
                }
            }
            // :414
            if keys.is_empty() {
                continue;
            }
            let mut values: Vec<(usize, usize, f64)> = Vec::new();
            for (g, key) in keys.iter().enumerate() {
                let s = sums[g].value();
                let v = if weights.is_some() {
                    let m = &means[g];
                    // mean is NaN without observations; replace(0, NaN).
                    let mean = if m.count == 0 {
                        f64::NAN
                    } else {
                        m.sum / m.count as f64
                    };
                    let mean = if mean == 0.0 { f64::NAN } else { mean };
                    let v = s / mean;
                    if v.is_nan() { 0.0 } else { v }
                } else {
                    s
                };
                // :421-433 positions; pairs outside the zones are dropped.
                if let (Some(&oi), Some(&di)) = (position.get(&key.0), position.get(&key.1)) {
                    values.push((oi, di, v));
                }
            }
            if values.is_empty() {
                continue;
            }
            // :436-440
            let slot = match datasets.iter().position(|(nm, _)| *nm == table.name) {
                Some(i) => i,
                None => {
                    datasets.push((table.name.clone(), vec![0.0; n * n]));
                    datasets.len() - 1
                }
            };
            for (oi, di, v) in values {
                datasets[slot].1[oi * n + di] += v;
            }
        }
        files.push(MatrixFile {
            file_name: matrix.file_name.clone(),
            mapping_name: mapping_name.to_string(),
            zones: mapping_zones.to_vec(),
            matrices: datasets,
        });
    }
    Ok(TripMatrices { files })
}

/// The trip matrices `write_trip_matrices` builds, without keeping or
/// writing them: annotate the trips, adjust the expansion weights for
/// skipped households, and sum the matrices. `None` when there is no trips
/// table (the step does nothing then, `trip_matrices.py:77-84`).
pub fn compute_trip_matrices(p: &mut Pipeline) -> Result<Option<TripMatrices>> {
    if !p.has_table("trips") {
        return Ok(None);
    }
    let settings = WriteTripMatricesSettings::read(p, "write_trip_matrices.yaml")?;
    let parking_enabled = p
        .config()
        .settings()
        .models()?
        .is_some_and(|m| m.iter().any(|s| s == "parking_location"));
    if settings.save_trips_table && !parking_enabled {
        bail!("write_trip_matrices.yaml: SAVE_TRIPS_TABLE is not supported");
    }
    let zone_system = p.config().network_settings()?.zone_system;
    if zone_system != 1 {
        bail!("write_trip_matrices: zone system {zone_system} is not supported (one zone only)");
    }
    let mut trips = p.dataframe("trips")?;
    // :92
    annotate_trips(p, &mut trips, &settings)?;
    let w = settings.hh_expansion_weight_col.clone();
    if !w.is_empty() {
        // :102-126
        let households = p.dataframe("households")?;
        let rates = households
            .column(&w)?
            .to_f64()
            .ok_or_else(|| Error::new(format!("households.{w} is not numeric")))?;
        let all_zero = rates.iter().all(|&r| r == 0.0);
        if !all_zero && rates.contains(&0.0) {
            let tw = trips.column(&w)?.to_f64().expect("numeric");
            let keep: Vec<usize> = (0..trips.len()).filter(|&i| tw[i] != 0.0).collect();
            trips = trips.take(&keep);
            if trips.is_empty() {
                return Ok(Some(TripMatrices::default()));
            }
        }
        // :128-156
        let skipped = p.skipped_household_ids().len();
        if skipped > 0 {
            let factor = if all_zero {
                let remaining = households.len() as f64;
                remaining / (skipped as f64 + remaining)
            } else {
                let skipped_rates = p
                    .dataframe("households_skipped")?
                    .column(&w)?
                    .to_f64()
                    .ok_or_else(|| Error::new(format!("households_skipped.{w} is not numeric")))?;
                // (1 / rates[rates != 0]).sum(): Series.sum is NumPy's
                // pairwise sum.
                let inv_sum = |v: &[f64]| -> f64 {
                    let inv: Vec<f64> = v.iter().filter(|&&r| r != 0.0).map(|r| 1.0 / r).collect();
                    tm_choice::numsum::np_row_sum(&inv)
                };
                let sw = inv_sum(&skipped_rates);
                let rw = inv_sum(&rates);
                rw / (rw + sw)
            };
            let tw = trips.column(&w)?.to_f64().expect("numeric");
            trips.set(&w, Column::F64(tw.iter().map(|x| x * factor).collect()))?;
        }
    }
    // trip_matrices.py:163-193: convert person endpoints to vehicle parking
    // endpoints on a local table. The pipeline keeps the actual trip locations.
    let parking_endpoints = if parking_enabled {
        Some(super::parking_location::matrices::adjust(p, &mut trips)?)
    } else {
        None
    };
    // :196-208: the land use zones, or their original IDs when recoded.
    let land_use = p.dataframe("land_use")?;
    let pos_index = land_use.index().to_vec();
    let original = format!("_original_{}", land_use.index_name());
    let (mapping_name, mapping_zones) = if land_use.has(&original) {
        let z = land_use
            .column(&original)?
            .to_i64()
            .ok_or_else(|| Error::new(format!("land_use.{original} is not integer")))?;
        (original.clone(), z)
    } else {
        let name = if land_use.index_name().is_empty() {
            "ZONE".to_string()
        } else {
            land_use.index_name().to_string()
        };
        (name, pos_index.clone())
    };
    let result = build_matrices(
        &trips,
        &land_use,
        &pos_index,
        &mapping_name,
        &mapping_zones,
        &settings,
    );
    if let Some(original) = parking_endpoints {
        super::parking_location::matrices::restore(&mut trips, original)?;
    }
    let result = result?;
    if settings.save_trips_table {
        p.add_table(trips)?;
    }
    Ok(Some(result))
}

/// `write_trip_matrices` (`trip_matrices.py:55-252`) for a one-zone system:
/// build the matrices ([`compute_trip_matrices`]), keep them in the
/// pipeline, and write them to the pipeline's output folder if it has one.
/// Parking workflows can save annotated trips with their true endpoints
/// restored. `SAVE_TRIPS_TABLE` stays off in `prototype_mtc`.
pub fn write_trip_matrices(p: &mut Pipeline) -> Result<()> {
    let Some(m) = compute_trip_matrices(p)? else {
        return Ok(());
    };
    if let Some(dir) = p.output_dir().map(|d| d.to_path_buf()) {
        write_files(&dir, &m)?;
    }
    p.set_trip_matrices(m);
    Ok(())
}
