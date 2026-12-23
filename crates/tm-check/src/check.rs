//! One call that runs the whole reality check: [`reality_check`].
//!
//! The run crate fills [`RealityCheckInputs`] at the end of a run and gets a
//! [`RealityCheck`] back: every comparison that could be made, a plain
//! reason for each one that could not, and the list of what no public source
//! observes. The result serializes to JSON for the app's results screen
//! ([`RealityCheck::to_json`]). There is no pass or fail field anywhere in
//! it.
//!
//! # What the caller supplies
//!
//! From the run (all required):
//!
//! | Input | Type | From a finished run folder |
//! |---|---|---|
//! | Final tables | [`ModelRun`] | `results/households.csv`, `persons.csv`, `tours.csv`, `trips.csv` |
//! | Zone to block group | [`ZoneCrosswalk`] | `inputs/zone_crosswalk.csv`, columns `zone_id`, `geoid` |
//! | The region | `tm_data::region::Region` | `run.json`, `counties` |
//!
//! The columns read from the final tables are listed in [`crate::model`]. In
//! short: households `household_id`, `home_zone_id`, `auto_ownership`, and,
//! where present, `HHT` (0 marks a person in group quarters), `gqtype`, and
//! `sample_rate`; persons `person_id`, `household_id`, `home_zone_id`,
//! `workplace_zone_id`; tours `tour_id`, `person_id`, `household_id`,
//! `primary_purpose`, `tour_mode`, `origin`, `destination`, and, where
//! present, `tour_category`, `tour_type_num`, `number_of_participants`;
//! trips `trip_id`, `household_id`, `trip_mode`, and, where present,
//! `tour_id`.
//!
//! Optional, each switching on the comparisons that need it:
//!
//! | Input | Type | Comparisons | Where it comes from |
//! |---|---|---|---|
//! | ACS B25044 | [`AcsInputs::b25044`] | Vehicles available | `DataSession::acs_tract_tables` (county and tract rows) |
//! | ACS B08301 | [`AcsInputs::b08301`] | Commute mode | the same call |
//! | ACS B08303 and B08013 | [`AcsInputs`] | Commute travel time | the same call |
//! | Zone-to-zone drive time and distance | [`ZoneMatrix`] | Commute travel time (required), commute distance (optional) | the run's final congested AM drive-alone time and its distance skim; say which in the label |
//! | LODES | [`LodesInputs::lodes`] | Home-to-work flows, commute distance | `DataSession::lodes` |
//! | Other states' LODES | [`LodesInputs::outbound`] | Residents who work in other states | `DataSession::lodes_outbound` |
//! | One point for each block group | [`PointInputs`] | Commute distance | `inputs/zone_crosswalk.csv`, `geoid`, `centroid_lon`, `centroid_lat` |
//! | Model links with daily vehicles | [`TrafficInputs::links`] | Traffic volumes | `results/link_volumes.csv` and `.geojson`, or [`crate::traffic::links_from_roadnet`] |
//! | What the volumes stand for | [`VolumeBasis`] | Traffic volumes | the run's period definitions and sampling |
//! | HPMS sections | [`TrafficInputs::hpms`] | Traffic volumes | `DataSession::hpms` |
//! | NTD | [`RealityCheckInputs::ntd`] | Transit | `DataSession::ntd` |
//! | Model boardings by agency and class | [`RealityCheckInputs::transit_boardings`] | Transit | `results/transit_routes.csv`, rows for the period `DAY` |
//!
//! A [`crate::traffic::ModelLink`] needs two things a results table may not
//! carry: `link_road` (the OpenStreetMap `highway` value ends in `_link`)
//! and `assignable` (the link is in the connected network; `core` in
//! `tm-roadnet`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_data::acs::AcsTable;
use tm_data::hpms::HpmsRegion;
use tm_data::lodes::LodesRegion;
use tm_data::lodes_external::LodesOutbound;
use tm_data::ntd::NtdRegion;
use tm_data::region::{LonLat, Region};

use crate::flows::{Districts, commute_distance, external_flows, home_to_work_flows};
use crate::model::{ModelRun, Result, ZoneCrosswalk, ZoneMatrix};
use crate::report::{Comparison, SourceNote, UNCALIBRATED_LABEL, pct};
use crate::traffic::{
    CountSection, MatchOptions, ModelLink, SectionMatch, VolumeBasis, traffic_volumes_checked,
};
use crate::unobserved::{UnobservedItem, unobserved};
use crate::{commute, transit, vehicles};

