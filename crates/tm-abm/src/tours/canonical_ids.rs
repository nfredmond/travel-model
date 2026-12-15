//! Tour, trip, and participant ID spaces (`abm/models/util/canonical_ids.py`).
//!
//! ActivitySim gives every possible tour of a person a fixed slot: it lists
//! every tour label the configuration allows (`work1`, `work2`, `eat1_2`,
//! `j_shopping1`, ...), sorts the labels, and numbers them. A tour's ID is
//! `person_id * number_of_labels + position_of_its_label`
//! (`canonical_ids.py:355-431`). Trips number within their tour, and joint
//! tour participants within their tour. The IDs seed the random streams of
//! the `tours`, `trips`, and `joint_tour_participants` channels, so they
//! must match exactly.
//!
//! The number of labels depends on the alternatives files of four tour
//! frequency models, so [`canonical_tours`] reads them the way upstream does,
//! including its fallbacks to default flavors when a file is missing or
//! cannot be read.

use tm_core::table::{Column, Table};

use crate::error::{Error, Result, bail};
use crate::pandas_csv::{CsvColumn, CsvFrame};
use crate::pipeline::Pipeline;
use crate::yaml::Value;

/// `MAX_PARTICIPANT_PNUM` (`canonical_ids.py:46`).
pub const MAX_PARTICIPANT_PNUM: i64 = 100;

/// Tour flavors: a tour type and the most tours of that type, in insertion
/// order (a Python dict).
pub type Flavors = Vec<(String, i64)>;

/// `participant_id = tour_id * MAX_PARTICIPANT_PNUM + PNUM`
/// (`canonical_ids.py:43-46`, `abm/models/joint_tour_participation.py`).
pub fn participant_id(tour_id: i64, pnum: i64) -> i64 {
    tour_id * MAX_PARTICIPANT_PNUM + pnum
}

/// `enumerate_tour_types` (`canonical_ids.py:49-57`): `eat1`, `business1`,
/// `business2`, ... in flavor order.
pub fn enumerate_tour_types(flavors: &Flavors) -> Vec<String> {
    let mut out = Vec::new();
    for (tour_type, max_count) in flavors {
        for n in 1..=*max_count {
            out.push(format!("{tour_type}{n}"));
        }
    }
    out
}

/// `read_alts_file` (`canonical_ids.py:60-66`): the alternatives file as
/// `read_model_alts` reads it (`pd.read_csv(comment="#")`), or `None` (an
/// empty DataFrame upstream) when the file is not in the config folders.
pub fn read_alts_file(p: &Pipeline, file_name: &str) -> Result<Option<CsvFrame>> {
    if p.config().dirs().find(file_name).is_none() {
        return Ok(None);
    }
    p.config().csv(file_name).map(Some)
}

/// The integer runs `re.findall(r"\d+", s)` finds, parsed with `int`.
fn digit_runs(s: &str) -> Vec<i64> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in s.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() {
            cur.push(ch);
        } else if !cur.is_empty() {
            // A run too long for i64 would be a Python big int; no config
            // column name has one.
            out.push(cur.parse::<i64>().unwrap_or(i64::MAX));
            cur.clear();
        }
    }
    out
}

/// `parse_tour_flavor_from_columns` (`canonical_ids.py:69-97`): the largest
/// number in any column name that contains `tour_flavor`, or -1.
pub fn parse_tour_flavor_from_columns(columns: &[String], tour_flavor: &str) -> i64 {
    columns
        .iter()
        .filter(|c| c.contains(tour_flavor))
        .flat_map(|c| digit_runs(c))
        .max()
        .unwrap_or(-1)
}

/// A flavors mapping from model settings (`MANDATORY_TOUR_FLAVORS` and the
/// like), or `None` when the key is absent or null.
fn provided_flavors(v: Option<&Value>, what: &str) -> Result<Option<Flavors>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Map(m)) => {
            let mut out = Vec::new();
            for (k, v) in m.iter() {
                match (k, v) {
                    (Value::Str(k), Value::Int(i)) => out.push((k.clone(), *i)),
                    _ => bail!("{what} must map tour types to integers"),
                }
            }
            Ok(Some(out))
        }
        Some(other) => bail!("{what} must be a mapping, found {}", other.type_name()),
    }
}

