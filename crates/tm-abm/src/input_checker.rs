//! Native input checks, derived from ActivitySim 1.6.0's extended example.
//!
//! [`Profile::PrototypeMtcExtended`] preserves the example's warning policy
//! and pandas label-alignment behavior. [`Profile::Integrity`] checks actual
//! household/person/zone relationships without Bay Area enum restrictions.
//! No Python or user-supplied executable schema is loaded by this module.
//!
//! Rules: `examples/prototype_mtc_extended/data_model/input_checks.py:30-270`.
//! Copyright (c) Zephyr Foundation. BSD-3-Clause. The full notice is in
//! `licenses/ActivitySim-BSD-3-Clause.txt`; existing third-party notices list
//! the ActivitySim model port. This is an independent implementation.

mod network;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use tm_core::table::{Column, DType, Table};

use crate::config::Config;
use crate::inputs::InputReader;
use crate::pipeline::Pipeline;
use crate::{Error, Result};
use std::path::Path;

/// The extended profile is for upstream parity, not a transferable region's
/// county or area-type coding. Integrity does not require donor-only fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Integrity,
    /// Inputs that tm-synth and tm-zones produce. Count noninstitutional
    /// group quarters in population, but exclude them from housing units.
    SynthesizedRegion,
    PrototypeMtcExtended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

/// One failed rule. Rows are zero-based input positions, not household IDs.
/// A missing column or table has no row positions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub table: String,
    pub rule: String,
    pub severity: Severity,
    pub rows: Vec<usize>,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub issues: Vec<Issue>,
}

impl Report {
    pub fn passed(&self) -> bool {
        !self.issues.iter().any(|i| i.severity == Severity::Error)
    }

