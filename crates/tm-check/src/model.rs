//! Model results as plain typed inputs, so the run crate can fill them: the
//! engine's final tables, a zone-to-zone time and distance matrix, and the
//! zone crosswalk to Census block groups.
//!
//! Column names are ActivitySim's (`prototype_mtc` final tables):
//! households `home_zone_id`, `auto_ownership`, optional `sample_rate`;
//! persons `household_id`, `home_zone_id`, `workplace_zone_id`; tours
//! `person_id`, `household_id`, `primary_purpose`, `tour_mode`, `origin`,
//! `destination`, optional `tour_category` and `tour_type_num`; trips
//! `household_id`, `trip_mode`, `purpose`, `depart`, `origin`,
//! `destination`.

use std::collections::BTreeMap;
use std::fmt;

use tm_core::table::{Column, Table};

/// Errors in the inputs.
#[derive(Debug, Clone, PartialEq)]
pub enum CheckError {
    MissingColumn {
        table: String,
        column: String,
    },
    BadColumn {
        table: String,
        column: String,
        message: String,
    },
    Invalid(String),
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckError::MissingColumn { table, column } => {
                write!(f, "the {table} table has no column {column}")
            }
            CheckError::BadColumn {
                table,
                column,
                message,
            } => {
                write!(f, "column {column} of the {table} table: {message}")
            }
            CheckError::Invalid(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for CheckError {}

pub type Result<T> = std::result::Result<T, CheckError>;

/// The engine's final tables.
#[derive(Clone, Debug)]
pub struct ModelRun {
    pub households: Table,
    pub persons: Table,
    pub tours: Table,
    pub trips: Table,
}

fn col<'a>(t: &'a Table, name: &str) -> Result<&'a Column> {
    t.column(name).map_err(|_| CheckError::MissingColumn {
        table: t.name().to_string(),
        column: name.to_string(),
    })
}

/// A column as whole numbers. Float columns are accepted when every value
/// is whole; a missing float (NaN) becomes `None`.
pub fn opt_ints(t: &Table, name: &str) -> Result<Vec<Option<i64>>> {
    let c = col(t, name)?;
    if let Some(v) = c.to_i64() {
        return Ok(v.into_iter().map(Some).collect());
    }
    let Some(f) = c.to_f64() else {
        return Err(CheckError::BadColumn {
            table: t.name().into(),
            column: name.into(),
            message: "it is not numeric".into(),
        });
    };
    f.into_iter()
        .map(|x| {
            if x.is_nan() {
                Ok(None)
            } else if x.fract() == 0.0 && x.abs() < 9.0e15 {
                Ok(Some(x as i64))
            } else {
                Err(CheckError::BadColumn {
                    table: t.name().into(),
                    column: name.into(),
                    message: format!("{x} is not a whole number"),
                })
            }
        })
        .collect()
}

/// A column as whole numbers, with no missing values.
pub fn ints(t: &Table, name: &str) -> Result<Vec<i64>> {
    opt_ints(t, name)?
        .into_iter()
        .map(|v| {
            v.ok_or_else(|| CheckError::BadColumn {
                table: t.name().into(),
                column: name.into(),
                message: "it has missing values".into(),
            })
        })
        .collect()
}

/// A column as floats.
pub fn floats(t: &Table, name: &str) -> Result<Vec<f64>> {
    col(t, name)?.to_f64().ok_or_else(|| CheckError::BadColumn {
        table: t.name().into(),
        column: name.into(),
        message: "it is not numeric".into(),
    })
}

/// A string or categorical column.
pub fn strs(t: &Table, name: &str) -> Result<Vec<Option<String>>> {
    match col(t, name)? {
        Column::Str(v) => Ok(v.clone()),
        Column::Cat {
            codes, categories, ..
        } => Ok(codes
            .iter()
            .map(|&c| {
                usize::try_from(c)
                    .ok()
                    .and_then(|i| categories.get(i).cloned())
            })
            .collect()),
        _ => Err(CheckError::BadColumn {
            table: t.name().into(),
            column: name.into(),
            message: "it is not a text column".into(),
        }),
    }
}

/// The table's index, or the named column when the index has another name.
pub fn ids(t: &Table, name: &str) -> Result<Vec<i64>> {
    if t.index_name() == name {
        Ok(t.index().to_vec())
    } else {
        ints(t, name)
    }
}