/// The comparisons, in the order the app shows them: key and title.
pub const COMPARISONS: [(&str, &str); 7] = [
    ("vehicles_available", "Vehicles available per household"),
    ("commute_mode", "Commute mode"),
    ("commute_time", "Commute travel time"),
    ("home_to_work_flows", "Home-to-work flows"),
    ("commute_distance", "Commute distance"),
    (
        "traffic_volumes",
        "Daily traffic volumes against HPMS counts",
    ),
    ("transit", "Transit trips against NTD boardings"),
];

/// ACS tables with county and tract rows for the region. Any may be absent.
#[derive(Clone, Copy, Debug, Default)]
pub struct AcsInputs<'a> {
    /// B25044, Tenure by Vehicles Available.
    pub b25044: Option<&'a AcsTable>,
    /// B08301, Means of Transportation to Work.
    pub b08301: Option<&'a AcsTable>,
    /// B08303, Travel Time to Work.
    pub b08303: Option<&'a AcsTable>,
    /// B08013, Aggregate Travel Time to Work.
    pub b08013: Option<&'a AcsTable>,
}

/// One point for each block group, for straight-line commute distance.
#[derive(Clone, Debug)]
pub struct PointInputs<'a> {
    /// Block group GEOID (12 digits) to a point.
    pub block_groups: &'a BTreeMap<String, LonLat>,
    /// What the points are and their year, shown in the sources.
    pub source: SourceNote,
}

/// LODES for the region.
#[derive(Clone, Debug)]
pub struct LodesInputs<'a> {
    pub lodes: &'a LodesRegion,
    /// Other states' files; without them, residents who work in other
    /// states are not counted, and the comparison says so.
    pub outbound: Option<&'a LodesOutbound>,
    /// How block groups are grouped for the flow table.
    pub districts: Districts,
    /// Needed for the commute distance comparison only.
    pub points: Option<PointInputs<'a>>,
}

/// Model link volumes and the counts to set beside them.
#[derive(Clone, Debug)]
pub struct TrafficInputs<'a> {
    pub links: &'a [ModelLink],
    pub basis: VolumeBasis,
    pub hpms: &'a HpmsRegion,
    pub options: MatchOptions,
}

/// Everything [`reality_check`] reads.
#[derive(Clone, Debug)]
pub struct RealityCheckInputs<'a> {
    pub run: &'a ModelRun,
    pub crosswalk: &'a ZoneCrosswalk,
    pub region: &'a Region,
    pub acs: AcsInputs<'a>,
    pub matrix: Option<&'a ZoneMatrix>,
    pub lodes: Option<LodesInputs<'a>>,
    pub traffic: Option<TrafficInputs<'a>>,
    pub ntd: Option<&'a NtdRegion>,
    /// The run's transit boardings by agency and class, from its transit
    /// assignment (`results/transit_routes.csv`). With them, the transit
    /// comparison sets model boardings beside NTD's, and the list of what
    /// no source observes drops boardings by route, which the run reports.
    pub transit_boardings: Option<&'a transit::ModelBoardings>,
}

/// A comparison that was not made, with the reason in plain words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotRun {
    pub key: String,
    pub title: String,
    pub reason: String,
}

/// The HPMS section matches behind the traffic comparison, for a map.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrafficDetail {
    pub matches: Vec<SectionMatch>,
    pub count_sections: Vec<CountSection>,
}

/// The whole reality check.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RealityCheck {
    /// The label every view of these results carries.
    pub model_label: String,
    /// The comparisons that were made, in the order of [`COMPARISONS`].
    pub comparisons: Vec<Comparison>,
    /// The comparisons that were not made, each with its reason.
    pub not_run: Vec<NotRun>,
    /// What no public source this app reads observes.
    pub unobserved: Vec<UnobservedItem>,
    /// Present when the traffic comparison was made.
    pub traffic_detail: Option<TrafficDetail>,
    /// Present when the run adjusted the model's constants to local data:
    /// what was adjusted and which comparisons served as targets
    /// ([`mark_targets`]). Absent in a run with borrowed coefficients alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjustment: Option<AdjustmentNote>,
}

