//! Run options that change the model's behavior, each off by default:
//!
//! - **Telecommute frequency** ([`crate::RunOptions::telecommute`],
//!   `travel-model run --telecommute`, decision 135): the pack's
//!   `options/telecommute_frequency`, searched with the work-from-home
//!   option that every run uses (`tm_abm::pack::Pack::option_dirs` puts the
//!   combined folder first). MWCOG's coefficients, uncalibrated.
//! - **MTC's volume-delay curves** ([`crate::RunOptions::mtc_volume_delay`],
//!   `travel-model run --mtc-volume-delay`, decision 138): Travel Model
//!   One's freeway and Akcelik curves by facility type
//!   (`tm_roadnet::VolumeDelayCurves::Mtc`) instead of the BPR curves of
//!   decision 102.
//! - **Explicit error terms** ([`crate::RunOptions::explicit_error_terms`],
//!   `travel-model run --explicit-error-terms`, decision 144): ActivitySim's
//!   `use_explicit_error_terms` in every choice step, with location
//!   sampling by ActivitySim's Poisson method (`sample_method` left unset,
//!   `core/interaction_sample.py:57-92`). The settings override says so
//!   ([`crate::demand::write_overrides`]).
//! - **Household vehicles** ([`crate::RunOptions::vehicles`],
//!   `travel-model run --vehicles`, decision 153): the pack's
//!   `options/vehicles`, with the region's constants in an override
//!   `vehicle_type_choice.yaml` ([`crate::vehicles`]). Not allowed with
//!   telecommute frequency or school escorting.
//! - **School escorting** ([`crate::school_escorting`]): linked school
//!   drop-offs and pickups, using the regional passenger-count correction.
//!
//! An option that is on is recorded in `run.json` and the run key under
//! [`RECORD_KEY`], so it is inside `results_sha256` and a resumed run cannot
//! switch it. With every option off nothing is added, so a default run's
//! files are what they were before the options existed.

use std::path::Path;

use crate::{Result, RunOptions};

/// The key of `run.json` and the run key that lists the options a run used.
pub const RECORD_KEY: &str = "run_options";

/// The pack option of telecommute frequency.
pub const TELECOMMUTE_OPTION: &str = "telecommute_frequency";
/// The run option's key under [`RECORD_KEY`].
pub const TELECOMMUTE_KEY: &str = "telecommute_frequency";
/// The run option's key under [`RECORD_KEY`].
pub const MTC_CURVES_KEY: &str = "volume_delay_curves";
/// The run option's key under [`RECORD_KEY`].
pub const EXPLICIT_ERROR_TERMS_KEY: &str = "explicit_error_terms";

/// What the planner reads about explicit error terms, on the run screen
/// and in the run's notices.
pub const EXPLICIT_ERROR_TERMS_TEXT: &str = "Explicit error terms give each person a fixed random preference for each option, tied to that option, and the person takes the option with the highest total. Under the same seed, a scenario that changes one road or zone changes only the choices of people for whom that change, or its effect on travel times and on other people's choices, outweighs their preference. Under the default method, any change in any option's probability can switch choices of people the project does not touch. That difference shows up as noise between scenarios. It does not change coefficients, expected mode or destination shares, or the uncalibrated status, and it does not remove the randomness within one run. Compare a scenario only with a base run made with the same setting and the same seed.";

/// Said in the results of a run with explicit error terms: what changes in
/// the destination logsum columns.
pub const EXPLICIT_ERROR_TERMS_LOGSUM_NOTE: &str = "With explicit error terms, destination choice samples its 30 candidate zones by ActivitySim's Poisson method, and the destination logsums the run writes (workplace_location_logsum and school_location_logsum in persons.csv, destination_logsum in tours.csv and trips.csv) run about ln(30) = 3.4 lower than in a run without them. Compare those columns only between runs made with the same setting. The work-from-home step reads the workplace logsum; its loop sets its constant so the share of workers at home meets the ACS target either way.";

/// What the planner reads about telecommute frequency, on the run screen
/// and in the run's notices.
pub const TELECOMMUTE_TEXT: &str = "Hybrid work is modeled with coefficients borrowed from the Metropolitan Washington Council of Governments' model in ActivitySim. Each worker who does not work from home chooses to telecommute 0, 1, 2 to 3, or 4 days a week, and on the modeled weekday telecommuters are more likely to stay home or make only non-work trips. These shares are not calibrated to this region: the Census Bureau's American Community Survey counts workers who usually work at home, not how many days others telecommute. Treat the effect on work trips as a sensitivity test, not a forecast.";

