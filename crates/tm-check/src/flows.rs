//! Home-to-work flows and commute distance: the model's workplace choices
//! against LEHD LODES origin-destination flows, with the share of flows
//! that leave or enter the region beside them.
//!
//! The resident person table assigns workplaces within the region. Separate
//! vehicle trips through boundary stations never enter the person table.
//! These comparisons cover workplace choices before traffic assignment.
//!
//! Flows are compared between districts, census tracts by default: block
//! groups are too small for the model's sample of workers and for LODES,
//! whose block-level flows carry noise added for confidentiality. The
//! planner can pass other districts (towns, for example).

use std::collections::{BTreeMap, BTreeSet};

use tm_data::lodes::{JobType, LodesRegion, OdPart};
use tm_data::lodes_external::LodesOutbound;
use tm_data::region::{LonLat, Region};

use crate::guidelines;
use crate::model::{CheckError, ModelRun, Result, ZoneCrosswalk, ZoneMatrix, ids, ints};
use crate::report::{Cell, Comparison, SourceNote, Table, Unit, pct, thousands};

/// How block groups are grouped into districts.
#[derive(Clone, Debug, PartialEq)]
pub enum Districts {
    /// Census tract (first 11 digits of the block group GEOID).
    Tract,
    /// County (first 5 digits).
    County,
    /// Block group GEOID to district name, supplied by the caller.
    Custom(BTreeMap<String, String>),
}

impl Districts {
    pub fn of(&self, bg: &str) -> Option<String> {
        match self {
            Districts::Tract => bg.get(..11).map(str::to_string),
            Districts::County => bg.get(..5).map(str::to_string),
            Districts::Custom(m) => m.get(bg).cloned(),
        }
    }
    fn noun(&self) -> &'static str {
        match self {
            Districts::Tract => "census tract",
            Districts::County => "county",
            Districts::Custom(_) => "district",
        }
    }
}

/// Jobs counted from LODES for the region, all as whole jobs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalFlows {
    pub year: u16,
    /// Jobs held by residents of the region, from the residence area
    /// characteristics (RAC), wherever the job is.
    pub resident_jobs_rac: i64,
    /// Home and work both in the region.
    pub home_in_work_in: i64,
    /// Home in the region, work outside it in one of the region's states.
    pub home_in_work_out_same_states: i64,
    /// Home in the region, work in another state, from other states' aux
    /// files of the same year; `None` when those files were not read.
    pub home_in_work_other_states: Option<i64>,
    /// The same, from an earlier year's file, for states with no workplace
    /// data in `year` (Michigan after 2021, Alaska after 2016). These jobs are
    /// **not** part of `resident_jobs_rac`, so they are in no share.
    pub home_in_work_other_states_earlier: Option<i64>,
    /// Jobs located in the region (WAC).
    pub jobs_in_region_wac: i64,
    /// Work in the region, home outside it in one of the region's states.
    pub work_in_home_out_same_states: i64,
    /// Work in the region, home in another state (region states' aux files).
    pub work_in_home_other_states: i64,
}

fn study_basis(lodes: &LodesRegion) -> Result<(JobType, u16)> {
    let basis = lodes
        .commuting_basis()
        .map_err(|e| CheckError::Invalid(e.to_string()))?;
    for st in &lodes.states {
        if st.od.column("S000").is_none() {
            return Err(CheckError::Invalid(format!(
                "LODES {} flows lack S000",
                st.state.name()
            )));
        }
    }
    Ok(basis)
}

/// Counts LODES flows in and out of the region for one year and job definition.
pub fn external_flows(
    region: &Region,
    lodes: &LodesRegion,
    outbound: Option<&LodesOutbound>,
) -> Result<ExternalFlows> {
    let (job_type, year) = study_basis(lodes)?;
    if let Some(o) = outbound {
        o.validate_for(job_type, year)
            .map_err(|e| CheckError::Invalid(e.to_string()))?;
    }
    let mut e = ExternalFlows {
        year,
        ..Default::default()
    };
    let states: BTreeSet<String> = region
        .states()
        .iter()
        .map(|s| s.code().to_string())
        .collect();
    for st in &lodes.states {
        let s0 = st.od.column("S000").expect("checked at study_basis");
        let missing = |table: &str| {
            CheckError::Invalid(format!("LODES {} {table} lacks C000", st.state.name()))
        };
        e.resident_jobs_rac += st.rac_blocks.total("C000").ok_or_else(|| missing("RAC"))?;
        e.jobs_in_region_wac += st.wac_blocks.total("C000").ok_or_else(|| missing("WAC"))?;
        for f in &st.od.flows {
            let h = region.contains_geoid(&f.h_geocode);
            let w = region.contains_geoid(&f.w_geocode);
            let v = f.values[s0];
            let h_in_state = f.h_geocode.get(..2).is_some_and(|c| states.contains(c));
            match (h, w) {
                (true, true) => e.home_in_work_in += v,
                (true, false) => e.home_in_work_out_same_states += v,
                (false, true) if f.part == OdPart::Main || h_in_state => {
                    e.work_in_home_out_same_states += v
                }
                (false, true) => e.work_in_home_other_states += v,
                _ => {}
            }
        }
    }
    e.home_in_work_other_states = outbound.map(|o| o.jobs_same_year());
    e.home_in_work_other_states_earlier = outbound.map(|o| o.jobs_earlier_years());
    Ok(e)
}