/// What a run's constant adjustment did, as the reality check reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AdjustmentNote {
    /// Plain sentences: what moved, what did not, and why a target says
    /// nothing about the model.
    pub summary: Vec<String>,
    /// Keys of the comparisons used as targets, in [`COMPARISONS`] order.
    pub targets: Vec<String>,
    /// Comparisons outside the adjustment. Their inputs can still overlap.
    pub checks: Vec<String>,
    /// A historical target whose source, year or observed values are
    /// different or cannot be confirmed in this comparison.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unconfirmed_targets: Vec<String>,
}

/// Said beside every comparison used as a target.
pub const TARGET_CAVEAT: &str = "The run adjusted the model's constants toward this comparison's observed values, so a \
     close match is expected and is not evidence that the model is right. Read the comparisons that were not \
     targets for that.";

pub const UNCONFIRMED_CAVEAT: &str = "The source, year or observed values differ from the original adjustment target or could not be confirmed. The observations may overlap. Do not treat this as independent validation.";

/// Relabels a check for a run whose constants were adjusted to local data:
/// every label becomes `label`, each comparison named in `targets` (key and
/// what was matched) carries that sentence as its [`Comparison::target`]
/// with [`TARGET_CAVEAT`] first in its notes, and the check records the
/// targets and the comparisons left as checks in [`RealityCheck::adjustment`].
pub fn mark_targets(
    rc: &mut RealityCheck,
    label: &str,
    targets: &[(String, String)],
    summary: Vec<String>,
) {
    mark_reviewed_targets(rc, label, targets, &[], summary);
}

/// Label original targets separately from later observations of the same
/// measure. A missing comparison cannot confirm the original target either.
pub fn mark_reviewed_targets(
    rc: &mut RealityCheck,
    label: &str,
    targets: &[(String, String)],
    unconfirmed: &[String],
    mut summary: Vec<String>,
) {
    rc.model_label = label.to_string();
    let uncertain = |k: &str| unconfirmed.iter().any(|t| t == k);
    for c in &mut rc.comparisons {
        c.model_label = label.to_string();
        c.target = None;
        c.notes
            .retain(|n| n != TARGET_CAVEAT && n != UNCONFIRMED_CAVEAT);
        if uncertain(&c.key) {
            c.notes.insert(0, UNCONFIRMED_CAVEAT.into());
        } else if let Some((_, what)) = targets.iter().find(|(k, _)| *k == c.key) {
            c.target = Some(what.clone());
            c.notes.insert(0, TARGET_CAVEAT.to_string());
        }
    }
    if !unconfirmed.is_empty() {
        let names = unconfirmed.join(", ").replace('_', " ");
        summary.push(format!("Review {names}. {UNCONFIRMED_CAVEAT}"));
    }
    let is_target = |k: &str| targets.iter().any(|(t, _)| t == k);
    rc.adjustment = Some(AdjustmentNote {
        summary,
        targets: COMPARISONS
            .iter()
            .filter(|(k, _)| is_target(k) && !uncertain(k))
            .map(|(k, _)| (*k).to_string())
            .collect(),
        checks: COMPARISONS
            .iter()
            .filter(|(k, _)| !is_target(k) && !uncertain(k))
            .map(|(k, _)| (*k).to_string())
            .collect(),
        unconfirmed_targets: unconfirmed.to_vec(),
    });
}

impl RealityCheck {
    pub fn comparison(&self, key: &str) -> Option<&Comparison> {
        self.comparisons.iter().find(|c| c.key == key)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a reality check serializes")
    }
}

fn title_of(key: &str) -> &'static str {
    COMPARISONS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, t)| *t)
        .expect("a known comparison key")
}