/// Said beside the commute mode comparison of a run with telecommute
/// frequency on.
pub const TELECOMMUTE_CHECK_NOTE: &str = "Telecommute frequency is on in this run. Telecommuters are more likely to make no work tour on the modeled weekday, so the model's commuters on the day are fewer than the ACS's usual commuters, who are counted by how they usually got to work last week whatever days they worked at home. The mode shares compare those two groups as they are.";

/// The clause of the reality check's commute note that a run with
/// telecommute frequency on makes untrue.
const NO_HYBRID_CLAUSE: &str = ", and the model has no hybrid workers.";

/// What the planner reads about MTC's volume-delay curves, on the run
/// screen and in the run's notices: the caution about short OpenStreetMap
/// links comes first.
pub const MTC_CURVES_TEXT: &str = "Congested road times use Travel Model One's volume-delay curves by road type (MTC, San Francisco Bay Area): its freeway curve on freeways and its Akcelik curve, with MTC's critical speeds, on expressways, ramps, arterials, collectors, and local streets, in place of the BPR curves every other run uses. Caution: over capacity, the Akcelik curve adds delay by the minute whatever a link's length (at 1.2 times a period's capacity, at least 6 minutes a link). MTC drew it for its own network, where a link runs from one major intersection to the next; OpenStreetMap splits roads into many short links, so a route through a congested area can collect that delay several times over. Treat results with these curves as a sensitivity test, not a forecast. No reference run exists for a network that mixes the two curves, and results remain uncalibrated.";

/// The run options that are on, as `run.json` and the run key record them,
/// or `None` when every option is off.
pub fn record_json(opts: &RunOptions) -> Option<serde_json::Value> {
    let mut m = serde_json::Map::new();
    if opts.telecommute {
        m.insert(
            TELECOMMUTE_KEY.into(),
            serde_json::json!({
                "pack_options_searched": pack_options(opts),
                "coefficients": "MWCOG (ActivitySim 1.6.0 prototype_mwcog), uncalibrated",
            }),
        );
    }
    if opts.vehicles {
        m.insert(
            crate::vehicles::KEY.into(),
            crate::vehicles::record_json(&pack_options(opts)),
        );
    }
    if opts.school_escorting {
        m.insert(
            crate::school_escorting::KEY.into(),
            serde_json::json!({
                "pack_options_searched": pack_options(opts),
                "coefficients": "ActivitySim 1.6.0 prototype_mtc_extended, uncalibrated",
                "empty_passenger_list_counts_as_zero": true,
            }),
        );
    }
    if opts.mtc_volume_delay {
        m.insert(
            MTC_CURVES_KEY.into(),
            serde_json::json!({
                "curves": "mtc",
                "source": "MTC Travel Model One SpeedFlowCurve.block and FreeFlowSpeed.block",
            }),
        );
    }
    if opts.explicit_error_terms {
        m.insert(
            EXPLICIT_ERROR_TERMS_KEY.into(),
            serde_json::json!({
                "settings": {"use_explicit_error_terms": true, "sample_method": "unset (Poisson location sampling)"},
                "source": "ActivitySim 1.6.0 use_explicit_error_terms (core/configuration/top.py:784)",
                "logsums": EXPLICIT_ERROR_TERMS_LOGSUM_NOTE,
            }),
        );
    }
    (!m.is_empty()).then_some(serde_json::Value::Object(m))
}

/// The pack options a demand run searches, in the order
/// `Pack::option_dirs` takes them: telecommute frequency or vehicles before
/// work from home, as the options' READMEs order the folders. A run never
/// has both of the first two ([`refusal`]).
pub fn pack_options(opts: &RunOptions) -> Vec<&'static str> {
    let mut out = Vec::new();
    if opts.telecommute {
        out.push(TELECOMMUTE_OPTION);
    }
    if opts.vehicles {
        out.push(crate::vehicles::OPTION);
    }
    if opts.school_escorting {
        out.push(crate::school_escorting::KEY);
    }
    out.push(crate::work_from_home::OPTION);
    out
}

/// Why a set of options cannot run together, or `None`. Telecommute
/// frequency and vehicles each replace the model list, and the pack has no
/// folder combining them; `Pack::option_dirs` would not catch the pair once
/// work from home is on, because each has a combined folder with work from
/// home that holds `settings.yaml`.
pub fn refusal(opts: &RunOptions) -> Option<&'static str> {
    incompatible_options(opts.telecommute, opts.vehicles, opts.school_escorting)
}

/// Check the same conflicts before creating a desktop job or a CLI folder.
pub fn incompatible_options(
    telecommute: bool,
    vehicles: bool,
    school_escorting: bool,
) -> Option<&'static str> {
    if school_escorting && (vehicles || telecommute) {
        Some(crate::school_escorting::CONFLICT)
    } else {
        (telecommute && vehicles).then_some(crate::vehicles::REFUSE_WITH_TELECOMMUTE)
    }
}