/// The expansion weight of a person's household, or an error naming the
/// person when the household is not in the households table.
fn person_weight(w: &BTreeMap<i64, f64>, person: i64, household: i64) -> Result<f64> {
    w.get(&household).copied().ok_or_else(|| {
        CheckError::Invalid(format!(
            "person {person} names household {household}, which is not in the households table"
        ))
    })
}

fn lodes_sources(lodes: &LodesRegion, outbound: Option<&LodesOutbound>) -> Vec<SourceNote> {
    let mut v: Vec<SourceNote> = lodes
        .states
        .iter()
        .map(|s| SourceNote {
            dataset: format!(
                "LEHD Origin-Destination Employment Statistics (LODES {}), {}, origin-destination (main and aux), \
                 residence and workplace area characteristics, {} ({})",
                s.release_format,
                s.state.name(),
                s.job_type.describe(), s.job_type.code()
            ),
            publisher: "U.S. Census Bureau".into(),
            vintage: s.year.to_string(),
            detail: format!("Data vintage {} (from the state's version.txt).", s.data_vintage),
        })
        .collect();
    if let Some(o) = outbound {
        let read = o.states.iter().filter(|s| s.year.is_some()).count();
        v.push(SourceNote {
            dataset: format!("LODES origin-destination auxiliary files for workplaces outside the study states, {} ({})", o.job_type.describe(), o.job_type.code()),
            publisher: "U.S. Census Bureau".into(),
            vintage: o.year.to_string(),
            detail: format!("Read {read} files. The notes list earlier years and missing states."),
        });
    }
    v
}

/// How the LODES job type read differs from the model's workers.
fn job_type_note(lodes: &LodesRegion) -> String {
    match lodes.states.first().map(|s| s.job_type) {
        Some(JobType::JT00) | None => "LODES job type \"all jobs\" includes second jobs (JT00). A person with two jobs counts twice. The resident model assigns each worker one usual workplace."
            .to_string(),
        Some(JobType::JT01) => "LODES primary jobs (JT01) count each covered worker once at the highest-paying job. The resident model assigns one usual workplace per worker."
            .to_string(),
        Some(other) => format!(
            "These LODES counts are {} only ({}), a part of all jobs. The model places every worker at one usual \
             workplace, whoever the employer is, so totals differ by definition.",
            other.describe(),
            other.code()
        ),
    }
}