/// `determine_mandatory_tour_flavors` (`canonical_ids.py:100-132`): the
/// largest work and school numbers among the spec's column names, unless
/// `MANDATORY_TOUR_FLAVORS` is given, falling back to `default` when either
/// is missing.
pub fn determine_mandatory_tour_flavors(
    provided: Option<Flavors>,
    spec_columns: &[String],
    default: Flavors,
) -> Flavors {
    let parsed: Flavors = vec![
        (
            "work".to_string(),
            parse_tour_flavor_from_columns(spec_columns, "work"),
        ),
        (
            "school".to_string(),
            parse_tour_flavor_from_columns(spec_columns, "school"),
        ),
    ];
    // canonical_ids.py:109-111
    let valid = parsed[0].1 >= 1 && parsed[1].1 >= 1;
    if let Some(p) = provided {
        return p;
    }
    if !valid {
        return default;
    }
    parsed
}

/// `determine_non_mandatory_tour_max_extension` (`canonical_ids.py:135-152`).
pub fn determine_non_mandatory_tour_max_extension(
    provided: Option<i64>,
    extension_probs_columns: &[String],
    default_max_extension: i64,
) -> i64 {
    let max_extension = parse_tour_flavor_from_columns(extension_probs_columns, "tour");
    if let Some(p) = provided {
        return p;
    }
    if max_extension >= 0 {
        return max_extension;
    }
    default_max_extension
}

/// Whether every value's `str()` passes Python's `str.isnumeric()`
/// (`all(alts[c].astype(str).str.isnumeric())`, `canonical_ids.py:185`).
fn all_isnumeric(c: &CsvColumn) -> bool {
    let isnumeric = |s: &str| !s.is_empty() && s.chars().all(char::is_numeric);
    match c {
        // str(int) is digits, with a minus sign for negatives.
        CsvColumn::Int(v) => v.iter().all(|&x| x >= 0),
        // str(float) always has a '.' (or is 'nan', 'inf').
        CsvColumn::Float(v) => v.is_empty(),
        // 'True' / 'False'
        CsvColumn::Bool(v) => v.is_empty(),
        // NaN prints as 'nan'
        CsvColumn::Str(v) => v.iter().all(|s| s.as_deref().is_some_and(isnumeric)),
    }
}

/// `determine_flavors_from_alts_file` (`canonical_ids.py:155-209`): for each
/// alternatives column (other than `tot_tours`) whose values all print as
/// digits, the column's maximum plus `max_extension`; the provided flavors
/// win; the defaults stand in when the file gives none.
pub fn determine_flavors_from_alts_file(
    alts: Option<&CsvFrame>,
    provided: Option<Flavors>,
    default: Flavors,
    max_extension: i64,
) -> Result<Flavors> {
    let mut flavors: Flavors = Vec::new();
    if let Some(alts) = alts {
        for (name, col) in alts.names.iter().zip(&alts.columns) {
            if name == "tot_tours" || !all_isnumeric(col) {
                continue;
            }
            match col {
                // int(alts[c].max() + max_extension); an empty column's max
                // is NaN and int(NaN) raises ValueError, caught upstream.
                CsvColumn::Int(v) => match v.iter().max() {
                    Some(m) => flavors.push((name.clone(), m + max_extension)),
                    None => {
                        flavors.clear();
                        break;
                    }
                },
                CsvColumn::Str(_) => bail!(
                    "alternatives column '{name}' holds numbers as text; upstream adds an integer to its string maximum and raises TypeError"
                ),
                _ => {
                    flavors.clear();
                    break;
                }
            }
        }
    }
    // canonical_ids.py:187-189
    let valid = !flavors.is_empty() && flavors.iter().all(|(_, n)| *n >= 0);
    if let Some(p) = provided {
        return Ok(p);
    }
    if !valid {
        return Ok(default);
    }
    Ok(flavors)
}

/// Whether the school escorting model is part of the run
/// (`canonical_ids.py:334-337`).
fn school_escorting_runs(p: &Pipeline) -> Result<bool> {
    if p.has_table("school_escort_tours") {
        return Ok(true);
    }
    Ok(p.config()
        .settings()
        .models()?
        .is_some_and(|m| m.iter().any(|s| s == "school_escorting")))
}

