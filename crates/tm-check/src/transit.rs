//! Transit: the model's transit trips against NTD boardings for the
//! agencies matched to the region (see `tm_data::ntd` for the matching
//! rule, which is shown with every agency).
//!
//! The model counts linked trips: one trip from origin to destination, even
//! with a transfer. NTD counts unlinked passenger trips: one per boarding, so
//! a trip with one transfer is two. When the run loaded its transit trips
//! onto routes ([`ModelBoardings`], from `results/transit_routes.csv`), its
//! boardings by class are set beside NTD's boardings, and linked trips stay
//! a separate column; otherwise linked trips alone are set beside them.
//!
//! Only full reporters give NTD an average typical weekday figure. Reduced
//! and rural reporters give annual totals only, so for many small regions
//! there is no weekday count at all. The comparison then says so and shows
//! the annual totals; it never shows a weekday figure of zero for an agency
//! that reported none.

use std::collections::BTreeMap;

use tm_data::ntd::{NtdMatchRule, NtdRegion};

use crate::guidelines;
use crate::model::{CheckError, ModelRun, Result, ids, ints, strs};
use crate::report::{Cell, Comparison, SourceNote, Table, Unit, thousands};

/// MTC Travel Model One's five transit classes, by the suffix of the trip
/// mode (`WALK_LOC`, `DRIVE_EXP`, ...).
pub const CLASSES: [(&str, &str); 5] = [
    ("LOC", "Local bus"),
    ("EXP", "Express bus"),
    ("LRF", "Light rail, streetcar, and ferry"),
    ("HVY", "Heavy rail"),
    ("COM", "Commuter rail"),
];

/// The model class an NTD mode code is compared with, or `None` for modes
/// the model does not have (demand response, vanpool).
pub fn ntd_class(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "MB" | "TB" | "PB" | "JT" => "LOC",
        "CB" | "RB" => "EXP",
        "LR" | "SR" | "FB" | "CC" | "MG" | "IP" | "TR" => "LRF",
        "HR" => "HVY",
        "CR" | "YR" | "AR" => "COM",
        _ => return None,
    })
}

const WEEKDAY: &str = "Average Typical Weekday";
const ANNUAL: &str = "Annual Total";
const NO_WEEKDAY: &str = "the agencies counted here report annual totals only";

/// "1 agency" or "3 agencies".
fn agencies(n: usize) -> String {
    if n == 1 {
        "1 agency".into()
    } else {
        format!("{n} agencies")
    }
}

/// People on each row of the trips table. A joint tour's trips appear once
/// in the table, for the whole travel party, so each counts once for every
/// person on the tour (`number_of_participants` of the tours table). `None`
/// when either table lacks the column that links them.
fn party_sizes(run: &ModelRun) -> Result<Option<Vec<f64>>> {
    if !(run.trips.has("tour_id") && run.tours.has("number_of_participants")) {
        return Ok(None);
    }
    let tour_ids = ids(&run.tours, "tour_id")?;
    let n = ints(&run.tours, "number_of_participants")?;
    let by_tour: BTreeMap<i64, i64> = tour_ids.into_iter().zip(n).collect();
    let trip_ids = ids(&run.trips, "trip_id")?;
    let tours = ints(&run.trips, "tour_id")?;
    let mut out = Vec::with_capacity(tours.len());
    for (i, t) in tours.iter().enumerate() {
        let p = by_tour.get(t).ok_or_else(|| {
            CheckError::Invalid(format!(
                "trip {} names tour {t}, which is not in the tours table",
                trip_ids[i]
            ))
        })?;
        out.push((*p).max(1) as f64);
    }
    Ok(Some(out))
}

/// Model boardings on one GTFS agency's routes of one transit class, over
/// the model day.
#[derive(Clone, Debug, PartialEq)]
pub struct AgencyBoardings {
    pub feed_id: String,
    pub agency_name: String,
    /// `LOC` ... `COM`.
    pub class: String,
    pub boardings: f64,
}

/// The model's transit boardings from its transit assignment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelBoardings {
    /// By feed, agency, and class, in that order.
    pub agencies: Vec<AgencyBoardings>,
    /// Actual routed trips by path class. Older runs can omit the path table.
    pub linked_by_class: Option<BTreeMap<String, f64>>,
    /// Where they come from, for the notes.
    pub source: String,
}