/// Runs every comparison the inputs allow. A comparison whose observed data
/// is absent, or whose inputs are not usable, is listed in
/// [`RealityCheck::not_run`] with the reason; the others still run.
pub fn reality_check(inputs: &RealityCheckInputs<'_>) -> RealityCheck {
    let mut out = RealityCheck {
        model_label: UNCALIBRATED_LABEL.to_string(),
        comparisons: Vec::new(),
        not_run: Vec::new(),
        unobserved: unobserved(),
        traffic_detail: None,
        adjustment: None,
    };
    if inputs.transit_boardings.is_some() {
        // The run reports boardings by route and stop
        // (results/transit_routes.csv and transit_stops.csv).
        out.unobserved.retain(|u| u.key != "transit_routes");
    }
    let (run, xw, region) = (inputs.run, inputs.crosswalk, inputs.region);
    let missing = |what: &str| -> Result<Comparison> {
        Err(crate::model::CheckError::Invalid(format!(
            "{what} was not supplied"
        )))
    };
    // What LODES says about work outside the region, stated beside the two
    // ACS commute comparisons, which include those workers.
    let outside_note = inputs.lodes.as_ref().and_then(|l| {
        let e = external_flows(region, l.lodes, l.outbound).ok()?;
        let rac = e.resident_jobs_rac as f64;
        let outside = e.home_in_work_out_same_states + e.home_in_work_other_states.unwrap_or_default();
        let qualifier = if e.home_in_work_other_states.is_none() { "at least " } else { "" };
        (rac > 0.0).then(|| {
            format!(
                "LODES ({}) records {qualifier}{} of residents' jobs outside the region in same-year flows.",
                e.year,
                pct(100.0 * outside as f64 / rac)
            )
        })
    });

    for (key, _) in COMPARISONS {
        let result: Result<Comparison> = match key {
            "vehicles_available" => match inputs.acs.b25044 {
                Some(t) => vehicles::vehicles_available(run, xw, t),
                None => missing("ACS table B25044 (vehicles available)"),
            },
            "commute_mode" => match inputs.acs.b08301 {
                Some(t) => commute::commute_mode(run, t),
                None => missing("ACS table B08301 (means of transportation to work)"),
            },
            "commute_time" => match (inputs.matrix, inputs.acs.b08303, inputs.acs.b08013) {
                (Some(m), Some(a), Some(b)) => commute::commute_time(run, m, a, b),
                (None, _, _) => missing("A zone-to-zone drive time matrix"),
                _ => missing("ACS table B08303 or B08013 (travel time to work)"),
            },
            "home_to_work_flows" => match &inputs.lodes {
                Some(l) => home_to_work_flows(run, xw, region, l.lodes, l.outbound, &l.districts),
                None => missing("LODES home-to-work data"),
            },
            "commute_distance" => match &inputs.lodes {
                Some(l) => match &l.points {
                    Some(p) => commute_distance(
                        run,
                        xw,
                        p.block_groups,
                        &p.source,
                        region,
                        l.lodes,
                        inputs.matrix,
                    ),
                    None => missing("A point for each block group"),
                },
                None => missing("LODES home-to-work data"),
            },
            "traffic_volumes" => match &inputs.traffic {
                Some(t) => {
                    traffic_volumes_checked(t.links, &t.basis, t.hpms, &t.options).map(|tc| {
                        out.traffic_detail = Some(TrafficDetail {
                            matches: tc.matches,
                            count_sections: tc.count_sections,
                        });
                        tc.comparison
                    })
                }
                None => missing("Model link volumes with HPMS sections"),
            },
            "transit" => match inputs.ntd {
                Some(n) => transit::transit_boardings_with(run, n, inputs.transit_boardings),
                None => missing("National Transit Database data"),
            },
            _ => unreachable!("COMPARISONS lists only known keys"),
        };
        match result {
            Ok(mut c) => {
                debug_assert_eq!(c.key, key);
                if matches!(key, "commute_mode" | "commute_time")
                    && let Some(n) = &outside_note
                {
                    c.notes.push(n.clone());
                }
                out.comparisons.push(c);
            }
            Err(e) => out.not_run.push(NotRun {
                key: key.to_string(),
                title: title_of(key).to_string(),
                reason: e.to_string(),
            }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acs::tests::acs;
    use crate::guidelines::CALIBRATED_CAUTION;
    use crate::model::tests::{i, s, table};
    use crate::traffic::LinkClass;
    use tm_data::ntd::{NtdAgencyMatch, NtdMatchRule};

    fn run() -> ModelRun {
        // Five households; household 5 is a person in group quarters.
        let hh = table(
            "households",
            "household_id",
            &[1, 2, 3, 4, 5],
            vec![
                ("home_zone_id", i(&[1, 2, 1, 3, 3])),
                ("auto_ownership", i(&[0, 1, 2, 2, 0])),
                ("HHT", i(&[1, 1, 4, 6, 0])),
            ],
        );
        let persons = table(
            "persons",
            "person_id",
            &[1, 2, 3, 4, 5],
            vec![
                ("household_id", i(&[1, 2, 3, 4, 5])),
                ("home_zone_id", i(&[1, 2, 1, 3, 3])),
                ("workplace_zone_id", i(&[1, 1, 3, 3, -1])),
            ],
        );
        let tours = table(
            "tours",
            "tour_id",
            &[10, 20, 30, 40],
            vec![
                ("person_id", i(&[1, 2, 3, 4])),
                ("household_id", i(&[1, 2, 3, 4])),
                ("primary_purpose", s(&["work", "work", "work", "work"])),
                (
                    "tour_category",
                    s(&["mandatory", "mandatory", "mandatory", "mandatory"]),
                ),
                (
                    "tour_mode",
                    s(&["WALK", "DRIVEALONEFREE", "WALK_LOC", "SHARED2FREE"]),
                ),
                ("origin", i(&[1, 2, 1, 3])),
                ("destination", i(&[1, 1, 3, 3])),
                ("number_of_participants", i(&[1, 1, 1, 1])),
            ],
        );
        let trips = table(
            "trips",
            "trip_id",
            &[1, 2, 3, 4],
            vec![
                ("household_id", i(&[3, 3, 2, 2])),
                ("tour_id", i(&[30, 30, 20, 20])),
                (
                    "trip_mode",
                    s(&["WALK_LOC", "WALK_LOC", "DRIVEALONEFREE", "DRIVEALONEFREE"]),
                ),
            ],
        );
        ModelRun {
            households: hh,
            persons,
            tours,
            trips,
        }
    }

    fn uniform(labels: &[&str], n: i64) -> Vec<(i64, i64)> {
        // "Total:" first, then every other cell n, with the total their sum
        // over the leaf cells (labels that do not end in a colon).
        let leaves = labels[1..].iter().filter(|l| !l.ends_with(':')).count() as i64;
        let mut v = vec![(leaves * n, 9)];
        for l in &labels[1..] {
            if l.ends_with(':') {
                v.push((0, 9));
            } else {
                v.push((n, 4));
            }
        }
        v
    }

    fn tables() -> [AcsTable; 4] {
        let veh = [
            "Total:",
            "Owner occupied:",
            "No vehicle available",
            "1 vehicle available",
            "2 vehicles available",
            "3 vehicles available",
            "4 vehicles available",
            "5 or more vehicles available",
        ];
        let mode = [
            "Total:",
            "Car, truck, or van:",
            "Drove alone",
            "Carpooled:",
            "Public transportation:",
            "Taxi or ride-hailing services",
            "Motorcycle",
            "Bicycle",
            "Walked",
            "Other means",
            "Worked from home",
        ];
        let time = [
            "Total:",
            "Less than 5 minutes",
            "5 to 9 minutes",
            "10 to 14 minutes",
            "15 to 19 minutes",
        ];
        let geos = [
            "0500000US50007",
            "1400000US50007000100",
            "1400000US50007000200",
        ];
        let rows = |labels: &[&str]| -> Vec<(&str, Vec<(i64, i64)>)> {
            geos.iter().map(|g| (*g, uniform(labels, 10))).collect()
        };
        // In B08301 the two subtotal cells that are categories carry values.
        let mut mode_rows = rows(&mode);
        for r in &mut mode_rows {
            r.1[3] = (10, 4);
            r.1[4] = (10, 4);
            r.1[0] = (90, 9);
        }
        [
            acs("B25044", &veh, &rows(&veh)),
            acs("B08301", &mode, &mode_rows),
            acs("B08303", &time, &rows(&time)),
            acs(
                "B08013",
                &["Aggregate travel time to work (in minutes):"],
                &[("0500000US50007", vec![(400, 50)])],
            ),
        ]
    }

    fn points() -> BTreeMap<String, LonLat> {
        [
            ("500070001001", 44.40),
            ("500070001002", 44.43),
            ("500070002001", 44.50),
        ]
        .into_iter()
        .map(|(g, lat)| (g.to_string(), LonLat { lon: -73.2, lat }))
        .collect()
    }

    /// Every comparison runs through the one entry point, and the result
    /// keeps the honesty rules: the label, no pass or fail, cautions beside
    /// every guideline value, no "NaN" and no em dash in planner text.
    #[test]
    fn every_comparison_runs_and_keeps_the_honesty_rules() {
        let run = run();
        let xw = crate::flows::tests::xwalk();
        let region = crate::flows::tests::region();
        let lodes = crate::flows::tests::lodes();
        let [b25044, b08301, b08303, b08013] = tables();
        let matrix = ZoneMatrix::new(
            vec![1, 2, 3],
            vec![2.0, 7.0, 12.0, 7.0, 2.0, 16.0, 12.0, 16.0, 2.0],
            vec![0.5, 3.0, 9.0, 3.0, 0.5, 8.0, 9.0, 8.0, 0.5],
            "test drive time",
        )
        .unwrap();
        let pts = points();
        let links = vec![crate::traffic::tests::link(
            1,
            LinkClass::Arterial,
            false,
            &[(0.0, 5.0), (400.0, 5.0)],
            4000.0,
            3000.0,
        )];
        let hpms = crate::traffic::tests::region(vec![crate::traffic::tests::sec(
            1,
            "A",
            3,
            2,
            8000,
            0.0,
            0.25,
            &[(0.0, 0.0), (400.0, 0.0)],
        )]);
        let ntd = transit::tests::region(
            vec![NtdAgencyMatch {
                agency: transit::tests::agency("1", "City Bus"),
                rule: NtdMatchRule::HeadquartersInRegion,
            }],
            vec![transit::tests::row(
                "1",
                "MB",
                "Average Typical Weekday",
                50,
            )],
        );
        let inputs = RealityCheckInputs {
            run: &run,
            crosswalk: &xw,
            region: &region,
            acs: AcsInputs {
                b25044: Some(&b25044),
                b08301: Some(&b08301),
                b08303: Some(&b08303),
                b08013: Some(&b08013),
            },
            matrix: Some(&matrix),
            lodes: Some(LodesInputs {
                lodes: &lodes,
                outbound: None,
                districts: Districts::Tract,
                points: Some(PointInputs {
                    block_groups: &pts,
                    source: SourceNote {
                        dataset: "Test points".into(),
                        publisher: "test".into(),
                        vintage: "2026".into(),
                        detail: "d".into(),
                    },
                }),
            }),
            traffic: Some(TrafficInputs {
                links: &links,
                basis: VolumeBasis {
                    periods: ["EA", "AM", "MD", "PM", "EV"].map(String::from).to_vec(),
                    hours: 24.0,
                    all_households: true,
                },
                hpms: &hpms,
                options: MatchOptions::default(),
            }),
            ntd: Some(&ntd),
            transit_boardings: None,
        };
        let rc = reality_check(&inputs);
        assert_eq!(rc.not_run, vec![], "{:?}", rc.not_run);
        let keys: Vec<&str> = rc.comparisons.iter().map(|c| c.key.as_str()).collect();
        let want: Vec<&str> = COMPARISONS.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, want);
        for (c, (_, title)) in rc.comparisons.iter().zip(COMPARISONS) {
            assert_eq!(c.title, title);
            assert_eq!(c.model_label, UNCALIBRATED_LABEL);
            assert!(!c.sources.is_empty(), "{}: no source", c.key);
            for s in &c.sources {
                assert!(
                    !s.vintage.trim().is_empty(),
                    "{}: a source with no year",
                    c.key
                );
            }
            // Finding 7: a guideline value never appears without the cautions.
            if c.guidelines
                .iter()
                .any(|g| g.upper.is_some() || g.lower.is_some())
            {
                assert!(
                    c.notes.iter().any(|n| n == CALIBRATED_CAUTION),
                    "{} shows a guideline value with no caution",
                    c.key
                );
            }
        }
        let json = rc.to_json();
        assert!(!json.contains("NaN"), "NaN in the result");
        assert!(!json.contains('\u{2014}'), "an em dash in the result");
        for word in ["\"pass\"", "\"fail\"", "passed", "failed"] {
            assert!(!json.contains(word), "{word} in the result");
        }
        // The group quarters row is left out of the households comparison.
        let v = rc.comparison("vehicles_available").unwrap();
        assert_eq!(
            v.table("region").unwrap().value("mean", "model_households"),
            Some(4.0)
        );
        // LODES's share of residents' jobs outside the region sits beside
        // both ACS comparisons. Of 103 jobs, 18 are known to be outside.
        // This test supplies no outbound files. Do not infer 103 - 70.
        for key in ["commute_mode", "commute_time"] {
            let c = rc.comparison(key).unwrap();
            assert!(
                c.notes.iter().any(|n| n
                    == "LODES (2024) records at least 17.5 percent of residents' jobs outside the region in same-year flows."),
                "{key}: {:?}",
                c.notes
            );
        }
        assert_eq!(rc.traffic_detail.as_ref().unwrap().matches.len(), 1);
        assert!(
            rc.unobserved
                .iter()
                .any(|u| u.key == "nonwork_destinations")
        );
        // The JSON is the whole result and reads back equal.
        let back: RealityCheck = serde_json::from_str(&json).unwrap();
        assert_eq!(back, rc);
        // Same inputs, same JSON.
        assert_eq!(reality_check(&inputs).to_json(), json);
    }

    /// With no observed data nothing is compared, and each comparison says
    /// what it lacked. Bad inputs to one comparison do not stop the others.
    #[test]
    fn missing_inputs_are_reported_not_hidden() {
        let run = run();
        let xw = crate::flows::tests::xwalk();
        let region = crate::flows::tests::region();
        let mut inputs = RealityCheckInputs {
            run: &run,
            crosswalk: &xw,
            region: &region,
            acs: AcsInputs::default(),
            matrix: None,
            lodes: None,
            traffic: None,
            ntd: None,
            transit_boardings: None,
        };
        let rc = reality_check(&inputs);
        assert!(rc.comparisons.is_empty());
        assert_eq!(rc.not_run.len(), 7);
        assert_eq!(rc.not_run[0].key, "vehicles_available");
        assert_eq!(
            rc.not_run[0].reason,
            "ACS table B25044 (vehicles available) was not supplied"
        );
        assert_eq!(
            rc.not_run[2].reason,
            "A zone-to-zone drive time matrix was not supplied"
        );
        assert!(rc.traffic_detail.is_none());
        assert_eq!(rc.unobserved.len(), unobserved().len());
        assert!(rc.unobserved.iter().any(|u| u.key == "transit_routes"));
        // A run that loaded its transit trips reports boardings by route, so
        // that item is retired.
        let boardings = crate::transit::ModelBoardings::default();
        inputs.transit_boardings = Some(&boardings);
        let rc = reality_check(&inputs);
        assert_eq!(rc.unobserved.len(), unobserved().len() - 1);
        assert!(!rc.unobserved.iter().any(|u| u.key == "transit_routes"));
        inputs.transit_boardings = None;
        // Partial-day volumes: the traffic comparison is refused with the
        // reason, and the LODES comparison beside it still runs.
        let lodes = crate::flows::tests::lodes();
        let hpms = crate::traffic::tests::region(vec![]);
        inputs.lodes = Some(LodesInputs {
            lodes: &lodes,
            outbound: None,
            districts: Districts::Tract,
            points: None,
        });
        inputs.traffic = Some(TrafficInputs {
            links: &[],
            basis: VolumeBasis {
                periods: vec!["AM".into()],
                hours: 4.0,
                all_households: true,
            },
            hpms: &hpms,
            options: MatchOptions::default(),
        });
        let rc = reality_check(&inputs);
        let keys: Vec<&str> = rc.comparisons.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, vec!["home_to_work_flows"]);
        let t = rc
            .not_run
            .iter()
            .find(|n| n.key == "traffic_volumes")
            .unwrap();
        assert!(t.reason.contains("not a whole day"), "{}", t.reason);
        let d = rc
            .not_run
            .iter()
            .find(|n| n.key == "commute_distance")
            .unwrap();
        assert_eq!(d.reason, "A point for each block group was not supplied");
    }
}

/// What the model's traffic includes beyond residents' travel, for a run
/// that models external and truck travel. [`apply_coverage`] puts it in the
/// traffic comparison and the list of what no source observes, in place of
/// the sentences that say the model has residents' travel only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrafficCoverage {
    /// Direct HPMS inputs used to construct boundary traffic.
    #[serde(default)]
    pub input_counts: Vec<crate::traffic::InputCount>,
    /// One sentence, beginning "Model volumes include", that names what the
    /// volumes hold and what they still leave out.
    pub includes: String,
}