/// The flavors of each tour family, as `canonical_tours` determines them.
#[derive(Clone, Debug, PartialEq)]
pub struct TourFlavors {
    pub non_mandatory: Flavors,
    pub mandatory: Flavors,
    pub atwork: Flavors,
    pub joint: Flavors,
    /// `NUM_ESCORTEES`-based flavors when school escorting runs.
    pub school_escort: Option<Flavors>,
}

/// The flavors `canonical_tours` reads from the configuration
/// (`canonical_ids.py:221-346`).
pub fn tour_flavors(p: &Pipeline) -> Result<TourFlavors> {
    let cfg = p.config();
    // ---- non_mandatory (canonical_ids.py:221-256)
    let nm_settings = cfg.model_settings("non_mandatory_tour_frequency.yaml")?;
    let nm_alts = read_alts_file(p, "non_mandatory_tour_frequency_alternatives.csv")?;
    let ext_columns = match read_alts_file(p, "non_mandatory_tour_frequency_extension_probs.csv")? {
        Some(f) => f.names,
        None => Vec::new(),
    };
    let max_extension = determine_non_mandatory_tour_max_extension(
        nm_settings.opt_i64("MAX_EXTENSION")?,
        &ext_columns,
        2,
    );
    let default_nm: Flavors = vec![
        ("escort".into(), 2 + max_extension),
        ("shopping".into(), 1 + max_extension),
        ("othmaint".into(), 1 + max_extension),
        ("othdiscr".into(), 1 + max_extension),
        ("eatout".into(), 1 + max_extension),
        ("social".into(), 1 + max_extension),
    ];
    let non_mandatory = determine_flavors_from_alts_file(
        nm_alts.as_ref(),
        provided_flavors(
            nm_settings.get("NON_MANDATORY_TOUR_FLAVORS"),
            "NON_MANDATORY_TOUR_FLAVORS",
        )?,
        default_nm,
        max_extension,
    )?;

    // ---- mandatory (canonical_ids.py:260-274)
    let mtf_settings = cfg.model_settings("mandatory_tour_frequency.yaml")?;
    let mtf_spec = mtf_settings
        .opt_str("SPEC")?
        .unwrap_or_else(|| "mandatory_tour_frequency.csv".to_string());
    let spec_columns = match read_alts_file(p, &mtf_spec)? {
        Some(f) => f.names,
        None => Vec::new(),
    };
    let mandatory = determine_mandatory_tour_flavors(
        provided_flavors(
            mtf_settings.get("MANDATORY_TOUR_FLAVORS"),
            "MANDATORY_TOUR_FLAVORS",
        )?,
        &spec_columns,
        vec![("work".into(), 2), ("school".into(), 2)],
    );

    // ---- atwork (canonical_ids.py:276-289)
    let atwork_settings = cfg.model_settings("atwork_subtour_frequency.yaml")?;
    let atwork_alts = read_alts_file(p, "atwork_subtour_frequency_alternatives.csv")?;
    let atwork = determine_flavors_from_alts_file(
        atwork_alts.as_ref(),
        provided_flavors(
            atwork_settings.get("ATWORK_SUBTOUR_FLAVORS"),
            "ATWORK_SUBTOUR_FLAVORS",
        )?,
        vec![
            ("eat".into(), 1),
            ("business".into(), 2),
            ("maint".into(), 1),
        ],
        0,
    )?;

    // ---- joint (canonical_ids.py:302-323)
    let jtf_settings = cfg.model_settings("joint_tour_frequency.yaml")?;
    let jtf_alts = read_alts_file(p, "joint_tour_frequency_alternatives.csv")?;
    let joint = determine_flavors_from_alts_file(
        jtf_alts.as_ref(),
        provided_flavors(jtf_settings.get("JOINT_TOUR_FLAVORS"), "JOINT_TOUR_FLAVORS")?,
        vec![
            ("shopping".into(), 2),
            ("othmaint".into(), 2),
            ("othdiscr".into(), 2),
            ("eatout".into(), 2),
            ("social".into(), 2),
        ],
        0,
    )?;

    // ---- school escorting (canonical_ids.py:332-348)
    let school_escort = if school_escorting_runs(p)? {
        let se = cfg.model_settings("school_escorting.yaml")?;
        let n = se.opt_i64("NUM_ESCORTEES")?.unwrap_or(3);
        Some(vec![("escort".to_string(), 2 * n)])
    } else {
        None
    };

    Ok(TourFlavors {
        non_mandatory,
        mandatory,
        atwork,
        joint,
        school_escort,
    })
}