/// One row per district pair, plus the external summary.
pub fn home_to_work_flows(
    run: &ModelRun,
    xwalk: &ZoneCrosswalk,
    region: &Region,
    lodes: &LodesRegion,
    outbound: Option<&LodesOutbound>,
    districts: &Districts,
) -> Result<Comparison> {
    let e = external_flows(region, lodes, outbound)?;
    let mut c = Comparison::new("home_to_work_flows", "Home-to-work flows");

    // Model workers by home and work district.
    let w = run.household_weights()?;
    let pid = ids(&run.persons, "person_id")?;
    let hid = ints(&run.persons, "household_id")?;
    let home = ints(&run.persons, "home_zone_id")?;
    let work = ints(&run.persons, "workplace_zone_id")?;
    let mut model: BTreeMap<(String, String), f64> = BTreeMap::new();
    let (mut model_workers, mut model_unmapped) = (0.0, 0.0);
    for i in 0..hid.len() {
        if work[i] < 0 {
            continue;
        }
        let wt = person_weight(&w, pid[i], hid[i])?;
        model_workers += wt;
        let hd = xwalk.geoid(home[i]).and_then(|g| districts.of(g));
        let wd = xwalk.geoid(work[i]).and_then(|g| districts.of(g));
        match (hd, wd) {
            (Some(h), Some(d)) => *model.entry((h, d)).or_default() += wt,
            _ => model_unmapped += wt,
        }
    }
    // LODES flows with both ends in the region, by district.
    let mut obs: BTreeMap<(String, String), f64> = BTreeMap::new();
    let mut obs_unmapped = 0.0;
    for st in &lodes.states {
        let s0 = st.od.column("S000").expect("checked at study_basis");
        for f in &st.od.flows {
            if !(region.contains_geoid(&f.h_geocode) && region.contains_geoid(&f.w_geocode)) {
                continue;
            }
            let v = f.values[s0] as f64;
            match (
                districts.of(&f.h_geocode[..12]),
                districts.of(&f.w_geocode[..12]),
            ) {
                (Some(h), Some(d)) => *obs.entry((h, d)).or_default() += v,
                _ => obs_unmapped += v,
            }
        }
    }
    let mt: f64 = model.values().sum();
    let ot: f64 = obs.values().sum();

    // External summary.
    let mut x = Table::new(
        "external",
        "LODES jobs and resident workplace choices before traffic assignment",
        &[
            ("lodes_jobs", "LODES jobs", Unit::Count),
            ("lodes_share", "LODES share", Unit::Percent),
            ("model_workers", "Model workers", Unit::Count),
            ("model_share", "Model share", Unit::Percent),
        ],
    );
    let rac = e.resident_jobs_rac as f64;
    let wac = e.jobs_in_region_wac as f64;
    let share = |v: f64, of: f64| Cell::of(100.0 * v / of, "no jobs");
    let none = || Cell::Missing("outside the resident workplace table".into());
    x.push(
        "residents_all",
        "Jobs held by residents of the region (RAC, any workplace)",
        vec![
            Cell::Number(rac),
            Cell::Number(100.0),
            Cell::Number(model_workers),
            Cell::Number(100.0),
        ],
    );
    x.push(
        "residents_work_in",
        "  Work in the region",
        vec![
            Cell::Number(e.home_in_work_in as f64),
            share(e.home_in_work_in as f64, rac),
            Cell::Number(model_workers),
            Cell::Number(100.0),
        ],
    );
    x.push(
        "residents_work_out_same_states",
        "  Work elsewhere in the study states",
        vec![
            Cell::Number(e.home_in_work_out_same_states as f64),
            share(e.home_in_work_out_same_states as f64, rac),
            none(),
            none(),
        ],
    );
    let other = e.home_in_work_other_states;
    x.push(
        "residents_work_other_states",
        "  Work outside the study states",
        vec![
            other.map_or(
                Cell::Missing("other states' LODES files were not read".into()),
                |v| Cell::Number(v as f64),
            ),
            other.map_or(
                Cell::Missing("other states' LODES files were not read".into()),
                |v| share(v as f64, rac),
            ),
            none(),
            none(),
        ],
    );
    let earlier = e.home_in_work_other_states_earlier.filter(|v| *v > 0);
    if let Some(n) = earlier {
        x.push(
            "residents_work_other_states_earlier",
            "  Work outside the study states in an earlier LODES year (excluded from the total)",
            vec![
                Cell::Number(n as f64),
                Cell::Missing(format!(
                    "these jobs are not in the {} total of residents' jobs, so they have no share of it",
                    e.year
                )),
                none(),
                none(),
            ],
        );
    }
    if let Some(o) = other {
        let gap = rac - (e.home_in_work_in + e.home_in_work_out_same_states + o) as f64;
        x.push(
            "residents_unaccounted",
            "  RAC total minus jobs accounted for by same-year flows",
            vec![Cell::Number(gap), share(gap, rac), none(), none()],
        );
    }
    x.push(
        "jobs_all",
        "Jobs located in the region (WAC)",
        vec![
            Cell::Number(wac),
            Cell::Number(100.0),
            Cell::Number(model_workers),
            Cell::Number(100.0),
        ],
    );
    x.push(
        "jobs_held_by_residents",
        "  Held by residents of the region",
        vec![
            Cell::Number(e.home_in_work_in as f64),
            share(e.home_in_work_in as f64, wac),
            Cell::Number(model_workers),
            Cell::Number(100.0),
        ],
    );
    x.push(
        "jobs_held_same_states",
        "  Held by people living elsewhere in the study states",
        vec![
            Cell::Number(e.work_in_home_out_same_states as f64),
            share(e.work_in_home_out_same_states as f64, wac),
            none(),
            none(),
        ],
    );
    x.push(
        "jobs_held_other_states",
        "  Held by people living outside the study states",
        vec![
            Cell::Number(e.work_in_home_other_states as f64),
            share(e.work_in_home_other_states as f64, wac),
            none(),
            none(),
        ],
    );
    c.tables.push(x);

    // District pairs.
    let noun = districts.noun();
    let mut keys: BTreeSet<(String, String)> = model.keys().cloned().collect();
    keys.extend(obs.keys().cloned());
    let mut rows: Vec<((String, String), f64, f64)> = keys
        .into_iter()
        .map(|k| {
            let m = model.get(&k).copied().unwrap_or(0.0);
            let o = obs.get(&k).copied().unwrap_or(0.0);
            (k, m, o)
        })
        .collect();
    rows.sort_by(|a, b| {
        b.2.total_cmp(&a.2)
            .then(b.1.total_cmp(&a.1))
            .then(a.0.cmp(&b.0))
    });
    let mut t = Table::new(
        "pairs",
        &format!("Workers by home {noun} and work {noun}, flows inside the region"),
        &[
            ("model_workers", "Model workers", Unit::Count),
            ("model_share", "Model share", Unit::Percent),
            ("lodes_jobs", "LODES jobs", Unit::Count),
            ("lodes_share", "LODES share", Unit::Percent),
            ("difference", "Model minus LODES", Unit::PercentPoints),
        ],
    );
    let (mut common, mut intra_m, mut intra_o) = (0.0, 0.0, 0.0);
    let (mut sx, mut sy, mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for ((h, d), m, o) in &rows {
        let (pm, po) = (m / mt, o / ot);
        common += pm.min(po);
        if h == d {
            intra_m += pm;
            intra_o += po;
        }
        sx += pm;
        sy += po;
        sxx += pm * pm;
        syy += po * po;
        sxy += pm * po;
        t.push(
            &format!("{h}>{d}"),
            &format!("{h} to {d}"),
            vec![
                Cell::Number(*m),
                Cell::of(100.0 * pm, "no model workers"),
                Cell::Number(*o),
                Cell::of(100.0 * po, "no LODES flows"),
                Cell::of(100.0 * (pm - po), "one side is empty"),
            ],
        );
    }
    let n = rows.len() as f64;
    let r = (n * sxy - sx * sy) / ((n * sxx - sx * sx).sqrt() * (n * syy - sy * sy).sqrt());
    c.tables.push(t);
    let mut s = Table::new(
        "measures",
        "Flow pattern measures",
        &[
            ("model", "Model", Unit::Ratio),
            ("lodes", "LODES", Unit::Ratio),
        ],
    );
    s.push(
        "intra_share",
        &format!("Share of in-region flows that stay in the home {noun}, percent"),
        vec![
            Cell::of(100.0 * intra_m, "no model workers"),
            Cell::of(100.0 * intra_o, "no LODES flows"),
        ],
    );
    s.push(
        "shares_in_common",
        &format!("Flows in common: sum over {noun} pairs of the smaller of the two shares (1 means identical)"),
        vec![Cell::of(common, "no data"), Cell::Missing("same value".into())],
    );
    s.push(
        "pair_correlation",
        &format!("Correlation of {noun}-pair shares"),
        vec![
            Cell::of(r, "too few pairs"),
            Cell::Missing("same value".into()),
        ],
    );
    c.tables.push(s);

    c.summary.push(format!(
        "LODES ({}) counts {} jobs held by residents of the region. {} are in the region.",
        e.year,
        thousands(rac),
        pct(100.0 * e.home_in_work_in as f64 / rac)
    ));
    let out_total = e.home_in_work_out_same_states + other.unwrap_or(0);
    c.summary.push(match other {
        Some(o) => format!(
            "{} of residents' jobs ({}) are outside the region. Those jobs include {} elsewhere in the study states and {} in other states.",
            thousands(out_total as f64),
            pct(100.0 * out_total as f64 / rac),
            thousands(e.home_in_work_out_same_states as f64),
            thousands(o as f64)
        ),
        None => format!(
            "At least {} of residents' jobs ({}) are elsewhere in the study states. Flows to other states were unavailable.",
            thousands(e.home_in_work_out_same_states as f64),
            pct(100.0 * e.home_in_work_out_same_states as f64 / rac)
        ),
    });
    if let Some(n) = earlier {
        c.summary.push(format!(
            "Another {} residents' jobs are in states whose newest LODES workplace data is older than {}. They are \
             shown in their own row and are in none of the shares, because the {} total of residents' jobs does not \
             include them.",
            thousands(n as f64),
            e.year,
            e.year
        ));
    }
    let inbound = e.work_in_home_out_same_states + e.work_in_home_other_states;
    c.summary.push(format!(
        "People who live outside the region hold {} of the {} jobs in it ({}). This comparison covers the resident model's workplace choices within the region. Separate vehicle trips through boundary stations do not enter the workplace table.",
        thousands(inbound as f64),
        thousands(wac),
        pct(100.0 * inbound as f64 / wac)
    ));
    c.summary.push(format!(
        "Inside the region, {} of LODES flows and {} of model workers stay in their home {noun}; the two {noun}-pair \
         patterns have {:.2} of their flows in common.",
        pct(100.0 * intra_o),
        pct(100.0 * intra_m),
        common
    ));
    if model_unmapped > 0.0 || obs_unmapped > 0.0 {
        c.notes.push(format!(
            "Left out of the {noun} table because a block group has no {noun}: {} model workers and {} LODES jobs.",
            thousands(model_unmapped),
            thousands(obs_unmapped)
        ));
    }
    if let Some(o) = outbound {
        let earlier: Vec<String> = o
            .earlier_years()
            .map(|s| format!("{} ({})", s.usps, s.year.unwrap_or(0)))
            .collect();
        if !earlier.is_empty() {
            c.notes.push(format!(
                "Jobs in {} are from an earlier LODES year, the latest those states publish. A state with no \
                 workplace data for {} adds no jobs to any other state's residence totals for that year, so these \
                 jobs are counted beside the {} total, not inside it.",
                earlier.join(", "),
                e.year,
                e.year
            ));
        }
        let missing: Vec<String> = o.missing().map(|s| s.usps.clone()).collect();
        if !missing.is_empty() {
            c.notes.push(format!(
                "LODES publishes no workplace flows for {}, so jobs there are not counted.",
                missing.join(", ")
            ));
        }
    }
    c.notes.extend([
        job_type_note(lodes),
        "LODES covers jobs in unemployment insurance records and federal civilian employment; it leaves out most \
         self-employed people, so some home-to-work flows are missing from it. Its block-level flows carry noise \
         added for confidentiality, which grouping into districts reduces."
            .to_string(),
        "LODES places a job at the employer's reporting location, which for some multi-site employers is not where \
         the person works."
            .to_string(),
    ]);
    c.sources = lodes_sources(lodes, outbound);
    Ok(c)
}

/// Commute distance bands, miles: lower bounds.
pub const DISTANCE_BANDS: [f64; 8] = [0.0, 1.0, 2.0, 5.0, 10.0, 15.0, 20.0, 30.0];

fn band_of(d: f64) -> usize {
    DISTANCE_BANDS.iter().rposition(|lo| d >= *lo).unwrap_or(0)
}

/// Straight-line distance in miles: the haversine formula on a sphere of
/// the mean Earth radius (6,371,008.8 m), with the software math library so
/// the result is the same on every platform.
pub fn straight_miles(a: LonLat, b: LonLat) -> f64 {
    let (p1, p2) = (a.lat.to_radians(), b.lat.to_radians());
    let (s1, s2) = (
        libm::sin((p2 - p1) / 2.0),
        libm::sin((b.lon - a.lon).to_radians() / 2.0),
    );
    let h = s1 * s1 + libm::cos(p1) * libm::cos(p2) * s2 * s2;
    2.0 * 6_371_008.8 * libm::asin(h.sqrt().min(1.0)) / 1609.344
}

/// Commute distance: straight-line distance between the home and work
/// block groups' internal points, for the model and for LODES flows inside
/// the region. The model's network distance is shown beside it when a
/// matrix is given.
pub fn commute_distance(
    run: &ModelRun,
    xwalk: &ZoneCrosswalk,
    bg_points: &BTreeMap<String, LonLat>,
    points_source: &SourceNote,
    region: &Region,
    lodes: &LodesRegion,
    matrix: Option<&ZoneMatrix>,
) -> Result<Comparison> {
    study_basis(lodes)?;
    let w = run.household_weights()?;
    let pid = ids(&run.persons, "person_id")?;
    let hid = ints(&run.persons, "household_id")?;
    let home = ints(&run.persons, "home_zone_id")?;
    let work = ints(&run.persons, "workplace_zone_id")?;
    let nb = DISTANCE_BANDS.len();
    let mut model = vec![0.0; nb];
    let (mut mw, mut md, mut net_w, mut net_d, mut m_skip) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for i in 0..pid.len() {
        if work[i] < 0 {
            continue;
        }
        let wt = person_weight(&w, pid[i], hid[i])?;
        let pts = xwalk
            .geoid(home[i])
            .and_then(|g| bg_points.get(g))
            .zip(xwalk.geoid(work[i]).and_then(|g| bg_points.get(g)));
        let Some((a, b)) = pts else {
            m_skip += wt;
            continue;
        };
        let d = straight_miles(*a, *b);
        model[band_of(d)] += wt;
        mw += wt;
        md += wt * d;
        if let Some(nd) = matrix.and_then(|m| m.distance(home[i], work[i])) {
            net_w += wt;
            net_d += wt * nd;
        }
    }
    let mut obs = vec![0.0; nb];
    let (mut ow, mut od, mut o_skip) = (0.0, 0.0, 0.0);
    for st in &lodes.states {
        let s0 = st.od.column("S000").expect("checked at study_basis");
        for f in &st.od.flows {
            if !(region.contains_geoid(&f.h_geocode) && region.contains_geoid(&f.w_geocode)) {
                continue;
            }
            let v = f.values[s0] as f64;
            let (Some(a), Some(b)) = (
                bg_points.get(&f.h_geocode[..12]),
                bg_points.get(&f.w_geocode[..12]),
            ) else {
                o_skip += v;
                continue;
            };
            let d = straight_miles(*a, *b);
            obs[band_of(d)] += v;
            ow += v;
            od += v * d;
        }
    }
    let (mm, om) = (md / mw, od / ow);
    let mut c = Comparison::new("commute_distance", "Commute distance");
    let mut t = Table::new(
        "bands",
        "Home-to-work flows inside the region by straight-line distance",
        &[
            ("model_workers", "Model workers", Unit::Count),
            ("model_share", "Model share", Unit::Percent),
            ("lodes_jobs", "LODES jobs", Unit::Count),
            ("lodes_share", "LODES share", Unit::Percent),
            ("difference", "Model minus LODES", Unit::PercentPoints),
        ],
    );
    let (mut cmin, mut cmax) = (0.0, 0.0);
    for i in 0..nb {
        let label = match DISTANCE_BANDS.get(i + 1) {
            Some(hi) => format!("{} to {} miles", DISTANCE_BANDS[i], hi),
            None => format!("{} miles or more", DISTANCE_BANDS[i]),
        };
        let (pm, po) = (model[i] / mw, obs[i] / ow);
        cmin += pm.min(po);
        cmax += pm.max(po);
        t.push(
            &format!("{}", DISTANCE_BANDS[i]),
            &label,
            vec![
                Cell::Number(model[i]),
                Cell::of(100.0 * pm, "no model workers"),
                Cell::Number(obs[i]),
                Cell::of(100.0 * po, "no LODES flows"),
                Cell::of(100.0 * (pm - po), "one side is empty"),
            ],
        );
    }
    c.tables.push(t);
    let cr = cmin / cmax;
    let mut s = Table::new(
        "measures",
        "Distance measures",
        &[
            ("model", "Model", Unit::Miles),
            ("lodes", "LODES", Unit::Miles),
            ("guideline", "Published guideline", Unit::Text),
        ],
    );
    s.push(
        "mean_straight",
        "Mean straight-line distance, miles",
        vec![
            Cell::of(mm, "no model workers"),
            Cell::of(om, "no LODES flows"),
            Cell::Text(guidelines::MEAN_LENGTH_CELL.into()),
        ],
    );
    s.push(
        "mean_network",
        "Mean network distance in the model's matrix, miles",
        vec![
            match matrix {
                Some(_) => Cell::of(net_d / net_w, "no model commute is in the matrix"),
                None => Cell::Missing("no matrix was given".into()),
            },
            Cell::Missing("LODES has no network distance".into()),
            Cell::Missing("not compared".into()),
        ],
    );
    s.push(
        "coincidence_ratio",
        "Coincidence ratio of the two distance distributions (ratio, 1 means identical)",
        vec![
            Cell::of(cr, "no data"),
            Cell::Missing("same value".into()),
            Cell::Text(guidelines::COINCIDENCE_CELL.into()),
        ],
    );
    c.tables.push(s);
    c.summary.push(format!(
        "Mean straight-line home-to-work distance inside the region: model {mm:.1} miles, LODES {om:.1} miles \
         ({:+.0} percent). Coincidence ratio {cr:.2}.",
        // Rounded first, then + 0.0, so a gap under half a percent prints "+0", never "-0".
        (100.0 * (mm - om) / om).round() + 0.0
    ));
    if m_skip > 0.0 || o_skip > 0.0 {
        c.notes.push(format!(
            "Left out because a block group has no internal point: {} model workers and {} LODES jobs.",
            thousands(m_skip),
            thousands(o_skip)
        ));
    }
    c.notes.extend([
        "Both distances are straight lines between one point for the home block group and one for the work block \
         group (the points named in the sources), so the model and LODES are measured the same way. Workers who live \
         and work in the same block group count as zero miles on both sides."
            .to_string(),
        "Only flows with both ends in the region are compared; flows that leave or enter the region are counted in \
         the home-to-work flow comparison."
            .to_string(),
    ]);
    c.notes.extend(
        guidelines::TRIP_LENGTH_CAUTIONS
            .iter()
            .map(|s| s.to_string()),
    );
    c.sources = lodes_sources(lodes, None);
    c.sources.push(points_source.clone());
    c.guidelines = guidelines::trip_length();
    Ok(c)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::tests::{i, table};
    use tm_data::lodes::{Crosswalk, JobType, LodesState, LodesTable, OdFlow, OdTable};
    use tm_data::lodes_external::OutboundState;
    use tm_data::region::{CountyFips, StateFips};

    pub(crate) fn region() -> Region {
        Region::new("t", [CountyFips::new("50", "007").unwrap()]).unwrap()
    }

    fn area(col: &str, rows: &[(&str, i64)]) -> LodesTable {
        LodesTable {
            geocode_column: col.into(),
            columns: vec!["C000".into()],
            rows: rows
                .iter()
                .map(|(g, v)| tm_data::lodes::LodesRow {
                    geocode: (*g).into(),
                    values: vec![*v],
                })
                .collect(),
            create_dates: vec![],
        }
    }

    fn flow(w: &str, h: &str, part: OdPart, v: i64) -> OdFlow {
        OdFlow {
            w_geocode: w.into(),
            h_geocode: h.into(),
            part,
            values: vec![v],
        }
    }

    // Blocks: A1, A2 in tract 000100 (block groups ...0001001, ...0001002),
    // B1 in tract 000200, X in county 011 (same state, outside), N in NH.
    const A1: &str = "500070001001000";
    const A2: &str = "500070001002000";
    const B1: &str = "500070002001000";
    const X: &str = "500110001001000";
    const N: &str = "330090001001000";

    pub(crate) fn lodes() -> LodesRegion {
        let t = area("w_geocode", &[]);
        LodesRegion {
            states: vec![LodesState {
                state: StateFips::new("50").unwrap(),
                year: 2024,
                job_type: JobType::JT00,
                release_format: "8.5".into(),
                data_vintage: "v".into(),
                wac_blocks: area("w_geocode", &[(A1, 60), (B1, 41)]),
                wac_block_groups: t.clone(),
                rac_blocks: area("h_geocode", &[(A1, 50), (A2, 20), (B1, 33)]),
                rac_block_groups: t,
                od: OdTable {
                    columns: vec!["S000".into()],
                    flows: vec![
                        flow(A1, A1, OdPart::Main, 30),
                        flow(A1, A2, OdPart::Main, 10),
                        flow(B1, A1, OdPart::Main, 10),
                        flow(B1, B1, OdPart::Main, 20),
                        flow(X, A1, OdPart::Main, 5),
                        flow(X, B1, OdPart::Main, 13),
                        flow(A1, X, OdPart::Main, 15),
                        flow(B1, X, OdPart::Main, 4),
                        flow(A1, N, OdPart::Aux, 5),
                        flow(B1, N, OdPart::Aux, 7),
                        flow(X, X, OdPart::Main, 99),
                    ],
                },
                crosswalk: Crosswalk {
                    columns: vec![],
                    rows: vec![],
                },
            }],
        }
    }

    fn outbound() -> LodesOutbound {
        LodesOutbound {
            year: 2024,
            job_type: JobType::JT00,
            states: vec![
                OutboundState {
                    usps: "NH".into(),
                    year: Some(2024),
                    jobs_from_region: 9,
                },
                OutboundState {
                    usps: "MI".into(),
                    year: Some(2021),
                    jobs_from_region: 1,
                },
                OutboundState {
                    usps: "PR".into(),
                    year: None,
                    jobs_from_region: 0,
                },
            ],
            flows: OdTable {
                columns: vec!["S000".into()],
                flows: vec![],
            },
        }
    }

    pub(crate) fn run() -> ModelRun {
        // Zones: 1 -> bg 500070001001, 2 -> 500070001002, 3 -> 500070002001.
        let hh = table("households", "household_id", &[1, 2, 3, 4], vec![]);
        let persons = table(
            "persons",
            "person_id",
            &[1, 2, 3, 4, 5],
            vec![
                ("household_id", i(&[1, 2, 3, 4, 4])),
                ("home_zone_id", i(&[1, 2, 1, 3, 3])),
                ("workplace_zone_id", i(&[1, 1, 3, 3, -1])),
            ],
        );
        ModelRun {
            households: hh,
            persons,
            tours: table("tours", "tour_id", &[], vec![]),
            trips: table("trips", "trip_id", &[], vec![]),
        }
    }

    pub(crate) fn xwalk() -> ZoneCrosswalk {
        ZoneCrosswalk::new([
            (1, "500070001001".to_string()),
            (2, "500070001002".to_string()),
            (3, "500070002001".to_string()),
        ])
        .unwrap()
    }

    #[test]
    fn external_counts() {
        let e = external_flows(&region(), &lodes(), Some(&outbound())).unwrap();
        assert_eq!(e.resident_jobs_rac, 103);
        assert_eq!(e.home_in_work_in, 70);
        assert_eq!(e.home_in_work_out_same_states, 18);
        // New Hampshire's 2024 file gives 9; Michigan's 2021 file gives 1,
        // which the 2024 residence total does not include.
        assert_eq!(e.home_in_work_other_states, Some(9));
        assert_eq!(e.home_in_work_other_states_earlier, Some(1));
        assert_eq!(e.jobs_in_region_wac, 101);
        assert_eq!(e.work_in_home_out_same_states, 19);
        assert_eq!(e.work_in_home_other_states, 12);
        assert_eq!(
            e.home_in_work_in + e.work_in_home_out_same_states + e.work_in_home_other_states,
            101
        );
        let none = external_flows(&region(), &lodes(), None).unwrap();
        assert_eq!(none.home_in_work_other_states, None);
        assert_eq!(none.home_in_work_other_states_earlier, None);
    }

    #[test]
    fn inconsistent_flow_inputs_cannot_produce_a_commute_comparison() {
        let mut o = outbound();
        let check = |l: &LodesRegion, o: &LodesOutbound| {
            home_to_work_flows(&run(), &xwalk(), &region(), l, Some(o), &Districts::Tract)
        };
        o.job_type = JobType::JT01;
        let err = check(&lodes(), &o).unwrap_err().to_string();
        assert!(err.contains("JT01") && err.contains("JT00"), "{err}");
        o.job_type = JobType::JT00;
        o.year = 2023;
        let err = check(&lodes(), &o).unwrap_err().to_string();
        assert!(err.contains("2024") && err.contains("2023"), "{err}");
        o.year = 2024;
        o.states[0].year = Some(2025);
        assert!(
            check(&lodes(), &o)
                .unwrap_err()
                .to_string()
                .contains("newer")
        );
        let mut l = lodes();
        let mut other = l.states[0].clone();
        other.state = StateFips::new("33").unwrap();
        other.year -= 1;
        l.states.push(other);
        let source = &lodes_sources(&l, None)[0];
        for err in [
            check(&l, &outbound()).unwrap_err(),
            commute_distance(
                &run(),
                &xwalk(),
                &BTreeMap::new(),
                source,
                &region(),
                &l,
                None,
            )
            .unwrap_err(),
        ] {
            assert!(err.to_string().contains("study years"), "{err}");
        }
        l.states.pop();
        l.states[0].od.columns.clear();
        assert!(
            check(&l, &outbound())
                .unwrap_err()
                .to_string()
                .contains("S000")
        );
        let mut l = lodes();
        l.states[0].rac_blocks.columns.clear();
        assert!(
            check(&l, &outbound())
                .unwrap_err()
                .to_string()
                .contains("C000")
        );
    }

    #[test]
    fn flows_by_tract() {
        let c = home_to_work_flows(
            &run(),
            &xwalk(),
            &region(),
            &lodes(),
            Some(&outbound()),
            &Districts::Tract,
        )
        .unwrap();
        assert!(c.sources.iter().all(|s| s.dataset.contains("JT00")));
        assert!(c.summary.iter().any(|s| s.contains("boundary stations")));
        let x = c.table("external").unwrap();
        assert!(
            matches!(x.cell("jobs_held_other_states", "model_workers"), Some(Cell::Missing(reason)) if reason.contains("workplace table"))
        );
        // Finding 4: the Michigan 2021 job sits in its own row with no
        // share; the other rows and the gap use 2024 files only.
        assert_eq!(
            x.value("residents_work_other_states", "lodes_jobs"),
            Some(9.0)
        );
        assert!(
            (x.value("residents_work_other_states", "lodes_share")
                .unwrap()
                - 900.0 / 103.0)
                .abs()
                < 1e-12
        );
        assert_eq!(
            x.value("residents_work_other_states_earlier", "lodes_jobs"),
            Some(1.0)
        );
        assert!(matches!(
            x.cell("residents_work_other_states_earlier", "lodes_share"),
            Some(Cell::Missing(_))
        ));
        // 103 - (70 + 18 + 9) = 6.
        assert_eq!(x.value("residents_unaccounted", "lodes_jobs"), Some(6.0));
        let shares: f64 = [
            "residents_work_in",
            "residents_work_out_same_states",
            "residents_work_other_states",
            "residents_unaccounted",
        ]
        .iter()
        .map(|k| x.value(k, "lodes_share").unwrap())
        .sum();
        assert!((shares - 100.0).abs() < 1e-9, "shares sum to {shares}");
        assert!(
            c.summary
                .iter()
                .any(|s| s
                    .starts_with("27 of residents' jobs (26.2 percent) are outside the region")),
            "{:?}",
            c.summary
        );
        assert!(
            c.summary
                .iter()
                .any(|s| s.starts_with("Another 1 residents' jobs are in states whose newest LODES workplace data is older than 2024")),
            "{:?}",
            c.summary
        );
        assert_eq!(x.value("jobs_held_other_states", "lodes_jobs"), Some(12.0));
        assert_eq!(x.value("residents_all", "model_workers"), Some(4.0));
        let p = c.table("pairs").unwrap();
        // LODES in-region: 000100>000100 = 30 + 10 = 40, 000100>000200 = 10, 000200>000200 = 20.
        assert_eq!(p.value("50007000100>50007000100", "lodes_jobs"), Some(40.0));
        assert_eq!(p.value("50007000100>50007000200", "lodes_jobs"), Some(10.0));
        assert_eq!(
            p.value("50007000100>50007000100", "model_workers"),
            Some(2.0)
        );
        assert_eq!(
            p.value("50007000200>50007000200", "model_workers"),
            Some(1.0)
        );
        // Sorted by LODES count, largest first.
        assert_eq!(p.rows[0].key, "50007000100>50007000100");
        let m = c.table("measures").unwrap();
        // Intra-tract: LODES 60 of 70; model 3 of 4.
        assert!((m.value("intra_share", "lodes").unwrap() - 600.0 / 7.0).abs() < 1e-9);
        assert_eq!(m.value("intra_share", "model"), Some(75.0));
        // Shares in common: min(.5, 4/7) + min(.25, 1/7) + min(.25, 2/7) = .5 + 1/7 + .25.
        assert!((m.value("shares_in_common", "model").unwrap() - (0.75 + 1.0 / 7.0)).abs() < 1e-12);
        // Pearson r of the three pair shares, by hand: x = .5, .25, .25 and
        // y = 4/7, 1/7, 2/7 give 15 / sqrt(252).
        let r = m.value("pair_correlation", "model").unwrap();
        assert!((r - 15.0 / 252.0f64.sqrt()).abs() < 1e-12, "{r}");
        assert!(
            c.notes
                .iter()
                .any(|n| n.contains("\"all jobs\" includes second jobs"))
        );
        assert!(c.notes.iter().any(|n| n.contains("MI (2021)")));
        assert!(c.notes.iter().any(|n| n.contains("for PR")));
        assert!(c.summary.iter().any(|s| s.contains("31 of the 101 jobs")));
    }

    #[test]
    fn a_worker_with_an_unknown_household_is_an_error_and_the_job_type_note_follows_the_data() {
        let mut r = run();
        r.persons.set("household_id", i(&[1, 2, 3, 4, 9])).unwrap();
        // Person 5 is not a worker (workplace -1), so household 9 is never looked up.
        assert!(
            home_to_work_flows(&r, &xwalk(), &region(), &lodes(), None, &Districts::Tract).is_ok()
        );
        r.persons.set("household_id", i(&[1, 2, 3, 9, 4])).unwrap();
        let e = home_to_work_flows(&r, &xwalk(), &region(), &lodes(), None, &Districts::Tract)
            .unwrap_err();
        assert!(e.to_string().contains("person 4 names household 9"), "{e}");
        let mut l = lodes();
        l.states[0].job_type = JobType::JT01;
        let c =
            home_to_work_flows(&run(), &xwalk(), &region(), &l, None, &Districts::Tract).unwrap();
        assert!(c.notes.iter().any(|n| n.contains("primary jobs (JT01)")));
        assert!(!c.notes.iter().any(|n| n.contains("includes second jobs")));
    }

    #[test]
    fn distance_bands_are_straight_line() {
        let mut pts = BTreeMap::new();
        pts.insert(
            "500070001001".to_string(),
            LonLat {
                lon: -73.2,
                lat: 44.4,
            },
        );
        pts.insert(
            "500070001002".to_string(),
            LonLat {
                lon: -73.2,
                lat: 44.43,
            },
        );
        pts.insert(
            "500070002001".to_string(),
            LonLat {
                lon: -73.2,
                lat: 44.5,
            },
        );
        let m = ZoneMatrix::new(
            vec![1, 2, 3],
            vec![1.0; 9],
            vec![0.5, 3.0, 9.0, 3.0, 0.5, 8.0, 9.0, 8.0, 0.5],
            "t",
        )
        .unwrap();
        let src = SourceNote {
            dataset: "Test points".into(),
            publisher: "test".into(),
            vintage: "2026".into(),
            detail: "d".into(),
        };
        let c =
            commute_distance(&run(), &xwalk(), &pts, &src, &region(), &lodes(), Some(&m)).unwrap();
        assert!(c.sources.iter().any(|s| s == &src));
        assert!(
            c.notes
                .iter()
                .any(|n| n.contains("not to be interpreted as absolute standards"))
        );
        let t = c.table("bands").unwrap();
        // 0.03 degrees of latitude is about 2.07 miles; 0.1 degrees about 6.9.
        assert_eq!(t.value("0", "model_workers"), Some(2.0));
        assert_eq!(t.value("2", "model_workers"), Some(1.0));
        assert_eq!(t.value("5", "model_workers"), Some(1.0));
        assert_eq!(t.value("0", "lodes_jobs"), Some(50.0));
        assert_eq!(t.value("2", "lodes_jobs"), Some(10.0));
        assert_eq!(t.value("5", "lodes_jobs"), Some(10.0));
        let s = c.table("measures").unwrap();
        // Network distance: persons 1 (1->1 .5), 2 (2->1 3), 3 (1->3 9), 4 (3->3 .5).
        assert_eq!(s.value("mean_network", "model"), Some(13.0 / 4.0));
        // Model and LODES have the same band shares at 0 (.5 vs 50/70)?
        // Shares by band: model .5, .25, .25; LODES 5/7, 1/7, 1/7. The sum of
        // the smaller is 11/14 and of the larger 17/14.
        let cr = s.value("coincidence_ratio", "model").unwrap();
        assert!((cr - 11.0 / 17.0).abs() < 1e-12, "{cr}");
        let d1 = straight_miles(pts["500070001002"], pts["500070001001"]);
        let d2 = straight_miles(pts["500070001001"], pts["500070002001"]);
        assert!((s.value("mean_straight", "model").unwrap() - (d1 + d2) / 4.0).abs() < 1e-12);
        assert!((s.value("mean_straight", "lodes").unwrap() - (d1 + d2) / 7.0).abs() < 1e-12);
        assert!((straight_miles(pts["500070001001"], pts["500070002001"]) - 6.9).abs() < 0.05);
    }
}