/// A yes-or-no column as booleans, from booleans, whole numbers (nonzero
/// is yes), or text (`True`, `true`, or `1` is yes). `None` when the table
/// has no such column.
pub fn opt_bools(t: &Table, name: &str) -> Result<Option<Vec<bool>>> {
    if !t.has(name) {
        return Ok(None);
    }
    Ok(Some(match col(t, name)? {
        Column::Bool(v) => v.clone(),
        Column::Str(_) | Column::Cat { .. } => strs(t, name)?
            .into_iter()
            .map(|v| matches!(v.as_deref(), Some("True" | "true" | "TRUE" | "1")))
            .collect(),
        _ => opt_ints(t, name)?
            .into_iter()
            .map(|v| v.is_some_and(|x| x != 0))
            .collect(),
    }))
}

/// Workers in the model and those who work from home on the model day,
/// expanded by household weight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkersAtHome {
    pub workers: f64,
    pub at_home: f64,
}

impl ModelRun {
    /// Workers and workers at home, when the persons table has `is_worker`
    /// and `work_from_home` (a run with the work-from-home step); `None`
    /// otherwise.
    pub fn workers_at_home(&self) -> Result<Option<WorkersAtHome>> {
        let p = &self.persons;
        let (Some(worker), Some(home)) =
            (opt_bools(p, "is_worker")?, opt_bools(p, "work_from_home")?)
        else {
            return Ok(None);
        };
        let w = self.household_weights()?;
        let hid = ints(p, "household_id")?;
        let mut out = WorkersAtHome {
            workers: 0.0,
            at_home: 0.0,
        };
        for i in 0..hid.len() {
            if !worker[i] {
                continue;
            }
            let wt = *w.get(&hid[i]).ok_or_else(|| {
                CheckError::Invalid(format!(
                    "a person names household {}, which is not in the households table",
                    hid[i]
                ))
            })?;
            out.workers += wt;
            if home[i] {
                out.at_home += wt;
            }
        }
        Ok(Some(out))
    }

    /// Expansion weight per household: `1 / sample_rate` when the table has
    /// that column (a sampled run), otherwise 1. Keyed by household ID.
    pub fn household_weights(&self) -> Result<BTreeMap<i64, f64>> {
        let hh = ids(&self.households, "household_id")?;
        let w: Vec<f64> = if self.households.has("sample_rate") {
            floats(&self.households, "sample_rate")?
                .into_iter()
                .map(|r| {
                    if r > 0.0 && r.is_finite() {
                        1.0 / r
                    } else {
                        f64::NAN
                    }
                })
                .collect()
        } else {
            vec![1.0; hh.len()]
        };
        if let Some(i) = w.iter().position(|x| !x.is_finite()) {
            return Err(CheckError::Invalid(format!(
                "household {} has a sample rate that is not positive",
                hh[i]
            )));
        }
        Ok(hh.into_iter().zip(w).collect())
    }

    /// Whether any household is sampled (weight other than 1).
    pub fn is_sampled(&self) -> Result<bool> {
        Ok(self.household_weights()?.values().any(|w| *w != 1.0))
    }
}

/// Zone ID to 2020 census block group GEOID (12 digits).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZoneCrosswalk {
    map: BTreeMap<i64, String>,
}

impl ZoneCrosswalk {
    pub fn new(pairs: impl IntoIterator<Item = (i64, String)>) -> Result<ZoneCrosswalk> {
        let mut map = BTreeMap::new();
        for (z, g) in pairs {
            if g.len() != 12 || !g.bytes().all(|b| b.is_ascii_digit()) {
                return Err(CheckError::Invalid(format!(
                    "zone {z}: {g:?} is not a 12-digit block group GEOID"
                )));
            }
            if map.insert(z, g).is_some() {
                return Err(CheckError::Invalid(format!(
                    "zone {z} appears twice in the crosswalk"
                )));
            }
        }
        Ok(ZoneCrosswalk { map })
    }

    pub fn geoid(&self, zone: i64) -> Option<&str> {
        self.map.get(&zone).map(String::as_str)
    }