/// Which options a finished run used, from its `run.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Used {
    pub telecommute: bool,
    pub mtc_volume_delay: bool,
    pub explicit_error_terms: bool,
    pub vehicles: bool,
    pub school_escorting: bool,
}

/// Which options a `run.json` record names.
pub fn used_in(record: &serde_json::Value) -> Used {
    let o = &record[RECORD_KEY];
    Used {
        telecommute: o.get(TELECOMMUTE_KEY).is_some(),
        mtc_volume_delay: o.get(MTC_CURVES_KEY).is_some(),
        explicit_error_terms: o.get(EXPLICIT_ERROR_TERMS_KEY).is_some(),
        vehicles: o.get(crate::vehicles::KEY).is_some(),
        school_escorting: o.get(crate::school_escorting::KEY).is_some(),
    }
}

/// Which options the run in `root` used; none when it has no `run.json`.
pub fn used(root: &Path) -> Result<Used> {
    let p = root.join("run.json");
    if !p.is_file() {
        return Ok(Used::default());
    }
    let record: serde_json::Value = crate::context::read_json(&p)?;
    Ok(used_in(&record))
}

/// Adds what the reality check must say about the options a run used:
/// beside the commute mode comparison, that telecommuters make fewer
/// commuters on the day; beside traffic volumes, that MTC's curves were
/// used. Returns whether it changed anything.
pub fn note_check(rc: &mut tm_check::RealityCheck, used: Used) -> bool {
    let mut changed = false;
    for c in &mut rc.comparisons {
        match c.key.as_str() {
            "commute_mode" if used.telecommute => {
                for n in &mut c.notes {
                    if n.ends_with(NO_HYBRID_CLAUSE) {
                        let keep = n.len() - NO_HYBRID_CLAUSE.len();
                        n.truncate(keep);
                        n.push_str(
                            "; with telecommute frequency on, a telecommuter's day is decided by the telecommute step and the daily activity pattern.",
                        );
                    }
                }
                c.notes.push(TELECOMMUTE_CHECK_NOTE.to_string());
                changed = true;
            }
            "traffic_volumes" if used.mtc_volume_delay => {
                // The caution, as its own sentence after the first.
                let caution = MTC_CURVES_TEXT
                    .split_once("Caution: ")
                    .map_or(MTC_CURVES_TEXT, |(_, rest)| rest);
                let mut chars = caution.chars();
                let caution = match chars.next() {
                    Some(f) => format!("{}{}", f.to_uppercase(), chars.as_str()),
                    None => String::new(),
                };
                c.notes.push(format!(
                    "This run used MTC's volume-delay curves. {caution}"
                ));
                changed = true;
            }
            _ => {}
        }
    }
    changed
}

/// The `telecommute_frequency` section of `summary.json`.
pub fn summary_json(
    by_frequency: &std::collections::BTreeMap<String, usize>,
    work_tours: &std::collections::BTreeMap<String, usize>,
) -> serde_json::Value {
    let rows: Vec<serde_json::Value> = by_frequency
        .iter()
        .map(|(k, n)| {
            let w = work_tours.get(k).copied().unwrap_or(0);
            serde_json::json!({
                "telecommute_frequency": if k.is_empty() { "(none: no workplace in the region, or works from home)" } else { k.as_str() },
                "workers": n,
                "with_a_work_tour_on_the_modeled_day": w,
                "share_with_a_work_tour": if *n > 0 { w as f64 / *n as f64 } else { 0.0 },
            })
        })
        .collect();
    serde_json::json!({
        "about": "Workers by how many days a week they telecommute (the pack's telecommute_frequency option, coefficients from ActivitySim's MWCOG example, uncalibrated), and how many of each made a work tour on the modeled weekday.",
        "what_it_means": TELECOMMUTE_TEXT,
        "workers_by_frequency": rows,
    })
}