/// The sorted labels of every possible tour (`canonical_tours`,
/// `canonical_ids.py:212-352`) from the flavors.
pub fn canonical_tours_from_flavors(f: &TourFlavors) -> Result<Vec<String>> {
    let non_mandatory_channels = enumerate_tour_types(&f.non_mandatory);
    let mandatory_channels = enumerate_tour_types(&f.mandatory);
    // canonical_ids.py:295-300: subtours of each work tour get its number.
    let Some(&(_, max_work_tours)) = f.mandatory.iter().find(|(t, _)| t == "work") else {
        bail!("mandatory tour flavors have no 'work' entry (upstream raises KeyError)");
    };
    let mut atwork_channels = Vec::new();
    for c in enumerate_tour_types(&f.atwork) {
        for i in 0..max_work_tours {
            atwork_channels.push(format!("{c}_{}", i + 1));
        }
    }
    let joint_channels: Vec<String> = enumerate_tour_types(&f.joint)
        .into_iter()
        .map(|c| format!("j_{c}"))
        .collect();
    let mut sub_channels: Vec<String> = non_mandatory_channels
        .into_iter()
        .chain(mandatory_channels)
        .chain(atwork_channels)
        .chain(joint_channels)
        .collect();
    if let Some(se) = &f.school_escort {
        sub_channels.extend(
            enumerate_tour_types(se)
                .into_iter()
                .map(|c| format!("se_{c}")),
        );
    }
    // canonical_ids.py:350: Python sorts str by code point, as Rust does.
    sub_channels.sort();
    Ok(sub_channels)
}

/// `canonical_tours(state)` (`canonical_ids.py:212-352`).
pub fn canonical_tours(p: &Pipeline) -> Result<Vec<String>> {
    canonical_tours_from_flavors(&tour_flavors(p)?)
}

/// What kind of tours [`set_tour_index`] numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TourIndexKind<'a> {
    /// Column holding the parent work tour's `tour_num` (at-work subtours).
    pub parent_tour_num_col: Option<&'a str>,
    pub is_joint: bool,
    pub is_school_escorting: bool,
}

/// An integer column's values printed as Python's `map(str)` prints them
/// (after `astype(np.int64)` for the parent tour number,
/// `canonical_ids.py:392-396`).
fn int_strings(c: &Column, what: &str) -> Result<Vec<String>> {
    if let Some(v) = c.to_i64() {
        return Ok(v.into_iter().map(|x| x.to_string()).collect());
    }
    match c.to_f64() {
        Some(v) => v
            .into_iter()
            .map(|x| {
                if x.is_finite() {
                    // astype(np.int64) truncates toward zero.
                    Ok((x.trunc() as i64).to_string())
                } else {
                    bail!("{what} holds {x}, which astype(np.int64) cannot convert")
                }
            })
            .collect(),
        None => bail!("{what} is {}, not a number", c.dtype()),
    }
}