    /// The 11-digit tract GEOID of a zone.
    pub fn tract(&self, zone: i64) -> Option<&str> {
        self.geoid(zone).map(|g| &g[..11])
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (i64, &str)> {
        self.map.iter().map(|(z, g)| (*z, g.as_str()))
    }
}

/// A zone-to-zone matrix of times and distances, row-major by origin.
#[derive(Clone, Debug, PartialEq)]
pub struct ZoneMatrix {
    pub zone_ids: Vec<i64>,
    pub time_min: Vec<f64>,
    pub distance_mi: Vec<f64>,
    /// What the matrix is, for the notes, for example "Drive-alone time and
    /// distance, AM period, congested, final iteration".
    pub label: String,
    index: BTreeMap<i64, usize>,
}

impl ZoneMatrix {
    pub fn new(
        zone_ids: Vec<i64>,
        time_min: Vec<f64>,
        distance_mi: Vec<f64>,
        label: &str,
    ) -> Result<ZoneMatrix> {
        let n = zone_ids.len();
        if time_min.len() != n * n || distance_mi.len() != n * n {
            return Err(CheckError::Invalid(format!(
                "a matrix for {n} zones needs {} cells; got {} times and {} distances",
                n * n,
                time_min.len(),
                distance_mi.len()
            )));
        }
        let index: BTreeMap<i64, usize> =
            zone_ids.iter().enumerate().map(|(i, z)| (*z, i)).collect();
        if index.len() != n {
            return Err(CheckError::Invalid(
                "a zone appears twice in the matrix".into(),
            ));
        }
        Ok(ZoneMatrix {
            zone_ids,
            time_min,
            distance_mi,
            label: label.into(),
            index,
        })
    }

    fn cell(&self, o: i64, d: i64) -> Option<usize> {
        Some(self.index.get(&o)? * self.zone_ids.len() + self.index.get(&d)?)
    }

    pub fn time(&self, o: i64, d: i64) -> Option<f64> {
        self.cell(o, d)
            .map(|c| self.time_min[c])
            .filter(|v| v.is_finite())
    }