/// Opening words of the sentence in the traffic comparison's summary that
/// says what the model's volumes hold.
pub const COVERAGE_PREFIXES: [&str; 2] = ["Model volumes will run low", "Model volumes include"];

/// Replaces the residents-only statements of a reality check with
/// `coverage`: the traffic comparison's sentence on what volumes hold, its
/// truck sentence (the model now has trucks), and the unobserved item on
/// trucks, visitors, and through traffic.
pub fn apply_coverage(rc: &mut RealityCheck, coverage: &TrafficCoverage) {
    for c in rc
        .comparisons
        .iter_mut()
        .filter(|c| c.key == "traffic_volumes")
    {
        if let Some(detail) = &mut rc.traffic_detail {
            crate::traffic::separate_input_counts(
                c,
                &mut detail.count_sections,
                &coverage.input_counts,
                &detail.matches,
            );
        }
        for s in c.summary.iter_mut() {
            if COVERAGE_PREFIXES.iter().any(|p| s.starts_with(p)) {
                *s = coverage.includes.clone();
            } else if let Some(head) = s.strip_suffix("; the model has no trucks.") {
                *s = format!(
                    "{head}; the model's trucks are its single-unit and combination truck classes (results/link_volumes.csv)."
                );
            }
        }
    }
    for u in rc
        .unobserved
        .iter_mut()
        .filter(|u| u.key == "external_trucks_visitors")
    {
        u.model_does = "Through and boundary-crossing traffic is sized from HPMS counts at the external \
             stations, commuting across the edge from LODES, and trucks from national rates; none of it is \
             calibrated to local origin-destination data."
            .into();
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    #[test]
    fn coverage_replaces_the_residents_only_sentences() {
        let mut c = Comparison::new(
            "traffic_volumes",
            "Daily traffic volumes against HPMS counts",
        );
        c.summary = vec![
            "4 of 5 sections matched.".into(),
            "Model volumes will run low until trucks, visitors, and through trips are modeled: x.".into(),
            "Trucks are 6.2 percent of the count on sections that report truck volumes; the model has no trucks."
                .into(),
        ];
        let mut rc = RealityCheck {
            model_label: String::new(),
            comparisons: vec![c],
            not_run: Vec::new(),
            unobserved: crate::unobserved::unobserved(),
            traffic_detail: None,
            adjustment: None,
        };
        let cov = TrafficCoverage {
            input_counts: Vec::new(),
            includes: "Model volumes include residents, commuters, and trucks.".into(),
        };
        apply_coverage(&mut rc, &cov);
        let s = &rc.comparisons[0].summary;
        assert_eq!(s[0], "4 of 5 sections matched.");
        assert_eq!(s[1], cov.includes);
        assert!(
            s[2].ends_with("truck classes (results/link_volumes.csv)."),
            "{}",
            s[2]
        );
        let u = rc
            .unobserved
            .iter()
            .find(|u| u.key == "external_trucks_visitors")
            .unwrap();
        assert!(!u.model_does.contains("residents' travel only"));
    }

    #[test]
    fn targets_are_marked_and_every_label_follows_the_run() {
        let mut rc = RealityCheck {
            model_label: UNCALIBRATED_LABEL.into(),
            comparisons: vec![
                Comparison::new("commute_mode", "Commute mode"),
                Comparison::new("commute_time", "Commute travel time"),
            ],
            not_run: Vec::new(),
            unobserved: crate::unobserved::unobserved(),
            traffic_detail: None,
            adjustment: None,
        };
        // A run with borrowed coefficients alone says nothing of targets.
        let plain = rc.to_json();
        assert!(!plain.contains("\"target\"") && !plain.contains("\"adjustment\""));
        let targets = vec![("commute_mode".to_string(), "Matched to ACS.".to_string())];
        mark_targets(
            &mut rc,
            "Adjusted label.",
            &targets,
            vec!["Summary.".into()],
        );
        mark_targets(
            &mut rc,
            "Adjusted label.",
            &targets,
            vec!["Summary.".into()],
        );
        assert_eq!(rc.model_label, "Adjusted label.");
        assert!(
            rc.comparisons
                .iter()
                .all(|c| c.model_label == "Adjusted label.")
        );
        let mode = rc.comparison("commute_mode").unwrap();
        assert_eq!(mode.target.as_deref(), Some("Matched to ACS."));
        // The caveat is first in the notes, once however often it is marked.
        assert_eq!(mode.notes, vec![TARGET_CAVEAT.to_string()]);
        let time = rc.comparison("commute_time").unwrap();
        assert!(time.target.is_none() && time.notes.is_empty());
        let a = rc.adjustment.as_ref().unwrap();
        assert_eq!(a.targets, ["commute_mode"]);
        assert_eq!(a.checks.len(), COMPARISONS.len() - 1);
        assert!(!TARGET_CAVEAT.contains('\u{2014}'));
    }
}