/// `set_tour_index` (`canonical_ids.py:355-431`) with the canonical labels
/// given: replace the index of `tours` with stable tour IDs.
///
/// The label of a tour is `tour_type` followed by `tour_type_num`
/// (`:386`), then `_<parent tour num>` for subtours (`:388-398`), with a
/// `j_` prefix for joint tours (`:400-401`) and `se_` for school escort
/// tours (`:403-404`). Its position among `possible_tours` is added to
/// `person_id * len(possible_tours)` (`:407-414`). An unknown label or a
/// repeated ID is an error, as upstream raises.
pub fn set_tour_index_with(
    tours: &mut Table,
    possible_tours: &[String],
    kind: TourIndexKind<'_>,
) -> Result<()> {
    let n = tours.len();
    let tour_types = tm_expr::array::labels(tours.column("tour_type")?)
        .map_err(|e| Error::new(e.message).context("tours.tour_type"))?;
    let nums = int_strings(tours.column("tour_type_num")?, "tours.tour_type_num")?;
    let parent = match kind.parent_tour_num_col {
        Some(c) => Some(int_strings(tours.column(c)?, c)?),
        None => None,
    };
    let Some(person_id) = tours.column("person_id")?.to_i64() else {
        bail!(
            "tours.person_id is {}; tour IDs need integer person IDs",
            tours.column("person_id")?.dtype()
        );
    };
    let count = possible_tours.len() as i64;
    let mut ids = Vec::with_capacity(n);
    for i in 0..n {
        // astype(str) of a missing tour type is 'nan'
        let tt = tour_types[i].as_deref().unwrap_or("nan");
        let mut label = format!("{tt}{}", nums[i]);
        if let Some(pn) = &parent {
            label = format!("{label}_{}", pn[i]);
        }
        if kind.is_joint {
            label = format!("j_{label}");
        }
        if kind.is_school_escorting {
            label = format!("se_{label}");
        }
        // canonical_ids.py:407-412: replace, then to_numeric(errors="raise")
        let Some(pos) = possible_tours.iter().position(|t| *t == label) else {
            match label.parse::<i64>() {
                Ok(_) => bail!(
                    "tour label '{label}' is not a canonical tour; upstream would take it as a number"
                ),
                Err(_) => bail!("tour label '{label}' is not a canonical tour"),
            }
        };
        // canonical_ids.py:414
        ids.push(person_id[i] * count + pos as i64);
    }
    // canonical_ids.py:416-426
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    if let Some(w) = sorted.windows(2).find(|w| w[0] == w[1]) {
        bail!("tours.tour_id not unique: {} appears twice", w[0]);
    }
    // canonical_ids.py:428: set_index drops the tour_id column it added.
    let mut out = Table::new(tours.name(), "tour_id", ids);
    for c in tours.column_names() {
        out.set(c, tours.column(c)?.clone())?;
    }
    *tours = out;
    Ok(())
}

/// `set_tour_index(state, tours, ...)` (`canonical_ids.py:355-431`).
pub fn set_tour_index(p: &Pipeline, tours: &mut Table, kind: TourIndexKind<'_>) -> Result<()> {
    let possible = canonical_tours(p)?;
    set_tour_index_with(tours, &possible, kind)
}

/// `determine_max_trips_per_leg` (`canonical_ids.py:434-466`): one more than
/// the largest stop count in `stop_frequency_alternatives.csv`, unless
/// `MAX_TRIPS_PER_LEG` is set; 4 if the file gives nothing usable.
pub fn determine_max_trips_per_leg(p: &Pipeline) -> Result<i64> {
    let settings = p.config().model_settings("stop_frequency.yaml")?;
    let provided = settings.opt_i64("MAX_TRIPS_PER_LEG")?;
    let mut from_file = None;
    if let Some(alts) = read_alts_file(p, "stop_frequency_alternatives.csv")? {
        let mut maxes = Vec::new();
        for c in &alts.columns {
            if !all_isnumeric(c) {
                continue;
            }
            match c {
                CsvColumn::Int(v) => {
                    if let Some(m) = v.iter().max() {
                        maxes.push(*m);
                    }
                }
                _ => bail!(
                    "stop_frequency_alternatives.csv: a numeric column upstream cannot take int() of"
                ),
            }
        }
        // canonical_ids.py:450-452: max([]) raises ValueError, caught.
        if let Some(m) = maxes.iter().max() {
            let max_trips_per_leg = m + 1;
            // Upstream leaves `valid_max_trips` unset when this is 1 or less
            // and then fails with NameError unless MAX_TRIPS_PER_LEG is set.
            if max_trips_per_leg > 1 {
                from_file = Some(max_trips_per_leg);
            } else if provided.is_none() {
                bail!(
                    "stop_frequency_alternatives.csv allows no stops; upstream fails with NameError"
                );
            }
        }
    }
    if let Some(p) = provided {
        return Ok(p);
    }
    Ok(from_file.unwrap_or(4))
}