impl ModelBoardings {
    /// Boardings of one class, all agencies.
    pub fn class(&self, k: &str) -> f64 {
        self.agencies
            .iter()
            .filter(|a| a.class == k)
            .map(|a| a.boardings)
            .sum()
    }
}

/// A name for matching: lower case, letters and digits only.
fn name_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The NTD agency a GTFS agency name matches, when exactly one counted or
/// listed NTD agency has the same name, or "doing business as" the same
/// name, letters and digits compared without case. Anything looser is left
/// unmatched.
fn ntd_match<'a>(gtfs_name: &str, ntd: &'a NtdRegion) -> Option<&'a str> {
    let k = name_key(gtfs_name);
    if k.is_empty() {
        return None;
    }
    let hits: Vec<&str> = ntd
        .agencies
        .iter()
        .filter(|m| {
            let n = &m.agency.name;
            name_key(n) == k
                || n.split_once("dba:")
                    .or_else(|| n.split_once("dba"))
                    .is_some_and(|(_, d)| name_key(d) == k)
        })
        .map(|m| m.agency.ntd_id.as_str())
        .collect();
    (hits.len() == 1).then(|| hits[0])
}

/// Compares transit trips with boardings, with linked trips alone on the
/// model side.
pub fn transit_boardings(run: &ModelRun, ntd: &NtdRegion) -> Result<Comparison> {
    transit_boardings_with(run, ntd, None)
}