/// The line `summary.json` adds to its list of changes to the donor model
/// for each option that is on.
pub fn change_texts(opts: &RunOptions) -> Vec<String> {
    let mut out = Vec::new();
    if opts.school_escorting {
        out.push(format!(
            "School escorting is on (--school-escorting). {} {}",
            crate::school_escorting::TEXT,
            crate::school_escorting::CORRECTION
        ));
    }
    if opts.telecommute {
        out.push(format!(
            "Telecommute frequency is on (--telecommute; the pack's options/telecommute_frequency, searched with options/work_from_home and their combined folder first). {TELECOMMUTE_TEXT}"
        ));
    }
    if opts.vehicles {
        out.push(format!(
            "Household vehicles are on (--vehicles; the pack's options/vehicles, searched with options/work_from_home and their combined folder first, and a vehicle_type_choice.yaml in this run's override folder that sets the region's CBSA, MSA_POP, and CHARGERS_PER_CAP). Tour and trip mode choice price driving at the operating cost of the vehicle each tour uses instead of one regional cost per mile. {}",
            crate::vehicles::TEXT
        ));
    }
    if opts.mtc_volume_delay {
        out.push(format!(
            "MTC's volume-delay curves are on (--mtc-volume-delay). {MTC_CURVES_TEXT}"
        ));
    }
    if opts.explicit_error_terms {
        out.push(format!(
            "Explicit error terms are on (--explicit-error-terms; settings.yaml use_explicit_error_terms true, sample_method unset, so location sampling is Poisson). {EXPLICIT_ERROR_TERMS_TEXT} {EXPLICIT_ERROR_TERMS_LOGSUM_NOTE}"
        ));
    }
    out
}

/// The run's notices for the options that are on.
pub fn notices(opts: &RunOptions) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if opts.school_escorting {
        out.push((
            "school-escorting",
            crate::school_escorting::TEXT.to_string(),
        ));
    }
    if opts.telecommute {
        out.push(("telecommute-frequency", TELECOMMUTE_TEXT.to_string()));
    }
    if opts.vehicles {
        out.push(("vehicles", crate::vehicles::TEXT.to_string()));
    }
    if opts.mtc_volume_delay {
        out.push(("volume-delay-curves", MTC_CURVES_TEXT.to_string()));
    }
    if opts.explicit_error_terms {
        out.push((
            "explicit-error-terms",
            format!("{EXPLICIT_ERROR_TERMS_TEXT} {EXPLICIT_ERROR_TERMS_LOGSUM_NOTE}"),
        ));
    }
    out
}

/// The columns `network_links.csv` gains when the network uses MTC's
/// curves, after its own: the curve of each link (`akcelik`, or `bpr` with
/// the link's `bpr_alpha` and `bpr_beta`), and for each direction MTC's
/// capacity class, critical speed, and the Akcelik delay parameter
/// `(D/CritSpd - D/FFS)^2` in hours squared.
pub const CURVE_COLUMNS: [&str; 7] = [
    "volume_delay_curve",
    "ab_akcelik_capclass",
    "ab_akcelik_critical_speed_mph",
    "ab_akcelik_delay_h2",
    "ba_akcelik_capclass",
    "ba_akcelik_critical_speed_mph",
    "ba_akcelik_delay_h2",
];

/// `network_links.csv` (the network's car link table, one row per link in
/// link order) with [`CURVE_COLUMNS`] added. Unchanged when no link carries
/// MTC's Akcelik curve.
pub fn add_curve_columns(
    csv_text: &[u8],
    net: &tm_roadnet::RoadNetwork,
) -> std::result::Result<Vec<u8>, String> {
    if !net.uses_akcelik() {
        return Ok(csv_text.to_vec());
    }
    let mut r = csv::ReaderBuilder::new()
        .has_headers(true)
        .from_reader(csv_text);
    let mut w = csv::Writer::from_writer(Vec::new());
    let mut header: Vec<String> = r
        .headers()
        .map_err(|e| e.to_string())?
        .iter()
        .map(str::to_string)
        .collect();
    header.extend(CURVE_COLUMNS.iter().map(|s| s.to_string()));
    w.write_record(&header).map_err(|e| e.to_string())?;
    let mut links = net.car.links.iter();
    for rec in r.records() {
        let rec = rec.map_err(|e| e.to_string())?;
        let l = links
            .next()
            .ok_or("network_links.csv has more rows than the network has links")?;
        let mut row: Vec<String> = rec.iter().map(str::to_string).collect();
        // A link without the Akcelik curve keeps the BPR curve of its
        // bpr_alpha and bpr_beta columns (MTC's freeway curve on freeways).
        row.push(
            if l.ab.akcelik.is_some() {
                "akcelik"
            } else {
                "bpr"
            }
            .into(),
        );
        for d in [Some(&l.ab), l.ba.as_ref()] {
            match d.and_then(|d| d.akcelik.as_ref()) {
                Some(k) => row.extend([
                    k.capclass.to_string(),
                    k.critical_speed_mph.to_string(),
                    k.delay_h2.to_string(),
                ]),
                None => row.extend([String::new(), String::new(), String::new()]),
            }
        }
        w.write_record(&row).map_err(|e| e.to_string())?;
    }
    if links.next().is_some() {
        return Err("network_links.csv has fewer rows than the network has links".into());
    }
    w.into_inner().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