/// `set_trip_index` (`canonical_ids.py:469-482`) with the trips per leg
/// given: `trip_id = tour_id * (2 * max_trips_per_leg) + canonical_trip_num`,
/// where the canonical trip number is `trip_num` outbound and
/// `max_trips_per_leg + trip_num` inbound.
pub fn set_trip_index_with(
    trips: &mut Table,
    tour_id_column: &str,
    max_trips_per_leg: i64,
) -> Result<()> {
    let Some(tour_id) = trips.column(tour_id_column)?.to_i64() else {
        bail!("trips.{tour_id_column} is not an integer column");
    };
    let outbound = match trips.column("outbound")? {
        Column::Bool(v) => v.clone(),
        other => bail!("trips.outbound is {}, not bool", other.dtype()),
    };
    let Some(trip_num) = trips.column("trip_num")?.to_i64() else {
        bail!("trips.trip_num is not an integer column");
    };
    let ids: Vec<i64> = (0..trips.len())
        .map(|i| {
            // canonical_ids.py:475
            let canonical = i64::from(!outbound[i]) * max_trips_per_leg + trip_num[i];
            // canonical_ids.py:476-478
            tour_id[i] * (2 * max_trips_per_leg) + canonical
        })
        .collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    if let Some(w) = sorted.windows(2).find(|w| w[0] == w[1]) {
        bail!("trip_id not unique: {} appears twice", w[0]);
    }
    let mut out = Table::new(trips.name(), "trip_id", ids);
    for c in trips.column_names() {
        out.set(c, trips.column(c)?.clone())?;
    }
    *trips = out;
    Ok(())
}