/// Compares transit with NTD boardings: model boardings by class when the
/// run has them, and model linked trips beside them.
pub fn transit_boardings_with(
    run: &ModelRun,
    ntd: &NtdRegion,
    boardings: Option<&ModelBoardings>,
) -> Result<Comparison> {
    let routed = boardings.and_then(|b| b.linked_by_class.as_ref());
    let party = if routed.is_none() {
        party_sizes(run)?
    } else {
        None
    };
    let model = if let Some(loaded) = routed {
        CLASSES
            .iter()
            .map(|&(key, _)| (key, loaded.get(key).copied().unwrap_or_default()))
            .collect::<BTreeMap<_, _>>()
    } else {
        let w = run.household_weights()?;
        let trip_ids = ids(&run.trips, "trip_id")?;
        let hid = ints(&run.trips, "household_id")?;
        let mode = strs(&run.trips, "trip_mode")?;
        let mut model: BTreeMap<&str, f64> = BTreeMap::new();
        for i in 0..hid.len() {
            let Some(m) = mode[i].as_deref() else {
                continue;
            };
            let Some(sfx) = m.strip_prefix("WALK_").or_else(|| m.strip_prefix("DRIVE_")) else {
                continue;
            };
            if let Some((k, _)) = CLASSES.iter().find(|(k, _)| *k == sfx) {
                let wt = *w.get(&hid[i]).ok_or_else(|| {
                    CheckError::Invalid(format!(
                        "trip {} names household {}, which is not in the households table",
                        trip_ids[i], hid[i]
                    ))
                })?;
                *model.entry(k).or_default() += wt * party.as_ref().map_or(1.0, |p| p[i]);
            }
        }
        model
    };
    let counted: Vec<&str> = ntd.counted().map(|a| a.ntd_id.as_str()).collect();
    let mut weekday: BTreeMap<&str, f64> = BTreeMap::new();
    let mut annual: BTreeMap<&str, f64> = BTreeMap::new();
    let mut not_modeled_weekday = 0.0;
    for r in ntd
        .service
        .iter()
        .filter(|r| counted.contains(&r.ntd_id.as_str()))
    {
        let v = r.upt.unwrap_or(0) as f64;
        let k = ntd_class(&r.mode);
        if r.time_period == WEEKDAY {
            match k {
                Some(k) => *weekday.entry(k).or_default() += v,
                None => not_modeled_weekday += v,
            }
        } else if r.time_period == ANNUAL
            && let Some(k) = k
        {
            *annual.entry(k).or_default() += v;
        }
    }
    // Which counted agencies report weekday figures at all.
    let mut no_weekday: Vec<String> = Vec::new();
    let mut with_weekday = 0usize;
    for a in ntd.counted() {
        let has_weekday = ntd
            .service
            .iter()
            .any(|r| r.ntd_id == a.ntd_id && r.time_period == WEEKDAY);
        let has_any = ntd
            .service
            .iter()
            .any(|r| r.ntd_id == a.ntd_id && r.upt.unwrap_or(0) > 0);
        if has_weekday {
            with_weekday += 1;
        } else if has_any {
            no_weekday.push(format!("{} ({})", a.name, a.ntd_id));
        }
    }

    let mut c = Comparison::new("transit", "Transit trips against NTD boardings");
    let mut t = Table::new(
        "by_class",
        "Average weekday: model boardings and linked transit trips beside NTD boardings, by transit class",
        &[
            ("model_trips", "Model linked trips", Unit::Count),
            ("model_boardings", "Model boardings", Unit::Count),
            (
                "ntd_weekday_boardings",
                "NTD boardings, average typical weekday",
                Unit::Count,
            ),
            (
                "boardings_ratio",
                "Model boardings per NTD boarding",
                Unit::Ratio,
            ),
            ("ratio", "Model linked trips per NTD boarding", Unit::Ratio),
            (
                "ntd_annual_boardings",
                "NTD boardings, annual total",
                Unit::Count,
            ),
        ],
    );
    const NO_ASSIGNMENT: &str = "the run did not load transit trips onto routes";
    let boards_cell = |v: Option<f64>| match (boardings, v) {
        (Some(_), Some(v)) => Cell::Number(v),
        _ => Cell::Missing(NO_ASSIGNMENT.into()),
    };
    let ratio_cell = |num: Option<f64>, den: Option<f64>| match (num, den) {
        (Some(n), Some(d)) if d > 0.0 => Cell::Number(n / d),
        (None, _) => Cell::Missing(NO_ASSIGNMENT.into()),
        _ => Cell::Missing("no weekday boardings".into()),
    };
    let (mut tm, mut tw, mut ta, mut tb) = (0.0, 0.0, 0.0, 0.0);
    for (k, label) in CLASSES {
        let m = model.get(k).copied().unwrap_or(0.0);
        let b = boardings.map(|x| x.class(k));
        let wv = weekday.get(k).copied();
        let a = annual.get(k).copied();
        if m == 0.0 && b.unwrap_or(0.0) == 0.0 && wv.is_none() && a.is_none() {
            continue;
        }
        tm += m;
        tb += b.unwrap_or(0.0);
        tw += wv.unwrap_or(0.0);
        ta += a.unwrap_or(0.0);
        // A class with an annual total and no weekday row was reported, by
        // an agency that gives annual totals only: missing, never zero.
        let none = if a.is_some() {
            "the counted agencies that run this class report annual totals only"
        } else {
            "no counted agency reports this class"
        };
        t.push(
            k,
            label,
            vec![
                Cell::Number(m),
                boards_cell(b),
                wv.map_or(Cell::Missing(none.into()), Cell::Number),
                ratio_cell(b, wv),
                match wv {
                    Some(x) if x > 0.0 => Cell::Number(m / x),
                    _ => Cell::Missing("no weekday boardings".into()),
                },
                a.map_or(
                    Cell::Missing("no counted agency reports this class".into()),
                    Cell::Number,
                ),
            ],
        );
    }
    let any_weekday = with_weekday > 0;
    t.push(
        "fixed_route",
        "All fixed-route transit",
        vec![
            Cell::Number(tm),
            boards_cell(Some(tb)),
            if any_weekday {
                Cell::Number(tw)
            } else {
                Cell::Missing(NO_WEEKDAY.into())
            },
            if any_weekday {
                ratio_cell(boardings.map(|_| tb), Some(tw))
            } else {
                Cell::Missing("no weekday boardings".into())
            },
            if any_weekday && tw > 0.0 {
                Cell::Number(tm / tw)
            } else {
                Cell::Missing("no weekday boardings".into())
            },
            Cell::Number(ta),
        ],
    );
    t.push(
        "not_modeled",
        "Demand response and vanpool (not in the model)",
        vec![
            Cell::Missing("the model has no demand-response or vanpool mode".into()),
            Cell::Missing("the model has no demand-response or vanpool mode".into()),
            if any_weekday {
                Cell::Number(not_modeled_weekday)
            } else {
                Cell::Missing(NO_WEEKDAY.into())
            },
            Cell::Missing("not compared".into()),
            Cell::Missing("not compared".into()),
            Cell::Missing("see the agency table".into()),
        ],
    );
    c.tables.push(t);

    let mut at = Table::new(
        "agencies",
        "NTD agencies listed for the region",
        &[
            ("rule", "Counted?", Unit::Text),
            ("city", "Reporting city", Unit::Text),
            ("reporter_type", "Reporter type", Unit::Text),
            ("uza", "Primary urbanized area", Unit::Text),
            (
                "service_area_population",
                "Service area population (agency's report)",
                Unit::Count,
            ),
            (
                "weekday_fixed_route",
                "Weekday boardings, fixed route",
                Unit::Count,
            ),
            (
                "weekday_not_modeled",
                "Weekday boardings, demand response and vanpool",
                Unit::Count,
            ),
            ("annual_all", "Annual boardings, all modes", Unit::Count),
            (
                "model_boardings",
                "Model weekday boardings on GTFS agencies of the same name",
                Unit::Count,
            ),
        ],
    );
    // Model boardings by GTFS agency, and the NTD agency each matches.
    let mut by_gtfs: BTreeMap<(String, String), f64> = BTreeMap::new();
    if let Some(b) = boardings {
        for a in &b.agencies {
            *by_gtfs
                .entry((a.feed_id.clone(), a.agency_name.clone()))
                .or_default() += a.boardings;
        }
    }
    let mut on_ntd: BTreeMap<&str, f64> = BTreeMap::new();
    for ((_, name), v) in &by_gtfs {
        if let Some(id) = ntd_match(name, ntd) {
            *on_ntd.entry(id).or_default() += v;
        }
    }
    for m in &ntd.agencies {
        let a = &m.agency;
        let rows: Vec<_> = ntd
            .service
            .iter()
            .filter(|r| r.ntd_id == a.ntd_id)
            .collect();
        let has_weekday = rows.iter().any(|r| r.time_period == WEEKDAY);
        let sum = |fixed: bool| -> f64 {
            rows.iter()
                .filter(|r| r.time_period == WEEKDAY && ntd_class(&r.mode).is_some() == fixed)
                .map(|r| r.upt.unwrap_or(0) as f64)
                .sum()
        };
        let annual_all: f64 = rows
            .iter()
            .filter(|r| r.time_period == ANNUAL)
            .map(|r| r.upt.unwrap_or(0) as f64)
            .sum();
        let wk = |v: f64| {
            if has_weekday {
                Cell::Number(v)
            } else {
                Cell::Missing("no weekday figures reported".into())
            }
        };
        at.push(
            &a.ntd_id,
            &format!("{} ({})", a.name, a.ntd_id),
            vec![
                Cell::Text(m.rule.describe().into()),
                Cell::Text(format!(
                    "{}, {}",
                    a.city.clone().unwrap_or_default(),
                    a.state.clone().unwrap_or_default()
                )),
                Cell::Text(a.reporter_type.clone().unwrap_or_default()),
                Cell::Text(a.uza_name.clone().unwrap_or_else(|| "none reported".into())),
                a.service_area_population
                    .map_or(Cell::Missing("not reported".into()), Cell::Number),
                wk(sum(true)),
                wk(sum(false)),
                Cell::Number(annual_all),
                match (boardings, on_ntd.get(a.ntd_id.as_str())) {
                    (None, _) => Cell::Missing(NO_ASSIGNMENT.into()),
                    (Some(_), Some(v)) => Cell::Number(*v),
                    (Some(_), None) => Cell::Missing(
                        "[VERIFY: no GTFS agency has this name; see the GTFS agency table]".into(),
                    ),
                },
            ],
        );
    }
    c.tables.push(at);
    if boardings.is_some() {
        let mut gt = Table::new(
            "gtfs_agencies",
            "Model weekday boardings by GTFS agency",
            &[
                ("feed", "GTFS feed", Unit::Text),
                ("model_boardings", "Model boardings", Unit::Count),
                ("ntd_id", "NTD agency of the same name", Unit::Text),
            ],
        );
        for ((feed, name), v) in &by_gtfs {
            gt.push(
                &format!("{feed}:{name}"),
                name,
                vec![
                    Cell::Text(feed.clone()),
                    Cell::Number(*v),
                    match ntd_match(name, ntd) {
                        Some(id) => Cell::Text(id.to_string()),
                        None => Cell::Missing(
                            "[VERIFY: which NTD agency runs this GTFS agency's routes; no NTD agency has the same name]"
                                .into(),
                        ),
                    },
                ],
            );
        }
        c.tables.push(gt);
    }

    let n_counted = counted.len();
    let n_nearby = ntd
        .agencies
        .iter()
        .filter(|m| m.rule != NtdMatchRule::HeadquartersInRegion)
        .count();
    let trips = match boardings {
        Some(_) => format!(
            "The model has {} boardings and {} linked transit trips on its simulated weekday ({:.2} boardings per linked trip).",
            thousands(tb),
            thousands(tm),
            if tm > 0.0 { tb / tm } else { 0.0 }
        ),
        None => format!(
            "The model has {} linked transit trips on its simulated weekday.",
            thousands(tm)
        ),
    };
    if n_counted == 0 {
        c.summary.push(format!(
            "{trips} NTD lists no agency with its reporting address in the region, so there are no boardings to set \
             beside them."
        ));
    } else if !any_weekday {
        c.summary.push(format!(
            "{trips} NTD lists {} based in the region, reporting annual totals only: {} fixed-route boardings in \
             report year {}. NTD holds no weekday figure for them, so no weekday comparison is made.",
            agencies(n_counted),
            thousands(ta),
            ntd.report_year
        ));
    } else {
        c.summary.push(format!(
            "{trips} NTD lists {} based in the region; weekday figures are reported for {with_weekday} of them, \
             totaling {} fixed-route boardings on an average typical weekday in report year {}.",
            agencies(n_counted),
            thousands(tw),
            ntd.report_year
        ));
        if tw > 0.0 {
            c.summary.push(match boardings {
                Some(_) => format!(
                    "That is {:.2} model boardings per reported boarding. A transfer is a boarding on both sides; \
                     the model's transfers come from the skims' paths, and no public source here reports the \
                     region's.",
                    tb / tw
                ),
                None => format!(
                    "That is {:.2} model trips per reported boarding. Boardings exceed linked trips by the share \
                     of riders who transfer, which no public source here reports.",
                    tm / tw
                ),
            });
        }
    }
    if n_nearby > 0 {
        c.summary.push(format!(
            "Agencies based outside the region that may serve it are shown in the agency table and not counted: \
             {n_nearby}."
        ));
    }
    if !no_weekday.is_empty() {
        c.notes.push(format!(
            "These counted agencies report annual totals only, so the weekday column holds nothing for them (NTD asks \
             only full reporters for weekday figures): {}.",
            no_weekday.join("; ")
        ));
    }
    if let Some(b) = boardings {
        c.notes.push(format!(
            "Model boardings: {}. Matching a GTFS agency to an NTD agency by name is exact or not at all; the \
             GTFS agency table lists every agency with model boardings.",
            b.source
        ));
    }
    c.notes.extend([
        "The model counts linked trips: a trip with a transfer counts once. NTD counts unlinked passenger trips: \
         every boarding counts, so a trip with one transfer counts twice."
            .to_string(),
        match party {
            None if routed.is_some() => "Linked trips count people on routed paths. A joint trip counts each traveler once. Unrouted travel and trips removed for work outside the region do not enter boardings per linked trip.".to_string(),
            Some(_) => "A trip made by several people on a joint tour counts once for each person.".to_string(),
            None => "The trips table does not say how many people share a joint tour's trips, so each row counts as \
                     one person; the model total may read slightly low."
                .to_string(),
        },
        "An agency is counted when FTA's geocoded reporting address is inside the region. An agency's boardings \
         include service it runs outside the region, and riders who are visitors or live outside the region; the \
         model has residents' trips inside the region only. Compare each agency's service area population with the \
         region's population to judge how much service lies outside. An agency based outside the region can run \
         service into it; such agencies are listed, not counted."
            .to_string(),
        "NTD report years follow each agency's fiscal year. \"Average typical weekday\" leaves out atypical days such \
         as holidays."
            .to_string(),
        "NTD modes are grouped into the model's transit classes: bus, trolleybus, publico, and jitney as local bus; \
         commuter bus and bus rapid transit as express bus; light rail, streetcar, ferry, cable car, monorail, inclined \
         plane, and aerial tramway with light rail and ferry; heavy rail; commuter, hybrid, and Alaska rail as \
         commuter rail. Demand response and vanpool are not modeled."
            .to_string(),
    ]);
    c.notes
        .extend(guidelines::TRANSIT_CAUTIONS.iter().map(|s| s.to_string()));
    c.sources.push(SourceNote {
        dataset: ntd.service_dataset.clone(),
        publisher: tm_data::ntd::NTD_PUBLISHER.into(),
        vintage: ntd.report_year.to_string(),
        detail: "Unlinked passenger trips by agency, mode, type of service, and time period."
            .into(),
    });
    c.sources.push(SourceNote {
        dataset: ntd.agency_dataset.clone(),
        publisher: tm_data::ntd::NTD_PUBLISHER.into(),
        vintage: ntd.agency_list_year.to_string(),
        detail:
            "Reporter addresses (geocoded by FTA), urbanized areas, and service area populations."
                .into(),
    });
    c.guidelines = guidelines::transit();
    Ok(c)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::tests::{i, s, table};
    use tm_data::ntd::{NtdAgency, NtdAgencyMatch, NtdServiceRow};

    pub(crate) fn agency(id: &str, name: &str) -> NtdAgency {
        NtdAgency {
            ntd_id: id.into(),
            name: name.into(),
            acronym: None,
            city: Some("Burlington".into()),
            state: Some("VT".into()),
            reporter_type: Some("Full Reporter".into()),
            reporting_module: None,
            organization_type: None,
            uza_code: Some("11755".into()),
            uza_name: Some("Burlington, VT".into()),
            service_area_sq_miles: None,
            service_area_population: Some(290000.0),
            location: None,
        }
    }

    pub(crate) fn row(id: &str, mode: &str, period: &str, upt: i64) -> NtdServiceRow {
        NtdServiceRow {
            ntd_id: id.into(),
            agency: id.into(),
            report_year: 2025,
            mode: mode.into(),
            mode_name: None,
            type_of_service: "DO".into(),
            time_period: period.into(),
            upt: Some(upt),
            upt_questionable: None,
            days_operated: None,
        }
    }

    pub(crate) fn region(agencies: Vec<NtdAgencyMatch>, service: Vec<NtdServiceRow>) -> NtdRegion {
        NtdRegion {
            report_year: 2025,
            agency_list_year: 2025,
            agencies,
            service,
            unplaced: vec![],
            service_dataset: "svc".into(),
            agency_dataset: "ag".into(),
        }
    }

    fn counted(id: &str, name: &str) -> NtdAgencyMatch {
        NtdAgencyMatch {
            agency: agency(id, name),
            rule: NtdMatchRule::HeadquartersInRegion,
        }
    }

    pub(crate) fn run() -> ModelRun {
        let hh = table(
            "households",
            "household_id",
            &[1, 2],
            vec![("sample_rate", tm_core::table::Column::F64(vec![0.5, 1.0]))],
        );
        let trips = table(
            "trips",
            "trip_id",
            &[1, 2, 3, 4, 5],
            vec![
                ("household_id", i(&[1, 1, 2, 2, 2])),
                (
                    "trip_mode",
                    s(&["WALK_LOC", "DRIVE_EXP", "WALK_LOC", "WALK", "WALK_HVY"]),
                ),
            ],
        );
        ModelRun {
            households: hh,
            persons: table("persons", "person_id", &[], vec![]),
            tours: table("tours", "tour_id", &[], vec![]),
            trips,
        }
    }

    #[test]
    fn linked_trips_against_weekday_boardings() {
        let ntd = region(
            vec![
                counted("1", "City Bus"),
                counted("2", "Rural Bus"),
                NtdAgencyMatch {
                    agency: agency("3", "State DOT"),
                    rule: NtdMatchRule::SameUrbanizedAreaOutside,
                },
            ],
            vec![
                row("1", "MB", WEEKDAY, 7000),
                row("1", "CB", WEEKDAY, 300),
                row("1", "DR", WEEKDAY, 500),
                row("1", "MB", ANNUAL, 2_000_000),
                row("2", "MB", ANNUAL, 50_000),
                row("3", "MB", WEEKDAY, 999),
            ],
        );
        let c = transit_boardings(&run(), &ntd).unwrap();
        let t = c.table("by_class").unwrap();
        // Household 1 has weight 2: LOC = 2 + 1 = 3, EXP = 2, HVY = 1.
        assert_eq!(t.value("LOC", "model_trips"), Some(3.0));
        assert_eq!(t.value("EXP", "model_trips"), Some(2.0));
        assert_eq!(t.value("HVY", "model_trips"), Some(1.0));
        assert!(t.value("HVY", "ntd_weekday_boardings").is_none());
        // Only counted agencies: agency 3's 999 is left out.
        assert_eq!(t.value("LOC", "ntd_weekday_boardings"), Some(7000.0));
        assert_eq!(
            t.value("fixed_route", "ntd_weekday_boardings"),
            Some(7300.0)
        );
        assert_eq!(t.value("fixed_route", "model_trips"), Some(6.0));
        assert_eq!(t.value("not_modeled", "ntd_weekday_boardings"), Some(500.0));
        assert_eq!(t.value("LOC", "ntd_annual_boardings"), Some(2_050_000.0));
        let a = c.table("agencies").unwrap();
        assert!(a.value("2", "weekday_fixed_route").is_none());
        assert_eq!(a.value("3", "weekday_fixed_route"), Some(999.0));
        assert!(c.notes.iter().any(|n| n.contains("Rural Bus (2)")));
        assert!(
            c.summary
                .iter()
                .any(|s| s.contains("NTD lists 2 agencies based in the region; weekday figures are reported for 1 of them, totaling 7,300")),
            "{:?}",
            c.summary
        );
        assert!(c.summary.iter().any(|s| s.ends_with("not counted: 1.")));
        assert!(c.notes.iter().any(|n| n.contains("MPOs are encouraged")));
        assert_eq!(ntd_class("DR"), None);
        assert_eq!(ntd_class("SR"), Some("LRF"));
    }

    /// Finding 2 of the 2026-11-15 review: a reduced or rural reporter gives
    /// NTD annual totals only. The comparison must not say it reported zero
    /// weekday boardings.
    #[test]
    fn annual_only_reporters_show_no_weekday_figure_not_zero() {
        let mut a = agency("90000", "Rural Transit");
        a.reporter_type = Some("Reduced Reporter".into());
        let ntd = region(
            vec![NtdAgencyMatch {
                agency: a,
                rule: NtdMatchRule::HeadquartersInRegion,
            }],
            vec![
                row("90000", "MB", ANNUAL, 150_000),
                row("90000", "DR", ANNUAL, 9_000),
            ],
        );
        let c = transit_boardings(&run(), &ntd).unwrap();
        let t = c.table("by_class").unwrap();
        for (r, col) in [
            ("LOC", "ntd_weekday_boardings"),
            ("fixed_route", "ntd_weekday_boardings"),
            ("not_modeled", "ntd_weekday_boardings"),
            ("fixed_route", "ratio"),
        ] {
            assert!(
                matches!(t.cell(r, col), Some(Cell::Missing(_))),
                "{r} {col}: {:?}",
                t.cell(r, col)
            );
        }
        assert_eq!(
            t.cell("LOC", "ntd_weekday_boardings"),
            Some(&Cell::Missing(
                "the counted agencies that run this class report annual totals only".into()
            ))
        );
        assert_eq!(
            t.value("fixed_route", "ntd_annual_boardings"),
            Some(150_000.0)
        );
        let text = c.summary.join(" ");
        assert!(
            text.contains("NTD lists 1 agency based in the region, reporting annual totals only: 150,000 fixed-route boardings in report year 2025"),
            "{text}"
        );
        assert!(text.contains("no weekday comparison is made"), "{text}");
        assert!(!text.contains("report 0"), "{text}");
        assert!(!text.contains(" 0 fixed-route boardings"), "{text}");
        assert!(
            !text.contains("model trips per reported boarding"),
            "{text}"
        );
        // No agency at all.
        let c = transit_boardings(&run(), &region(vec![], vec![])).unwrap();
        assert!(
            c.summary[0].contains("NTD lists no agency with its reporting address in the region")
        );
    }

    /// With the run's transit assignment: boardings by class beside NTD's,
    /// linked trips kept, and model boardings shown on the NTD agency whose
    /// name a GTFS agency shares exactly.
    #[test]
    fn model_boardings_by_class_beside_ntd_boardings() {
        let ntd = region(
            vec![
                counted(
                    "1",
                    "Chittenden County Transportation Authority, dba: Green Mountain Transit",
                ),
                counted("2", "Rural Bus"),
            ],
            vec![row("1", "MB", WEEKDAY, 7000), row("1", "CB", WEEKDAY, 300)],
        );
        let b = ModelBoardings {
            agencies: vec![
                AgencyBoardings {
                    feed_id: "mdb-1".into(),
                    agency_name: "Green Mountain Transit".into(),
                    class: "LOC".into(),
                    boardings: 8000.0,
                },
                AgencyBoardings {
                    feed_id: "mdb-1".into(),
                    agency_name: "Green Mountain Transit".into(),
                    class: "EXP".into(),
                    boardings: 400.0,
                },
                AgencyBoardings {
                    feed_id: "mdb-2".into(),
                    agency_name: "Amtrak".into(),
                    class: "COM".into(),
                    boardings: 50.0,
                },
            ],
            linked_by_class: None,
            source: "results/transit_routes.csv".into(),
        };
        let c = transit_boardings_with(&run(), &ntd, Some(&b)).unwrap();
        let t = c.table("by_class").unwrap();
        assert_eq!(t.value("LOC", "model_boardings"), Some(8000.0));
        assert_eq!(t.value("LOC", "model_trips"), Some(3.0));
        assert_eq!(t.value("COM", "model_boardings"), Some(50.0));
        assert_eq!(t.value("fixed_route", "model_boardings"), Some(8450.0));
        let r = t.value("fixed_route", "boardings_ratio").unwrap();
        assert!((r - 8450.0 / 7300.0).abs() < 1e-12);
        let a = c.table("agencies").unwrap();
        assert_eq!(a.value("1", "model_boardings"), Some(8400.0));
        assert!(
            matches!(a.cell("2", "model_boardings"), Some(Cell::Missing(m)) if m.contains("VERIFY"))
        );
        let g = c.table("gtfs_agencies").unwrap();
        assert!(
            matches!(g.cell("mdb-2:Amtrak", "ntd_id"), Some(Cell::Missing(m)) if m.contains("VERIFY"))
        );
        assert!(
            c.summary[0].contains("8,450 boardings and 6 linked transit trips"),
            "{:?}",
            c.summary
        );
        // Only trips actually routed enter the denominator when available.
        let mut routed = b.clone();
        routed.linked_by_class = Some(BTreeMap::from([("LOC".into(), 2.5)]));
        let c = transit_boardings_with(&run(), &ntd, Some(&routed)).unwrap();
        let t = c.table("by_class").unwrap();
        assert_eq!(t.value("LOC", "model_trips"), Some(2.5));
        assert_eq!(t.value("fixed_route", "model_trips"), Some(2.5));
        assert!(
            c.summary[0].contains("3380.00 boardings per linked trip"),
            "{:?}",
            c.summary
        );
        // Without the assignment the boardings columns say why they are empty.
        let c = transit_boardings(&run(), &ntd).unwrap();
        let t = c.table("by_class").unwrap();
        assert!(t.value("LOC", "model_boardings").is_none());
        assert!(c.table("gtfs_agencies").is_none());
    }

    /// A joint tour's trips are one row for the whole party.
    #[test]
    fn joint_tour_trips_count_each_person() {
        let mut r = run();
        r.trips.set("tour_id", i(&[10, 10, 20, 20, 20])).unwrap();
        r.tours = table(
            "tours",
            "tour_id",
            &[10, 20],
            vec![("number_of_participants", i(&[1, 3]))],
        );
        let c = transit_boardings(&r, &region(vec![], vec![])).unwrap();
        let t = c.table("by_class").unwrap();
        // Tour 20 has three people: trip 3 (WALK_LOC) counts 3, trip 5 (WALK_HVY) counts 3.
        assert_eq!(t.value("LOC", "model_trips"), Some(2.0 + 3.0));
        assert_eq!(t.value("HVY", "model_trips"), Some(3.0));
        assert!(
            c.notes
                .iter()
                .any(|n| n.contains("counts once for each person"))
        );
        // A trip whose tour is missing is an error, not a silent 1.
        r.trips.set("tour_id", i(&[10, 10, 20, 20, 99])).unwrap();
        assert!(transit_boardings(&r, &region(vec![], vec![])).is_err());
        // So is a trip whose household is missing.
        let mut r2 = run();
        r2.trips.set("household_id", i(&[1, 1, 2, 2, 7])).unwrap();
        let e = transit_boardings(&r2, &region(vec![], vec![])).unwrap_err();
        assert!(e.to_string().contains("household 7"), "{e}");
    }
}