    pub fn distance(&self, o: i64, d: i64) -> Option<f64> {
        self.cell(o, d)
            .map(|c| self.distance_mi[c])
            .filter(|v| v.is_finite())
    }
}

/// One worker's commute on the simulated day: the first work tour.
#[derive(Clone, Debug, PartialEq)]
pub struct Commute {
    pub person_id: i64,
    pub household_id: i64,
    pub weight: f64,
    pub origin: i64,
    pub destination: i64,
    pub tour_mode: String,
}

/// Each person's first work tour of the simulated day (lowest
/// `tour_type_num`, then lowest tour ID). Tours whose `primary_purpose` is
/// `work`; when `tour_category` exists, only `mandatory` ones (at-work
/// subtours have purpose `atwork` and are left out anyway).
pub fn commutes(run: &ModelRun) -> Result<Vec<Commute>> {
    let t = &run.tours;
    let w = run.household_weights()?;
    let tid = ids(t, "tour_id")?;
    let pid = ints(t, "person_id")?;
    let hid = ints(t, "household_id")?;
    let purpose = strs(t, "primary_purpose")?;
    let mode = strs(t, "tour_mode")?;
    let o = ints(t, "origin")?;
    let d = ints(t, "destination")?;
    let cat = if t.has("tour_category") {
        Some(strs(t, "tour_category")?)
    } else {
        None
    };
    let num = if t.has("tour_type_num") {
        Some(ints(t, "tour_type_num")?)
    } else {
        None
    };
    let mut best: BTreeMap<i64, ((i64, i64), usize)> = BTreeMap::new();
    for i in 0..tid.len() {
        if purpose[i].as_deref() != Some("work") {
            continue;
        }
        if let Some(c) = &cat
            && c[i].as_deref() != Some("mandatory")
        {
            continue;
        }
        let key = (num.as_ref().map_or(0, |n| n[i]), tid[i]);
        match best.get(&pid[i]) {
            Some((k, _)) if *k <= key => {}
            _ => {
                best.insert(pid[i], (key, i));
            }
        }
    }
    let mut out = Vec::with_capacity(best.len());
    for (p, (_, i)) in best {
        let weight = *w.get(&hid[i]).ok_or_else(|| {
            CheckError::Invalid(format!(
                "tour {} names household {}, which is not in the households table",
                tid[i], hid[i]
            ))
        })?;
        out.push(Commute {
            person_id: p,
            household_id: hid[i],
            weight,
            origin: o[i],
            destination: d[i],
            tour_mode: mode[i].clone().unwrap_or_default(),
        });
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn s(v: &[&str]) -> Column {
        Column::Str(v.iter().map(|x| Some(x.to_string())).collect())
    }

    pub(crate) fn i(v: &[i64]) -> Column {
        Column::I64(v.to_vec())
    }

    /// Builds a table with the index column first.
    pub(crate) fn table(name: &str, index: &str, ids: &[i64], cols: Vec<(&str, Column)>) -> Table {
        let mut t = Table::new(name, index, ids.to_vec());
        for (n, c) in cols {
            t.set(n, c).unwrap();
        }
        t
    }

    #[test]
    fn columns_and_weights() {
        let hh = table(
            "households",
            "household_id",
            &[1, 2],
            vec![("sample_rate", Column::F64(vec![0.5, 0.25]))],
        );
        let run = ModelRun {
            households: hh.clone(),
            persons: table("persons", "person_id", &[], vec![]),
            tours: table("tours", "tour_id", &[], vec![]),
            trips: table("trips", "trip_id", &[], vec![]),
        };
        let w = run.household_weights().unwrap();
        assert_eq!(w[&1], 2.0);
        assert_eq!(w[&2], 4.0);
        assert!(run.is_sampled().unwrap());
        let f = table(
            "x",
            "id",
            &[1, 2],
            vec![
                ("a", Column::F64(vec![3.0, f64::NAN])),
                ("b", Column::F64(vec![1.5, 2.0])),
            ],
        );
        assert_eq!(opt_ints(&f, "a").unwrap(), vec![Some(3), None]);
        assert!(ints(&f, "a").is_err());
        assert!(opt_ints(&f, "b").is_err());
        assert!(matches!(
            ints(&f, "c"),
            Err(CheckError::MissingColumn { .. })
        ));
        let c = table(
            "x",
            "id",
            &[1, 2],
            vec![(
                "m",
                Column::Cat {
                    codes: vec![1, -1],
                    categories: vec!["A".into(), "B".into()],
                    ordered: false,
                },
            )],
        );
        assert_eq!(strs(&c, "m").unwrap(), vec![Some("B".into()), None]);
        let bad = table(
            "households",
            "household_id",
            &[1],
            vec![("sample_rate", Column::F64(vec![0.0]))],
        );
        let run2 = ModelRun {
            households: bad,
            ..run
        };
        assert!(run2.household_weights().is_err());
    }

    #[test]
    fn crosswalk_and_matrix() {
        let x = ZoneCrosswalk::new([
            (1, "500070001001".to_string()),
            (2, "500070002003".to_string()),
        ])
        .unwrap();
        assert_eq!(x.tract(2), Some("50007000200"));
        assert!(ZoneCrosswalk::new([(1, "5000700010".to_string())]).is_err());
        assert!(
            ZoneCrosswalk::new([
                (1, "500070001001".to_string()),
                (1, "500070001002".to_string())
            ])
            .is_err()
        );
        let m = ZoneMatrix::new(
            vec![10, 20],
            vec![1.0, 2.0, 3.0, f64::INFINITY],
            vec![0.5; 4],
            "t",
        )
        .unwrap();
        assert_eq!(m.time(10, 20), Some(2.0));
        assert_eq!(m.time(20, 10), Some(3.0));
        assert_eq!(m.time(20, 20), None);
        assert_eq!(m.time(30, 10), None);
        assert!(ZoneMatrix::new(vec![1], vec![], vec![], "t").is_err());
    }

    #[test]
    fn first_work_tour_per_person() {
        let hh = table("households", "household_id", &[1, 2], vec![]);
        let tours = table(
            "tours",
            "tour_id",
            &[10, 11, 12, 13, 14],
            vec![
                ("person_id", i(&[100, 100, 200, 200, 300])),
                ("household_id", i(&[1, 1, 2, 2, 2])),
                (
                    "primary_purpose",
                    s(&["work", "work", "shopping", "work", "atwork"]),
                ),
                (
                    "tour_category",
                    s(&[
                        "mandatory",
                        "mandatory",
                        "non_mandatory",
                        "mandatory",
                        "atwork",
                    ]),
                ),
                ("tour_type_num", i(&[2, 1, 1, 1, 1])),
                (
                    "tour_mode",
                    s(&["WALK", "BIKE", "WALK", "DRIVEALONEFREE", "WALK"]),
                ),
                ("origin", i(&[5, 5, 6, 6, 7])),
                ("destination", i(&[8, 9, 9, 10, 7])),
            ],
        );
        let run = ModelRun {
            households: hh,
            persons: table("persons", "person_id", &[], vec![]),
            tours,
            trips: table("trips", "trip_id", &[], vec![]),
        };
        let c = commutes(&run).unwrap();
        assert_eq!(c.len(), 2);
        // Person 100: tour_type_num 1 (tour 11) comes before tour 10.
        assert_eq!(
            (c[0].person_id, c[0].tour_mode.as_str(), c[0].destination),
            (100, "BIKE", 9)
        );
        assert_eq!(
            (c[1].person_id, c[1].tour_mode.as_str()),
            (200, "DRIVEALONEFREE")
        );
        assert_eq!(c[1].weight, 1.0);
    }
}