/// `set_trip_index(state, trips, tour_id_column)` (`canonical_ids.py:469-482`).
pub fn set_trip_index(p: &Pipeline, trips: &mut Table, tour_id_column: &str) -> Result<()> {
    let m = determine_max_trips_per_leg(p)?;
    set_trip_index_with(trips, tour_id_column, m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn flavor_columns_parse_like_the_regex() {
        let cols = s(&[
            "Label",
            "Description",
            "Expression",
            "work1",
            "work2",
            "school1",
            "school2",
            "work_and_school",
        ]);
        assert_eq!(parse_tour_flavor_from_columns(&cols, "work"), 2);
        assert_eq!(parse_tour_flavor_from_columns(&cols, "school"), 2);
        assert_eq!(parse_tour_flavor_from_columns(&cols, "escort"), -1);
        let ext = s(&[
            "ptype",
            "has_mandatory_tour",
            "has_joint_tour",
            "nonmandatory_tour_type",
            "0_tours",
            "1_tours",
            "2_tours",
        ]);
        assert_eq!(determine_non_mandatory_tour_max_extension(None, &ext, 2), 2);
        assert_eq!(
            determine_non_mandatory_tour_max_extension(Some(5), &ext, 2),
            5
        );
        assert_eq!(determine_non_mandatory_tour_max_extension(None, &[], 2), 2);
        assert_eq!(digit_runs("a12b3"), vec![12, 3]);
    }

    #[test]
    fn mandatory_flavors_fall_back() {
        let d = vec![("work".to_string(), 2), ("school".to_string(), 2)];
        let got = determine_mandatory_tour_flavors(None, &s(&["work1", "school3"]), d.clone());
        assert_eq!(got, vec![("work".into(), 1), ("school".into(), 3)]);
        assert_eq!(
            determine_mandatory_tour_flavors(None, &s(&["work1"]), d.clone()),
            d
        );
        let provided = vec![("work".to_string(), 7)];
        assert_eq!(
            determine_mandatory_tour_flavors(Some(provided.clone()), &[], d),
            provided
        );
    }

    #[test]
    fn alts_flavors_skip_text_and_totals() {
        let alts = CsvFrame {
            names: s(&["alt", "eat", "business", "tot_tours", "bad"]),
            columns: vec![
                CsvColumn::Str(vec![Some("no_subtours".into()), Some("eat".into())]),
                CsvColumn::Int(vec![0, 1]),
                CsvColumn::Int(vec![2, 0]),
                CsvColumn::Int(vec![9, 9]),
                CsvColumn::Int(vec![-1, 0]),
            ],
        };
        let got = determine_flavors_from_alts_file(Some(&alts), None, vec![], 1).unwrap();
        assert_eq!(got, vec![("eat".into(), 2), ("business".into(), 3)]);
        let d = vec![("x".to_string(), 1)];
        assert_eq!(
            determine_flavors_from_alts_file(None, None, d.clone(), 0).unwrap(),
            d
        );
    }

    #[test]
    fn canonical_labels_and_ids() {
        let f = TourFlavors {
            non_mandatory: vec![("escort".into(), 1)],
            mandatory: vec![("work".into(), 2), ("school".into(), 1)],
            atwork: vec![("eat".into(), 1)],
            joint: vec![("shopping".into(), 1)],
            school_escort: None,
        };
        let labels = canonical_tours_from_flavors(&f).unwrap();
        assert_eq!(
            labels,
            s(&[
                "eat1_1",
                "eat1_2",
                "escort1",
                "j_shopping1",
                "school1",
                "work1",
                "work2"
            ])
        );
        let mut t = Table::new("tours", "", vec![0, 1, 2]);
        t.set("person_id", Column::I64(vec![10, 10, 11])).unwrap();
        t.set(
            "tour_type",
            Column::Str(vec![
                Some("work".into()),
                Some("school".into()),
                Some("eat".into()),
            ]),
        )
        .unwrap();
        t.set("tour_type_num", Column::I8(vec![2, 1, 1])).unwrap();
        t.set("parent_tour_num", Column::I8(vec![1, 1, 2])).unwrap();
        let mut sub = t.clone();
        set_tour_index_with(&mut t, &labels, TourIndexKind::default()).unwrap_err();
        // the subtour label needs the parent number
        set_tour_index_with(
            &mut sub,
            &labels,
            TourIndexKind {
                parent_tour_num_col: Some("parent_tour_num"),
                ..Default::default()
            },
        )
        .unwrap_err();
        let mut ok = Table::new("tours", "", vec![0, 1]);
        ok.set("person_id", Column::I64(vec![10, 10])).unwrap();
        ok.set(
            "tour_type",
            Column::Str(vec![Some("work".into()), Some("school".into())]),
        )
        .unwrap();
        ok.set("tour_type_num", Column::I8(vec![2, 1])).unwrap();
        set_tour_index_with(&mut ok, &labels, TourIndexKind::default()).unwrap();
        assert_eq!(ok.index(), [10 * 7 + 6, 10 * 7 + 4]);
        assert_eq!(ok.index_name(), "tour_id");
        assert_eq!(
            ok.column_names(),
            ["person_id", "tour_type", "tour_type_num"]
        );
        let mut j = Table::new("tours", "", vec![0]);
        j.set("person_id", Column::I64(vec![3])).unwrap();
        j.set("tour_type", Column::Str(vec![Some("shopping".into())]))
            .unwrap();
        j.set("tour_type_num", Column::I8(vec![1])).unwrap();
        set_tour_index_with(
            &mut j,
            &labels,
            TourIndexKind {
                is_joint: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(j.index(), [3 * 7 + 3]);
        let mut e = Table::new("tours", "", vec![0]);
        e.set("person_id", Column::I64(vec![3])).unwrap();
        e.set("tour_type", Column::Str(vec![Some("eat".into())]))
            .unwrap();
        e.set("tour_type_num", Column::I8(vec![1])).unwrap();
        e.set("parent_tour_num", Column::F64(vec![2.0])).unwrap();
        set_tour_index_with(
            &mut e,
            &labels,
            TourIndexKind {
                parent_tour_num_col: Some("parent_tour_num"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(e.index(), [3 * 7 + 1]);
    }

    #[test]
    fn trip_ids_number_within_tours() {
        let mut t = Table::new("trips", "", vec![0, 1, 2, 3]);
        t.set("tour_id", Column::I64(vec![5, 5, 5, 6])).unwrap();
        t.set("outbound", Column::Bool(vec![true, true, false, true]))
            .unwrap();
        t.set("trip_num", Column::I64(vec![1, 2, 1, 1])).unwrap();
        set_trip_index_with(&mut t, "tour_id", 4).unwrap();
        assert_eq!(t.index(), [41, 42, 45, 49]);
        assert_eq!(t.index_name(), "trip_id");
        assert_eq!(participant_id(123, 2), 12302);
    }
}