    /// Warnings do not stop a run, as `input_checker.py:report_errors` does.
    pub fn require_valid(&self) -> Result<()> {
        if self.passed() {
            return Ok(());
        }
        let details = self
            .issues
            .iter()
            .filter(|i| i.severity == Severity::Error)
            .map(|i| {
                format!(
                    "{} / {}: {} (rows {:?})",
                    i.table, i.rule, i.message, i.rows
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        Err(Error::new(format!("input checker failed: {details}")))
    }

    fn add(
        &mut self,
        table: &str,
        rule: &str,
        severity: Severity,
        rows: Vec<usize>,
        message: &str,
    ) {
        self.issues.push(Issue {
            table: table.into(),
            rule: rule.into(),
            severity,
            rows,
            message: message.into(),
        });
    }
}

/// Validate borrowed tables without sampling, mutation, random draws, or I/O.
/// The canonical ID may be either the table index or an ordinary column.
/// Missing tables are failures, not a request to skip validation.
pub fn check(tables: &[&Table], profile: Profile) -> Report {
    let mut report = Report::default();
    let mut store = BTreeMap::new();
    for t in tables {
        if !["households", "persons", "land_use"].contains(&t.name()) {
            report.add(
                t.name(),
                "unsupported_table",
                Severity::Error,
                vec![],
                "this checker supports households, persons and land_use",
            );
        }
        if store.insert(t.name(), *t).is_some() {
            report.add(
                t.name(),
                "duplicate_table",
                Severity::Error,
                vec![],
                "table supplied more than once",
            );
        }
    }
    for name in ["households", "persons", "land_use"] {
        if !store.contains_key(name) {
            report.add(
                name,
                "missing_table",
                Severity::Error,
                vec![],
                "required input table is absent",
            );
        }
    }
    for (&name, &table) in &store {
        for field in fields(name, profile) {
            validate_field(table, &field, profile, &mut report);
        }
        if profile != Profile::PrototypeMtcExtended {
            for field in fields(name, Profile::PrototypeMtcExtended) {
                if !fields(name, profile).iter().any(|f| f.name == field.name)
                    && !["HHT", "sex", "ptype", "county_id", "area_type"].contains(&field.name)
                    && column(table, field.name).is_some()
                {
                    let f = Field {
                        warning: false,
                        max: i64::MAX,
                        ..field
                    };
                    validate_field(table, &f, profile, &mut report);
                }
            }
            for name in match name {
                "households" => &["num_workers"][..],
                "land_use" => &["TOTPOP"][..],
                _ => &[],
            } {
                if column(table, name).is_some() && profile != Profile::SynthesizedRegion {
                    validate_field(
                        table,
                        &Field {
                            name,
                            min: 0,
                            max: i64::MAX,
                            unique: false,
                            warning: false,
                        },
                        profile,
                        &mut report,
                    );
                }
            }
        }
    }
    if let (Some(h), Some(p), Some(l)) = (
        store.get("households"),
        store.get("persons"),
        store.get("land_use"),
    ) {
        cross_checks(h, p, l, profile, &mut report);
    }
    report
        .issues
        .sort_by(|a, b| (&a.table, &a.rule, a.severity).cmp(&(&b.table, &b.rule, b.severity)));
    report
}

/// Check all raw regional inputs using the existing input reader. Does not
/// insert tables into the pipeline, consume RNG, or apply household sampling.
pub fn check_pipeline(pipeline: &Pipeline, profile: Profile) -> Result<Report> {
    check_inputs(pipeline.config(), pipeline.data_dirs(), profile)
}

/// Read inputs with the existing configured transformations. Land use loads
/// first so recoded household zone references can resolve against its IDs.
pub fn check_inputs<P: AsRef<Path>>(
    config: &Config,
    data_dirs: &[P],
    profile: Profile,
) -> Result<Report> {
    let reader = InputReader::new(config, data_dirs)?;
    let mut tables = BTreeMap::new();
    for name in ["land_use", "households", "persons"] {
        let mut info = reader.table_settings(name)?;
        // The demand config drops gqtype. Keep it only in the checking
        // copy so the land-use cross-check uses the Census definition.
        if profile == Profile::SynthesizedRegion
            && name == "households"
            && let Some(keep) = &mut info.keep_columns
            && !keep.iter().any(|s| s == "gqtype")
        {
            keep.push("gqtype".into());
        }
        let (table, _) = reader.read_with(&info, &|n| tables.get(n).cloned())?;
        tables.insert(name.to_owned(), table);
    }
    Ok(check(&tables.values().collect::<Vec<_>>(), profile))
}

/// Apply the named native validation profile, including the published raw
/// highway file when requested. No user-supplied Python is loaded.
pub fn check_configured(pipeline: &Pipeline) -> Result<Report> {
    let settings = pipeline.config().model_settings("input_checker.yaml")?;
    if settings.source_files.is_empty() {
        return check_pipeline(pipeline, Profile::Integrity);
    }
    let include_network = network::check_schema(&settings)?;
    let mut report = check_pipeline(pipeline, Profile::PrototypeMtcExtended)?;
    if include_network {
        network::validate(pipeline, &mut report)?;
        report
            .issues
            .sort_by(|a, b| (&a.table, &a.rule, a.severity).cmp(&(&b.table, &b.rule, b.severity)));
    }
    Ok(report)
}

/// StepFn wrapper. Call check_configured to keep all diagnostics.
pub fn run(pipeline: &mut Pipeline) -> Result<()> {
    check_configured(pipeline)?.require_valid()
}

struct Field {
    name: &'static str,
    min: i64,
    max: i64,
    unique: bool,
    warning: bool,
}
fn fields(table: &str, profile: Profile) -> Vec<Field> {
    let mut out = Vec::new();
    let mut push = |name, min, max, unique, warning| {
        out.push(Field {
            name,
            min,
            max,
            unique,
            warning,
        })
    };
    match table {
        "households" => {
            push("household_id", 1, i64::MAX, true, false);
            push("home_zone_id", 0, i64::MAX, false, false);
            push("hhsize", 1, i64::MAX, false, false);
            if profile == Profile::SynthesizedRegion {
                // PUMS net household income can include a loss. A missing
                // vehicle count is coded -9 by tm-synth (checked below).
                push("income", i64::MIN, i64::MAX, false, false);
                push("auto_ownership", -9, i64::MAX, false, false);
                push("gqtype", 0, 3, false, false);
                push("num_workers", 0, i64::MAX, false, false);
            }
            if profile == Profile::PrototypeMtcExtended {
                push("income", 0, i64::MAX, false, true);
                push("auto_ownership", 0, 6, false, false);
                push("HHT", 0, 7, false, true);
            }
        }
        "persons" => {
            push("person_id", 0, i64::MAX, true, false);
            push("household_id", i64::MIN, i64::MAX, false, false);
            push("age", 0, 100, false, false);
            if profile == Profile::PrototypeMtcExtended {
                push("sex", 1, 3, false, false);
                push("ptype", 1, 8, false, false);
            }
        }
        "land_use" => {
            push("zone_id", 0, i64::MAX, true, false);
            if profile == Profile::SynthesizedRegion {
                for n in ["TOTHH", "TOTPOP", "TOTEMP"] {
                    push(n, 0, i64::MAX, false, false);
                }
            }
            if profile == Profile::PrototypeMtcExtended {
                for n in [
                    "DISTRICT", "SD", "TOTHH", "TOTEMP", "RETEMPN", "FPSEMPN", "HEREMPN",
                    "OTHEMPN", "AGREMPN", "MWTEMPN",
                ] {
                    push(n, 0, i64::MAX, false, false);
                }
                push("county_id", 1, 9, false, false);
                push("area_type", 0, 5, false, false);
            }
        }
        _ => {}
    }
    out
}

fn column(t: &Table, name: &str) -> Option<Column> {
    if t.index_name() == name {
        Some(Column::I64(t.index().to_vec()))
    } else {
        t.column(name).ok().cloned()
    }
}
fn ints(t: &Table, name: &str) -> Option<Vec<i64>> {
    column(t, name)?.to_i64()
}

fn validate_field(t: &Table, field: &Field, profile: Profile, report: &mut Report) {
    let Some(c) = column(t, field.name) else {
        report.add(
            t.name(),
            &format!("{}.missing", field.name),
            Severity::Error,
            vec![],
            "required column is absent",
        );
        return;
    };
    let (dtype_ok, expected) = match (t.name(), field.name) {
        (network::TABLE, "Length") => (c.dtype() == DType::F64, "expected a float64 length"),
        (network::TABLE, "FENAME") => (c.dtype() == DType::Str, "expected a string street name"),
        _ => (
            if profile == Profile::PrototypeMtcExtended {
                c.dtype() == DType::I64
            } else {
                c.dtype().is_integer()
            },
            "expected an integer column without coercion",
        ),
    };
    if !dtype_ok {
        report.add(
            t.name(),
            &format!("{}.dtype", field.name),
            Severity::Error,
            vec![],
            expected,
        );
    }
    let nulls = match &c {
        Column::F64(v) => v
            .iter()
            .enumerate()
            .filter_map(|(i, x)| x.is_nan().then_some(i))
            .collect(),
        Column::F32(v) | Column::F16(v) => v
            .iter()
            .enumerate()
            .filter_map(|(i, x)| x.is_nan().then_some(i))
            .collect(),
        Column::Str(v) => v
            .iter()
            .enumerate()
            .filter_map(|(i, x)| x.is_none().then_some(i))
            .collect(),
        Column::Cat { codes, .. } => codes
            .iter()
            .enumerate()
            .filter_map(|(i, x)| (*x < 0).then_some(i))
            .collect(),
        _ => vec![],
    };
    if !nulls.is_empty() {
        report.add(
            t.name(),
            &format!("{}.nullable", field.name),
            Severity::Error,
            nulls,
            "null values are not allowed",
        );
    }
    if t.name() == network::TABLE && field.name == "FENAME" {
        return;
    }
    let severity = if field.warning && (c.to_f64().is_some() || field.name == "HHT") {
        Severity::Warning
    } else {
        Severity::Error
    };
    // Keep exact integer comparisons, including IDs above 2^53.
    let integral = c.to_i64();
    let numeric = c.to_f64();
    let is_enum = profile == Profile::PrototypeMtcExtended
        && ["HHT", "sex", "ptype", "county_id", "area_type", "Dir"].contains(&field.name);
    let mut enum_failures = Vec::new();
    for (suffix, fails) in [
        (
            "min",
            (0..c.len())
                .filter(|&i| {
                    integral.as_ref().map_or_else(
                        || {
                            numeric
                                .as_ref()
                                .is_none_or(|v| !v[i].is_nan() && v[i] < field.min as f64)
                        },
                        |v| v[i] < field.min,
                    )
                })
                .collect::<Vec<_>>(),
        ),
        (
            "max",
            (0..c.len())
                .filter(|&i| {
                    integral.as_ref().map_or_else(
                        || {
                            numeric
                                .as_ref()
                                .is_none_or(|v| !v[i].is_nan() && v[i] > field.max as f64)
                        },
                        |v| v[i] > field.max,
                    )
                })
                .collect::<Vec<_>>(),
        ),
    ] {
        if !fails.is_empty()
            && ((suffix == "min" && field.min != i64::MIN)
                || (suffix == "max" && field.max != i64::MAX))
        {
            if is_enum {
                enum_failures.extend(fails);
            } else {
                report.add(
                    t.name(),
                    &format!("{}.{}", field.name, suffix),
                    severity,
                    fails,
                    "value outside allowed range",
                );
            }
        }
    }
    if is_enum {
        for i in 0..c.len() {
            let valid = integral.as_ref().map_or_else(
                || {
                    numeric.as_ref().is_some_and(|v| {
                        v[i].is_nan()
                            || (v[i].fract() == 0.
                                && v[i] >= field.min as f64
                                && v[i] <= field.max as f64)
                    })
                },
                |v| v[i] >= field.min && v[i] <= field.max,
            );
            if !valid {
                enum_failures.push(i);
            }
        }
    }
    if !enum_failures.is_empty() {
        enum_failures.sort_unstable();
        enum_failures.dedup();
        report.add(
            t.name(),
            &format!("{}.enum", field.name),
            severity,
            enum_failures,
            "value is not a recognized enum code",
        );
    }
    if field.unique {
        let keys = (0..c.len())
            .map(|i| match &integral {
                Some(v) => v[i].to_string(),
                None => format!("{:?}", c.take(&[i])),
            })
            .collect::<Vec<_>>();
        let mut count = BTreeMap::new();
        for key in &keys {
            *count.entry(key).or_insert(0) += 1;
        }
        let duplicates = keys
            .iter()
            .enumerate()
            .filter_map(|(i, k)| (count[k] > 1).then_some(i))
            .collect::<Vec<_>>();
        if !duplicates.is_empty() {
            report.add(
                t.name(),
                &format!("{}.unique", field.name),
                Severity::Error,
                duplicates,
                "identifier is not unique",
            );
        }
    }
}

const HOUSEHOLD_SIZE: &str = "check_persons_per_household";
const HOME_ZONE: &str = "check_home_zone_in_landuse";
const WORKERS: &str = "check_workers_per_household";
const PERSON_HOUSEHOLD: &str = "check_persons_in_households";
const HOUSEHOLD_PERSON: &str = "check_households_have_persons";

fn cross_checks(h: &Table, p: &Table, l: &Table, profile: Profile, r: &mut Report) {
    let extended = profile == Profile::PrototypeMtcExtended;
    let mut evaluate =
        |table: &Table, rule: &str, warning: bool, outcome: Option<Vec<usize>>| match outcome {
            Some(rows) if rows.is_empty() => {}
            Some(mut rows) => {
                if rule == "dummy_warning_example" || rule == HOUSEHOLD_PERSON {
                    rows.clear();
                }
                r.add(
                    table.name(),
                    rule,
                    if warning {
                        Severity::Warning
                    } else {
                        Severity::Error
                    },
                    rows,
                    "input relationship check failed",
                )
            }
            None => r.add(
                table.name(),
                rule,
                Severity::Error,
                vec![],
                "check cannot evaluate: missing or malformed dependency",
            ),
        };
    let hid = ints(h, "household_id");
    let phid = ints(p, "household_id");
    let hz = ints(h, "home_zone_id");
    let zid = ints(l, "zone_id");
    let ids = ints(p, "person_id");
    let size = ints(h, "hhsize");
    let membership = |a: &Option<Vec<i64>>, b: &Option<Vec<i64>>| {
        a.as_ref().zip(b.as_ref()).map(|(a, b)| {
            let set: BTreeSet<_> = b.iter().copied().collect();
            a.iter()
                .enumerate()
                .filter_map(|(i, x)| (!set.contains(x)).then_some(i))
                .collect()
        })
    };
    evaluate(h, HOME_ZONE, false, membership(&hz, &zid));
    evaluate(p, PERSON_HOUSEHOLD, false, membership(&phid, &hid));
    evaluate(p, HOUSEHOLD_PERSON, false, membership(&hid, &phid));
    // input_checks.py:56-66 and 88-101 reindex a household-ID Series onto
    // RangeIndex labels. Missing labels are NaN, which fail Pandera checks.
    let align = |values: Vec<(i64, bool)>, t: &Table| -> Option<Vec<usize>> {
        let mut map = BTreeMap::new();
        for (key, value) in values {
            if map.insert(key, value).is_some() && extended {
                return None;
            }
        }
        Some(
            (0..t.len())
                .filter(|&i| map.get(&(i as i64)).is_none_or(|x| !*x))
                .collect(),
        )
    };
    let size_result = hid
        .as_ref()
        .zip(phid.as_ref())
        .zip(size.as_ref())
        .zip(ids.as_ref())
        .and_then(|(((hi, pi), sz), _)| {
            let mut count = BTreeMap::new();
            for id in pi {
                *count.entry(*id).or_insert(0_i64) += 1;
            }
            let values = hi
                .iter()
                .enumerate()
                .map(|(i, id)| (*id, count.get(id).is_some_and(|x| *x == sz[i])))
                .collect::<Vec<_>>();
            if extended {
                align(values, h)
            } else {
                Some(
                    values
                        .iter()
                        .enumerate()
                        .filter_map(|(i, x)| (!x.1).then_some(i))
                        .collect(),
                )
            }
        });
    evaluate(h, HOUSEHOLD_SIZE, extended, size_result);
    if !extended {
        // Regional counts use row positions and actual keys, without the
        // extended example's reindex and merge alignment side effects.
        let mut count = BTreeMap::new();
        if let Some(ids) = phid.as_ref() {
            for id in ids {
                *count.entry(*id).or_insert(0_i64) += 1;
            }
        }
        let types = if profile == Profile::SynthesizedRegion {
            let gq = ints(h, "gqtype");
            evaluate(
                h,
                "check_vehicle_count",
                false,
                ints(h, "auto_ownership")
                    .zip(gq.as_ref())
                    .map(|(v, kinds)| {
                        v.iter()
                            .zip(kinds)
                            .enumerate()
                            .filter_map(|(i, (&vehicles, &kind))| {
                                let valid = if kind == 0 {
                                    vehicles >= 0
                                } else {
                                    vehicles == -9
                                };
                                (!valid).then_some(i)
                            })
                            .collect()
                    }),
            );
            gq
        } else {
            None
        };
        for (field, rule, persons) in [
            ("TOTHH", "check_hh_per_zone", false),
            ("TOTPOP", "check_pop_per_zone", true),
        ] {
            if column(l, field).is_some() {
                let outcome = hid
                    .as_ref()
                    .zip(hz.as_ref())
                    .zip(zid.as_ref())
                    .zip(ints(l, field))
                    .map(|(((hi, hz), zi), tot)| {
                        let mut counts = BTreeMap::new();
                        for (i, (id, z)) in hi.iter().zip(hz).enumerate() {
                            if !persons && types.as_ref().is_some_and(|gq| gq[i] != 0) {
                                continue;
                            }
                            *counts.entry(*z).or_insert(0_i64) += if persons {
                                count.get(id).copied().unwrap_or(0)
                            } else {
                                1
                            };
                        }
                        zi.iter()
                            .enumerate()
                            .filter_map(|(i, z)| {
                                (counts.get(z).copied().unwrap_or(0) != tot[i]).then_some(i)
                            })
                            .collect()
                    });
                evaluate(l, rule, false, outcome);
            }
        }
        if column(h, "num_workers").is_some() && column(p, "pemploy").is_some() {
            let outcome = hid
                .as_ref()
                .zip(phid.as_ref())
                .zip(ints(h, "num_workers"))
                .zip(ints(p, "pemploy"))
                .map(|(((hi, pi), nw), emp)| {
                    let mut counts = BTreeMap::new();
                    for (id, e) in pi.iter().zip(emp) {
                        if [1, 2].contains(&e) {
                            *counts.entry(*id).or_insert(0_i64) += 1;
                        }
                    }
                    hi.iter()
                        .enumerate()
                        .filter_map(|(i, id)| {
                            (counts.get(id).copied().unwrap_or(0) != nw[i]).then_some(i)
                        })
                        .collect()
                });
            evaluate(h, WORKERS, false, outcome);
        }
        if column(l, "TOTEMP").is_some() {
            let sectors = [
                "RETEMPN", "FPSEMPN", "HEREMPN", "OTHEMPN", "AGREMPN", "MWTEMPN",
            ]
            .iter()
            .map(|n| ints(l, n))
            .collect::<Option<Vec<_>>>();
            evaluate(
                l,
                "check_tot_employment",
                false,
                sectors.zip(ints(l, "TOTEMP")).map(|(s, t)| {
                    (0..l.len())
                        .filter(|&i| {
                            s.iter().map(|v| i128::from(v[i])).sum::<i128>() != i128::from(t[i])
                        })
                        .collect()
                }),
            );
        }
        return;
    }
    evaluate(h, "dummy_warning_example", true, Some(vec![0]));
    let nw = ints(h, "num_workers");
    let emp = ints(p, "pemploy");
    let worker_result = hid
        .as_ref()
        .zip(phid.as_ref())
        .zip(nw.as_ref())
        .zip(emp.as_ref())
        .and_then(|(((hi, pi), nw), emp)| {
            let mut count = BTreeMap::new();
            for (id, emp) in pi.iter().zip(emp) {
                if [1, 2].contains(emp) {
                    *count.entry(*id).or_insert(0_i64) += 1;
                }
            }
            align(
                hi.iter()
                    .enumerate()
                    .map(|(i, id)| (*id, count.get(id).copied().unwrap_or(0) == nw[i]))
                    .collect(),
                h,
            )
        });
    evaluate(h, WORKERS, true, worker_result);
    let age = column(p, "age").and_then(|c| c.to_f64());
    let pt = ints(p, "ptype");
    for (rule, types, min, max) in [
        (
            "check_worker_college_student_age",
            &[1, 2, 3][..],
            18.,
            f64::INFINITY,
        ),
        ("check_nonworker_age", &[4][..], 18., 65.),
        ("check_retiree_age", &[5][..], 65., f64::INFINITY),
        ("check_driving_student_age", &[6][..], 16., 18.),
        ("check_nondriving_student_age", &[7][..], 6., 17.),
        ("check_preschooler_student_age", &[8][..], 0., 6.),
    ] {
        let outcome = if min < 18. && age.is_none() && column(p, "age").is_some() {
            // The last three checks use Series.isin(range(...)); strings
            // yield false there rather than raising numeric comparison errors.
            pt.as_ref().map(|t| {
                t.iter()
                    .enumerate()
                    .filter_map(|(i, t)| types.contains(t).then_some(i))
                    .collect()
            })
        } else {
            age.as_ref().zip(pt.as_ref()).map(|(a, t)| {
                a.iter()
                    .zip(t)
                    .enumerate()
                    .filter_map(|(i, (a, t))| {
                        (types.contains(t)
                            && !(*a >= min && *a < max && (min >= 18. || a.fract() == 0.)))
                            .then_some(i)
                    })
                    .collect()
            })
        };
        evaluate(p, rule, true, outcome);
    }
    let sectors = [
        "RETEMPN", "FPSEMPN", "HEREMPN", "OTHEMPN", "AGREMPN", "MWTEMPN",
    ]
    .iter()
    .map(|n| ints(l, n))
    .collect::<Option<Vec<_>>>();
    let total = ints(l, "TOTEMP");
    evaluate(
        l,
        "check_tot_employment",
        false,
        sectors.zip(total).map(|(s, t)| {
            (0..l.len())
                .filter(|&i| s.iter().map(|v| i128::from(v[i])).sum::<i128>() != i128::from(t[i]))
                .collect()
        }),
    );
    let tothh = ints(l, "TOTHH");
    evaluate(
        l,
        "check_hh_per_zone",
        true,
        hid.as_ref()
            .zip(hz.as_ref())
            .zip(zid.as_ref())
            .zip(tothh.as_ref())
            .and_then(|(((hi, hz), zi), tot)| {
                let mut groups: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
                for (id, z) in hi.iter().zip(hz) {
                    groups.entry(*z).or_default().insert(*id);
                }
                align(
                    zi.iter()
                        .enumerate()
                        .map(|(i, z)| (*z, groups.get(z).map_or(0, BTreeSet::len) as i64 == tot[i]))
                        .collect(),
                    l,
                )
            }),
    );
    let pop = ints(l, "TOTPOP");
    evaluate(
        l,
        "check_pop_per_zone",
        true,
        hid.as_ref()
            .zip(hz.as_ref())
            .zip(phid.as_ref())
            .zip(zid.as_ref())
            .zip(pop.as_ref())
            .map(|((((hi, hz), pi), zi), tot)| {
                let mut pc = BTreeMap::new();
                for id in pi {
                    *pc.entry(*id).or_insert(0_i64) += 1;
                }
                let merged = hi
                    .iter()
                    .filter_map(|id| pc.get(id))
                    .copied()
                    .collect::<Vec<_>>();
                let mut byzone = BTreeMap::new();
                // The upstream merge drops unmatched households and resets row labels;
                // groupby(households.home_zone_id) then aligns by those row labels.
                for (i, n) in merged.iter().enumerate() {
                    *byzone.entry(hz[i]).or_insert(0_i64) += n;
                }
                zi.iter()
                    .enumerate()
                    .filter_map(|(i, z)| (byzone.get(z).is_none_or(|n| *n != tot[i])).then_some(i))
                    .collect()
            }),
    );
}
