//! Stages 2 to 6: zones, the synthetic population, the land-use table, the
//! networks, and zone connectors, with the checks at each seam between
//! builders.
//!
//! Seams settled here, each in general code:
//!
//! - **Zones.** The population builder synthesizes exactly the zones the
//!   zone builder kept (water-only block groups dropped), in the same order,
//!   and the land-use stage checks that it rebuilt the same zones. Any ACS
//!   households in a dropped block group are counted in a notice.
//! - **Totals.** `TOTHH`, `TOTPOP`, and `AGE0519` come from the synthetic
//!   population, zone by zone.
//! - **Area types.** Each road link takes the FHWA area type of the zone it
//!   lies in, mapped from the zone's MTC area type.
//! - **Commuting across the region's edge.** LODES flows count residents who
//!   work outside the region and workers who live outside it; the connect
//!   stage turns them into commuting trips to external stations
//!   ([`crate::external`]).
//! - **Reachability.** Every zone must reach every other by car; a run stops
//!   if not, because the donor model has no "no car path" case.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_data::YearChoice;
use tm_data::geo::RegionShape;
use tm_data::lodes::{LodesOptions, OdPart};
use tm_data::osm::OsmOptions;
use tm_data::schools::SchoolOptions;
use tm_data::tiger::TigerLayer;
use tm_roadnet::{
    AreaType, AreaTypeZone, ConnectorOptions, Mode, Polygon, RoadNetwork, ZoneInput, ZoneModel,
};
use tm_synth::{PrepareOptions, SynthOptions, Synthesis};
use tm_zones::build::{BuildOptions, RegionBuild, build_region, fetch_zone_system};
use tm_zones::geojson::{GeoJsonOptions, centroids_geojson, zones_geojson};
use tm_zones::{JobsByBlock, LandUseTable, PopulationTotals, ZoneSystem};

use crate::context::{RunContext, read_json, write_file, write_json};
use crate::notice::{from_road, from_zone};
use crate::tables::add_constant_columns;
use crate::{MODEL_STATUS, Result, RunError, Stage};

/// What the stages build, held in memory for the stages after them.
#[derive(Default)]
pub struct RegionState {
    pub region: Option<tm_data::Region>,
    pub zones: Option<ZoneSystem>,
    pub jobs: Option<JobsByBlock>,
    pub population: Option<PopulationSummary>,
    pub land_use: Option<LandUseTable>,
    pub region_facts: Option<RegionFacts>,
    pub network: Option<RoadNetwork>,
    pub zone_model: Option<ZoneModel>,
    pub skims: Option<crate::skims::SkimSet>,
    /// External and truck travel set up in the connect stage (see
    /// [`crate::external`]), and the zone model with the external stations.
    pub external: Option<crate::external::ExternalSetup>,
    pub station_model: Option<ZoneModel>,
    pub feedback: Option<crate::feedback::FeedbackResult>,
    /// Students recoded as non-students before the first iteration
    /// (segment, persons); see [`crate::seams`].
    pub students_recoded: Vec<(String, usize)>,
    pub results_hash: Option<String>,
}

impl RegionState {
    pub fn region(&self) -> &tm_data::Region {
        self.region
            .as_ref()
            .expect("the fetch stage sets the region")
    }
    pub fn zones(&self) -> &ZoneSystem {
        self.zones.as_ref().expect("the zone stage ran")
    }
    pub fn land_use(&self) -> &LandUseTable {
        self.land_use.as_ref().expect("the land-use stage ran")
    }
    pub fn network(&self) -> &RoadNetwork {
        self.network.as_ref().expect("the network stage ran")
    }
    pub fn zone_model(&self) -> &ZoneModel {
        self.zone_model.as_ref().expect("the connect stage ran")
    }
}

#[derive(Serialize, Deserialize)]
struct ZonesState {
    zones: ZoneSystem,
    jobs: JobsByBlock,
}

fn stage_err(stage: Stage) -> impl Fn(String) -> RunError {
    move |m| RunError::stage(stage, m)
}

fn data_err<E: std::fmt::Display>(stage: Stage, what: &'static str) -> impl Fn(E) -> RunError {
    move |e| RunError::stage(stage, format!("{what}: {e}"))
}

pub fn zones_stage(ctx: &mut RunContext<'_>, st: &mut RegionState, resumed: bool) -> Result<()> {
    let file = ctx.state_path("zones.json");
    if resumed {
        let z: ZonesState = read_json(&file)?;
        st.zones = Some(z.zones);
        st.jobs = Some(z.jobs);
        return Ok(());
    }
    let stage = Stage::BuildZones;
    let mut s = ctx.session(false)?;
    let region = st.region().clone();
    let (zs, jobs) = fetch_zone_system(
        &mut s,
        &region,
        YearChoice::Latest,
        LodesOptions::employment(),
    )
    .map_err(data_err(stage, "building zones"))?;
    ctx.take_ledger(&mut s);
    for n in &zs.notices {
        ctx.notice(from_zone(stage.id(), n));
    }
    ctx.info(
        "zones",
        format!(
            "{} zones, one per 2020 census block group with land (TIGER/Line {} boundaries); {} water-only block groups dropped.",
            zs.len(),
            zs.boundary_year,
            zs.dropped.len()
        ),
    );
    ctx.step(format!("{} zones", zs.len()), 1, 1);
    write_json(
        &file,
        &ZonesState {
            zones: zs.clone(),
            jobs: jobs.clone(),
        },
    )?;
    st.zones = Some(zs);
    st.jobs = Some(jobs);
    Ok(())
}

/// What the run keeps from the population builder.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PopulationSummary {
    pub households: usize,
    pub persons: usize,
    /// Model households that are one person in noninstitutional group
    /// quarters.
    pub group_quarters_units: usize,
    pub acs_year: u16,
    /// Per-zone totals, zone ID to totals, for the land-use table.
    pub zone_totals: BTreeMap<u32, PopulationTotals>,
    /// Household IDs in file order (for sampling).
    pub household_ids: Vec<u64>,
    /// Employed persons by home zone.
    pub workers: u64,
    pub fit_text: String,
}

pub fn population_stage(
    ctx: &mut RunContext<'_>,
    st: &mut RegionState,
    resumed: bool,
) -> Result<()> {
    let file = ctx.state_path("population.json");
    if resumed {
        st.population = Some(read_json(&file)?);
        return Ok(());
    }
    let stage = Stage::SynthesizePopulation;
    let mut s = ctx.session(false)?;
    let region = st.region().clone();
    let geoids: Vec<String> = st.zones().zones.iter().map(|z| z.geoid.clone()).collect();
    ctx.step("balancing to ACS controls and drawing households", 0, 1);
    let synth_opts = SynthOptions {
        seed: ctx.opts.seed,
        ..SynthOptions::default()
    };
    let (prep, syn): (tm_synth::Prepared, Synthesis) = tm_synth::run(
        &mut s,
        &region,
        &geoids,
        &PrepareOptions::default(),
        &synth_opts,
    )
    .map_err(data_err(stage, "synthesizing the population"))?;
    ctx.take_ledger(&mut s);
    for n in &syn.notices {
        ctx.notice(crate::notice::from_data(stage.id(), n));
    }
    // Seam: the population's zones are the zone system's, in order.
    if syn.zone_totals.len() != geoids.len()
        || syn
            .zone_totals
            .iter()
            .zip(&geoids)
            .any(|(t, g)| &t.geoid != g)
    {
        return Err(RunError::stage(
            stage,
            "the synthetic population's zones differ from the zone system's",
        ));
    }
    let mut totals = BTreeMap::new();
    for (i, t) in syn.zone_totals.iter().enumerate() {
        totals.insert(
            st.zones().zones[i].zone_id,
            PopulationTotals {
                households: t.households as i64,
                persons: t.persons as i64,
                persons_5_19: t.age_5_19 as i64,
            },
        );
    }
    // inputs/households.csv and persons.csv, as the engine reads them, with
    // the run's sample rate (1: every household) and the status label.
    let mut hh = Vec::new();
    tm_synth::output::write_households(&syn, tm_synth::CsvOptions::default(), &mut hh)
        .map_err(data_err(stage, "writing households"))?;
    let hh = add_constant_columns(&hh, &[("sample_rate", "1"), ("model_status", MODEL_STATUS)])
        .map_err(stage_err(stage))?;
    write_file(&ctx.paths.inputs.join("households.csv"), hh)?;
    let mut pp = Vec::new();
    tm_synth::output::write_persons(&syn, &mut pp).map_err(data_err(stage, "writing persons"))?;
    let pp =
        add_constant_columns(&pp, &[("model_status", MODEL_STATUS)]).map_err(stage_err(stage))?;
    write_file(&ctx.paths.inputs.join("persons.csv"), pp)?;
    let mut zt = Vec::new();
    tm_synth::output::write_zone_totals(&syn.zone_totals, tm_synth::CsvOptions::default(), &mut zt)
        .map_err(data_err(stage, "writing zone totals"))?;
    let zt =
        add_constant_columns(&zt, &[("model_status", MODEL_STATUS)]).map_err(stage_err(stage))?;
    write_file(&ctx.paths.inputs.join("population_zone_totals.csv"), zt)?;
    let fit = add_constant_columns(
        syn.fit.to_csv().as_bytes(),
        &[("model_status", MODEL_STATUS)],
    )
    .map_err(stage_err(stage))?;
    write_file(&ctx.paths.inputs.join("population_fit.csv"), fit)?;

    let gq = syn.households.iter().filter(|h| h.gqtype > 0).count();
    let workers: u64 = syn.zone_totals.iter().map(|t| t.employed).sum();
    ctx.info(
        "population",
        format!(
            "{} model households ({} of them one person in noninstitutional group quarters) and {} persons, balanced to {}-{} ACS 5-year controls and drawn from {}-{} PUMS records with seed {}.",
            syn.households.len(),
            gq,
            syn.persons.len(),
            prep.acs_year - 4,
            prep.acs_year,
            prep.acs_year - 4,
            prep.acs_year,
            ctx.opts.seed
        ),
    );
    let summary = PopulationSummary {
        households: syn.households.len(),
        persons: syn.persons.len(),
        group_quarters_units: gq,
        acs_year: prep.acs_year,
        zone_totals: totals,
        household_ids: syn.households.iter().map(|h| h.hhid).collect(),
        workers,
        fit_text: syn.fit.to_text(),
    };
    write_json(&file, &summary)?;
    st.population = Some(summary);
    Ok(())
}

/// Facts about the region the run reports beside its results.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RegionFacts {
    /// ACS households in block groups dropped as water-only.
    pub households_in_dropped_zones: i64,
    pub zones_without_households: usize,
    pub zones_without_jobs: usize,
    pub jobs: i64,
    pub high_school_enrollment: f64,
    pub college_enrollment: f64,
    pub commute: Option<Commute>,
}

/// LODES home-to-work flows across the region's edge.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Commute {
    pub lodes_year: String,
    #[serde(default)]
    pub job_type: Option<tm_data::lodes::JobType>,
    /// Primary jobs held by people who live and work in the region.
    pub live_and_work_inside: i64,
    /// Region residents whose job is in the same state but outside the region.
    pub live_inside_work_outside_same_state: i64,
    /// Residents who work outside the region in another study state.
    #[serde(default)]
    pub live_inside_work_outside_other_study_state: i64,
    /// Jobs in the region held by people who live outside it (any state).
    pub work_inside_live_outside: i64,
    /// States whose files were read.
    pub states: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct LandUseState {
    land_use: LandUseTable,
    facts: RegionFacts,
}

/// The FHWA area type a zone gives the road links inside it, for the
/// default speed and capacity tables. MTC area types 0 (regional core) and 1
/// (central business district) map to CBD, and 2 (urban business) and 3
/// (urban) to urban. Every other zone is suburban when at least half of its
/// 2020 population lives in Census urban blocks
/// (`Zone::urban_population_share`), and rural otherwise.
///
/// The model's own suburban and rural types (4 and 5) are not used here:
/// they come from density per developed acre, and the developed-acres
/// estimate runs high (decision 70), which coded town neighborhoods of 500
/// to 5,000 residents and jobs per square mile as rural and gave their
/// streets rural speeds and capacities.
pub fn link_area_type(mtc_area_type: u8, urban_population_share: f64) -> AreaType {
    match mtc_area_type {
        0 | 1 => AreaType::Cbd,
        2 | 3 => AreaType::Urban,
        _ if urban_population_share >= 0.5 => AreaType::Suburban,
        _ => AreaType::Rural,
    }
}

pub fn land_use_stage(ctx: &mut RunContext<'_>, st: &mut RegionState, resumed: bool) -> Result<()> {
    let file = ctx.state_path("land_use.json");
    if resumed {
        let l: LandUseState = read_json(&file)?;
        st.land_use = Some(l.land_use);
        st.region_facts = Some(l.facts);
        return Ok(());
    }
    let stage = Stage::BuildLandUse;
    let mut s = ctx.session(false)?;
    let region = st.region().clone();
    let pop = st
        .population
        .as_ref()
        .expect("the population stage ran")
        .zone_totals
        .clone();
    let opts = BuildOptions {
        lodes: LodesOptions::employment(),
        population: Some(pop),
        schools: SchoolOptions {
            accept_nces_data_usage_agreement: ctx.opts.accept_nces_data_usage_agreement,
            ..SchoolOptions::default()
        },
        ..BuildOptions::default()
    };
    let b: RegionBuild = build_region(&mut s, &region, &opts)
        .map_err(data_err(stage, "building the land-use table"))?;
    // Seam: the land-use builder's zones are the ones the population used.
    if b.zones != *st.zones() {
        return Err(RunError::stage(
            stage,
            "the land-use builder produced a different zone system than the zone stage; the cache changed between stages",
        ));
    }
    for n in &b.notices {
        ctx.notice(from_zone(stage.id(), n));
    }
    let lu = b.land_use.clone();

    // Files.
    let text = tm_zones::output::land_use_csv(&lu);
    write_file(&ctx.paths.state_path_land_use_base(), &text)?;
    let geo = GeoJsonOptions::default();
    let (gj, _) = zones_geojson(&b.zones, &geo);
    write_file(
        &ctx.paths.inputs.join("zones.geojson"),
        add_geojson_status(&gj),
    )?;
    write_file(
        &ctx.paths.inputs.join("zone_centroids.geojson"),
        add_geojson_status(&centroids_geojson(&b.zones, geo.decimals)),
    )?;
    let cw = add_constant_columns(
        b.zones.crosswalk_csv().as_bytes(),
        &[("model_status", MODEL_STATUS)],
    )
    .map_err(stage_err(stage))?;
    write_file(&ctx.paths.inputs.join("zone_crosswalk.csv"), cw)?;

    // Seams and facts.
    let mut facts = RegionFacts::default();
    if let Some(t) = b.acs.table("B11001")
        && let Some(c) = t.column("B11001_001")
    {
        for d in &b.zones.dropped {
            if let Some(r) = t
                .rows_at(tm_data::acs::AcsLevel::BlockGroup)
                .find(|r| r.geoid() == d.geoid)
            {
                facts.households_in_dropped_zones += r.estimates[c].as_int().unwrap_or(0);
            }
        }
    }
    if !b.zones.dropped.is_empty() {
        ctx.info(
            "zones-dropped",
            format!(
                "{} water-only block groups are not zones ({}); the ACS counts {} households in them, and the population has none there.",
                b.zones.dropped.len(),
                b.zones.dropped.iter().map(|d| d.geoid.as_str()).collect::<Vec<_>>().join(", "),
                facts.households_in_dropped_zones
            ),
        );
    }
    facts.zones_without_households = lu.rows.iter().filter(|r| r.TOTHH == 0).count();
    facts.zones_without_jobs = lu.rows.iter().filter(|r| r.TOTEMP == 0).count();
    facts.jobs = lu.rows.iter().map(|r| r.TOTEMP).sum();
    facts.high_school_enrollment = lu.rows.iter().map(|r| r.HSENROLL).sum();
    facts.college_enrollment = lu.rows.iter().map(|r| r.COLLFTE + r.COLLPTE).sum();
    if facts.zones_without_households > 0 || facts.zones_without_jobs > 0 {
        ctx.info(
            "zones-empty",
            format!(
                "{} zones have no households and {} have no LODES jobs. They stay in the model: a zone with no households sends no home-based travel, and a zone with no jobs or other size terms draws no destinations of that kind.",
                facts.zones_without_households, facts.zones_without_jobs
            ),
        );
    }
    if facts.high_school_enrollment <= 0.0 {
        ctx.warning(
            "students-high-school",
            "The region has no high school enrollment in the NCES data used, so high school students have no school in the region; their school is outside it, which the run does not model: its external travel covers commuters, through traffic, and trucks, not students. The feedback loop models them as non-students and reports how many there are.",
        );
    }
    if facts.college_enrollment <= 0.0 {
        ctx.warning(
            "students-college",
            "The region has no college enrollment in the IPEDS data used, so university students have no college in the region; their college is outside it, which the run does not model: its external travel covers commuters, through traffic, and trucks, not students. The feedback loop models them as non-students and reports how many there are.",
        );
    }

    // Commuting across the region's edge, from LODES flows.
    match s.commuting_lodes(&region) {
        Ok(l) => {
            let mut c = Commute {
                job_type: Some(l.job_type().map_err(data_err(stage, "reading commute job types"))?),
                lodes_year: l.years(),
                ..Commute::default()
            };
            for stt in &l.states {
                c.states.push(format!("{} {}", stt.state.name(), stt.year));
                let Some(i) = stt.od.column("S000") else { continue };
                for f in &stt.od.flows {
                    let h = region.contains_geoid(&f.h_geocode);
                    let w = region.contains_geoid(&f.w_geocode);
                    let v = f.values[i];
                    match (h, w) {
                        (true, true) => c.live_and_work_inside += v,
                        (true, false) if f.part == OdPart::Main => {
                            c.live_inside_work_outside_same_state += v
                        }
                        (true, false) => c.live_inside_work_outside_other_study_state += v,
                        (false, true) => c.work_inside_live_outside += v,
                        _ => {}
                    }
                }
            }
            ctx.info(
                "external-commuting",
                format!(
                    "Census LODES primary jobs (JT01) for {} include {} jobs with both home and work in the region, {} held by residents working elsewhere in their home state, {} held by residents working outside the region in another study state, and {} held by people living outside the region who work inside it. A separate step reads commutes to other states. Land use and freight use all workplace jobs (JT00), including second jobs.",
                    c.states.join(", "),
                    c.live_and_work_inside,
                    c.live_inside_work_outside_same_state,
                    c.live_inside_work_outside_other_study_state,
                    c.work_inside_live_outside
                ),
            );
            facts.commute = Some(c);
        }
        Err(e) => ctx.warning(
            "external-commuting",
            format!("LODES home-to-work flows could not be read ({e}), so commuting across the region's edge is not counted."),
        ),
    }
    ctx.take_ledger(&mut s);
    write_json(
        &file,
        &LandUseState {
            land_use: lu.clone(),
            facts: facts.clone(),
        },
    )?;
    st.land_use = Some(lu);
    st.region_facts = Some(facts);
    Ok(())
}

impl crate::context::RunPaths {
    /// The land-use table as the land-use stage built it, before the skims
    /// stage adds walk distance to transit.
    pub fn state_path_land_use_base(&self) -> std::path::PathBuf {
        self.work.join("state").join("land_use_base.csv")
    }
}

/// Adds `"model_status"` to a GeoJSON FeatureCollection's top level.
pub fn add_geojson_status(text: &str) -> String {
    match text.find('{') {
        Some(i) => format!(
            "{}{{\"model_status\":{},{}",
            &text[..i],
            serde_json::to_string(MODEL_STATUS).expect("string"),
            &text[i + 1..]
        ),
        None => text.to_string(),
    }
}

/// A zone's polygons as one even-odd polygon for the network builder.
fn zone_polygon(z: &tm_zones::Zone) -> Polygon {
    let mut rings = Vec::new();
    for p in &z.polygons {
        rings.push(p.exterior.clone());
        for h in &p.holes {
            rings.push(h.clone());
        }
    }
    Polygon::new(rings)
}

pub fn network_stage(ctx: &mut RunContext<'_>, st: &mut RegionState, resumed: bool) -> Result<()> {
    let file = ctx.state_path("network.json");
    let curves = if ctx.opts.mtc_volume_delay {
        tm_roadnet::VolumeDelayCurves::Mtc
    } else {
        tm_roadnet::VolumeDelayCurves::Bpr
    };
    if resumed && let Ok(mut n) = read_json::<RoadNetwork>(&file) {
        // A saved network takes the run's curves (the run key already
        // keeps a resumed run on the curves it began with).
        if n.options.volume_delay != curves {
            n.set_volume_delay_curves(curves);
        }
        st.network = Some(n);
        return Ok(());
    }
    let stage = Stage::BuildNetworks;
    let mut s = ctx.session(false)?;
    let region = st.region().clone();
    ctx.step("reading the OpenStreetMap region file", 0, 2);
    let osm = s
        .osm_network(&region, &OsmOptions::default())
        .map_err(data_err(stage, "reading OpenStreetMap"))?;
    let counties = s
        .tiger_boundaries(TigerLayer::County, &region, YearChoice::Latest)
        .map_err(data_err(stage, "reading county boundaries"))?;
    let shape =
        RegionShape::from_boundaries(&counties, 0.0).map_err(data_err(stage, "county outline"))?;
    ctx.take_ledger(&mut s);
    let lu = st.land_use();
    let area_types: Vec<AreaTypeZone> = st
        .zones()
        .zones
        .iter()
        .zip(&lu.rows)
        .map(|(z, r)| AreaTypeZone {
            polygon: zone_polygon(z),
            area_type: link_area_type(r.area_type, z.urban_population_share()),
            terrain: None,
        })
        .collect();
    let count = |t: AreaType| area_types.iter().filter(|a| a.area_type == t).count();
    ctx.info(
        "area-type",
        format!(
            "Each road link takes the area type of the zone that contains its midpoint, for the default speed and capacity tables. Zones the model types 0 (regional core) or 1 (central business district) are CBD, and 2 (urban business) or 3 (urban) are urban. Every other zone is suburban when at least half of its 2020 population lives in Census urban blocks, and rural otherwise. In this region: {} CBD, {} urban, {} suburban, and {} rural zones. The model's own suburban and rural types are not used for roads, because they come from density per developed acre and the developed-acres estimate runs high (see the land-use notices), which would give town streets rural speeds and capacities. A link outside every zone takes the type of the nearest zone. This rule is this program's judgment; MTC's and FHWA's area types are defined differently.",
            count(AreaType::Cbd),
            count(AreaType::Urban),
            count(AreaType::Suburban),
            count(AreaType::Rural)
        ),
    );
    ctx.step("building links, speeds, and capacities", 1, 2);
    let opts = tm_roadnet::BuildOptions {
        area_types,
        // Roads that leave the region keep their link across the county
        // line, where the external stations go (see crate::external).
        keep_boundary_crossings: true,
        // MTC's volume-delay curves, only with the run option (see
        // crate::options); the default leaves the network as before.
        volume_delay: curves,
        ..tm_roadnet::BuildOptions::default()
    };
    let net = tm_roadnet::build_network(&osm, Some(&shape), &opts);
    for n in &net.notices {
        let mut n = from_road(stage.id(), n);
        if n.topic == tm_roadnet::build::MTC_CURVES_TOPIC {
            // The network's notice, with its line-wrap spaces closed up,
            // then the planner's caution.
            n.message = format!(
                "{} {}",
                n.message.split_whitespace().collect::<Vec<_>>().join(" "),
                crate::options::MTC_CURVES_TEXT
            );
        }
        ctx.notice(n);
    }
    let cov = tm_roadnet::report::coverage(&net, true);
    write_file(
        &ctx.paths.inputs.join("network_coverage.txt"),
        format!(
            "{}\n{}",
            MODEL_STATUS,
            tm_roadnet::report::coverage_text(&cov)
        ),
    )?;
    let links = add_constant_columns(
        &crate::options::add_curve_columns(
            tm_roadnet::report::car_link_table_csv(&net).as_bytes(),
            &net,
        )
        .map_err(stage_err(stage))?,
        &[("model_status", MODEL_STATUS)],
    )
    .map_err(stage_err(stage))?;
    write_file(&ctx.paths.inputs.join("network_links.csv"), links)?;
    ctx.info(
        "network",
        format!(
            "Road network: {} car links and {} nodes; walk network {} links; bicycle network {} links (OpenStreetMap data as of {}). {}",
            net.car.links.len(),
            net.car.nodes.len(),
            net.walk.links.len(),
            net.bike.links.len(),
            net.osm_data_timestamp,
            net.osm_attribution
        ),
    );
    // Which OpenStreetMap data this was, for run.json: the extract's own
    // date and checksum, not when it was downloaded, and the same for each
    // neighboring extract the region file was read from (decision 147).
    if let Some((record, notice)) = osm_record(&ctx.ledger.records, &net.osm_data_timestamp) {
        ctx.info("osm-extract", notice);
        ctx.record_data("openstreetmap", record)?;
    }
    write_json(&file, &net)?;
    st.network = Some(net);
    Ok(())
}

/// The `openstreetmap` record of `run.json` and the planner's notice, from
/// the ledger's `osm-geofabrik-*` records taken once each by dataset ID, in
/// ledger order: the first is the region's own extract (its edits date is
/// the network's, `edits_up_to`), and the rest are the neighboring
/// extracts that roads in it cross into, listed under `neighbors` with each
/// one's own edits date. A region with no neighbor has no `neighbors` key,
/// so its record is what it was before neighbors were read. `None` when the
/// ledger names no extract.
pub fn osm_record(
    records: &[tm_data::provenance::ProvenanceRecord],
    edits_up_to: &str,
) -> Option<(serde_json::Value, String)> {
    let mut seen: Vec<&str> = Vec::new();
    let mut extracts: Vec<&tm_data::provenance::ProvenanceRecord> = Vec::new();
    for r in records {
        if r.dataset_id.starts_with("osm-geofabrik-") && !seen.contains(&r.dataset_id.as_str()) {
            seen.push(&r.dataset_id);
            extracts.push(r);
        }
    }
    let (own, neighbors) = extracts.split_first()?;
    let mut record = serde_json::json!({
        "extract": own.dataset_id,
        "title": own.title,
        "edits_up_to": edits_up_to,
        "sha256": own.sha256,
        "source_url": own.source_url,
    });
    let mut notice = format!(
        "Roads come from the OpenStreetMap extract \"{}\", with edits up to {} (SHA-256 {}).",
        own.title, edits_up_to, own.sha256
    );
    if !neighbors.is_empty() {
        record["neighbors"] = serde_json::Value::Array(
            neighbors
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "extract": r.dataset_id,
                        "title": r.title,
                        "edits_up_to": r.vintage,
                        "sha256": r.sha256,
                        "source_url": r.source_url,
                    })
                })
                .collect(),
        );
        let list: Vec<String> = neighbors
            .iter()
            .map(|r| {
                format!(
                    "\"{}\", with edits up to {} (SHA-256 {})",
                    r.title, r.vintage, r.sha256
                )
            })
            .collect();
        notice.push_str(&format!(
            " The study counties and their surrounding roads also use the neighboring extract{} {}. When a road appears more than once, the model uses the first copy in the order listed.",
            if neighbors.len() == 1 { "" } else { "s" },
            list.join(", ")
        ));
    }
    // Without a neighbor the notice is word for word what it was before
    // neighbors were read.
    notice.push_str(if neighbors.is_empty() {
        " A data cache keeps the extract it first downloads, so every run on one cache reads the same roads. A new cache downloads that day's extract, and its roads can differ wherever mappers edited in between. run.json records the extract's date and checksum, so two runs can be told apart; keep the cache to repeat a run exactly."
    } else {
        " A data cache keeps the extracts it first downloads, so every run on one cache reads the same roads. A new cache downloads that day's extracts, and its roads can differ wherever mappers edited in between. run.json records each extract's date and checksum, so two runs can be told apart; keep the cache to repeat a run exactly."
    });
    Some((record, notice))
}

/// Zones the car network cannot reach (their nearest usable road is beyond
/// the connector limit), each with its distance, for the message that stops
/// the run. Zones cut off only from the walk or bicycle network are not
/// listed: their pairs use the car distance.
pub fn zones_cut_off_from_roads(issues: &[tm_roadnet::ConnectorIssue]) -> Vec<String> {
    issues
        .iter()
        .filter(|i| i.mode == Mode::Car && i.over_limit)
        .map(|i| {
            format!(
                "zone {} ({:.1} miles to the nearest road it could use)",
                i.zone_id, i.length_mi
            )
        })
        .collect()
}

/// Connector settings: up to four per zone, at any size (see the notice in
/// [`connect_stage`]).
pub const CONNECTORS: ConnectorOptions = ConnectorOptions {
    two_connectors_from_km2: 0.0,
    four_connectors_from_km2: 0.0,
};

/// The zones as the connector builder reads them: ID, centroid, polygon.
pub fn zone_inputs(zones: &ZoneSystem) -> Vec<ZoneInput> {
    zones
        .zones
        .iter()
        .map(|z| ZoneInput {
            id: z.zone_id as i64,
            centroid: z.centroid,
            polygon: Some(zone_polygon(z)),
        })
        .collect()
}

/// The zone system a finished zones stage saved (`work/state/zones.json`).
pub fn read_saved_zones(path: &std::path::Path) -> Result<ZoneSystem> {
    Ok(read_json::<ZonesState>(path)?.zones)
}

pub fn connect_stage(ctx: &mut RunContext<'_>, st: &mut RegionState, resumed: bool) -> Result<()> {
    let stage = Stage::ConnectZones;
    // The connected graphs are rebuilt from the saved network on resume:
    // the build is deterministic and takes seconds.
    let zm = tm_roadnet::connect_zones(st.network(), &zone_inputs(st.zones()), &CONNECTORS)
        .map_err(data_err(stage, "connecting zones"))?;
    // Seam: a zone the car network cannot reach has no trips the model can
    // route, and the donor model has no "no car path" case. Stop here, with
    // the zones named, before any skim or demand step runs.
    let cut_off = zones_cut_off_from_roads(&zm.connector_issues);
    if !cut_off.is_empty() {
        return Err(RunError::stage(
            stage,
            format!(
                "{} zone(s) cannot be connected to the car network: {}. The nearest usable road is more than {} miles from the zone's center, so the OpenStreetMap extract has no road network there (an island, a block group that is all water or wilderness, or a gap in the extract). Check the zone in inputs/zones.geojson; the run cannot model travel to or from it.",
                cut_off.len(),
                cut_off.join(", "),
                tm_roadnet::zones::MAX_CONNECTOR_MILES
            ),
        ));
    }
    if !resumed {
        for mode in Mode::ALL {
            let issues: Vec<&tm_roadnet::ConnectorIssue> = zm
                .connector_issues
                .iter()
                .filter(|i| i.mode == mode)
                .collect();
            if issues.is_empty() {
                continue;
            }
            let list = |over: bool| -> Vec<String> {
                issues
                    .iter()
                    .filter(|i| i.over_limit == over)
                    .map(|i| format!("{} ({:.2} miles)", i.zone_id, i.length_mi))
                    .collect()
            };
            let (outside, far) = (list(false), list(true));
            if !outside.is_empty() {
                ctx.warning(
                    "connector-issues",
                    format!(
                        "{} zone(s) have no usable {} network node inside their boundary and connect to the nearest one outside it, by zone and connector length: {}. Their {} trips start and end on a neighbor's streets.",
                        outside.len(),
                        mode.label(),
                        outside.join(", "),
                        mode.label()
                    ),
                );
            }
            if !far.is_empty() {
                ctx.warning(
                    "connector-issues",
                    format!(
                        "{} zone(s) are more than {} miles from the {} network, by zone and distance: {}. Zone pairs with no {} path use the car distance (see the skims stage).",
                        far.len(),
                        tm_roadnet::zones::MAX_CONNECTOR_MILES,
                        mode.label(),
                        far.join(", "),
                        mode.label()
                    ),
                );
            }
        }
        ctx.info(
            "connectors-per-zone",
            "Every zone gets up to four car, walk, and bicycle connectors, to the nearest eligible node inside the zone in each quarter around its centroid, whatever its size. The network builder's default gives zones under 2 square kilometers one connector, which loads a zone's whole demand onto one street; for a small zone with a large campus, hospital, or job center, that one street runs several times over capacity, and the volume-delay curve then makes it very slow. The run spreads every zone's loading instead. This is this program's judgment, not a published rule.",
        );
        for n in &zm.notices {
            ctx.notice(from_road(stage.id(), n));
        }
        let reach = zm
            .reachability()
            .map_err(data_err(stage, "checking reachability"))?;
        for r in &reach {
            let text = format!(
                "{}: {} of {} ordered zone pairs connected ({:.2} percent).",
                r.mode.label(),
                r.reachable_pairs,
                r.pairs,
                100.0 * r.share()
            );
            if r.reachable_pairs == r.pairs {
                ctx.info("reachability", text);
            } else if r.mode == Mode::Car {
                return Err(RunError::stage(
                    stage,
                    format!(
                        "{text} The donor model needs a car path between every pair of zones; zones with gaps: {:?}",
                        r.zones_with_gaps
                    ),
                ));
            } else {
                ctx.warning(
                    "reachability",
                    format!(
                        "{text} Pairs with no path use the car distance (see the skims stage)."
                    ),
                );
            }
        }
        let mut conn = String::from(
            "mode,zone_id,node_id,length_mi,time_min,speed_mph,outside_zone,model_status\n",
        );
        for c in &zm.connectors {
            conn.push_str(&format!(
                "{},{},{},{},{},{},{},{}\n",
                c.mode.label(),
                c.zone_id,
                c.node_id,
                c.length_mi,
                c.time_min.map(|x| x.to_string()).unwrap_or_default(),
                c.speed_mph.map(|x| x.to_string()).unwrap_or_default(),
                c.outside_zone,
                MODEL_STATUS
            ));
        }
        write_file(&ctx.paths.inputs.join("zone_connectors.csv"), conn)?;
    }
    st.zone_model = Some(zm);
    // External stations, their volumes, commuting across the edge, through
    // trips, and truck generation, once; a resumed run reads them back.
    let file = ctx.state_path("external.json");
    let (setup, xm) = if resumed && file.is_file() {
        let s: crate::external::ExternalSetup = read_json(&file)?;
        let xm = crate::external::setup::station_model(st, &s)?;
        (s, xm)
    } else {
        let (s, xm) = crate::external::setup::build(ctx, st)?;
        write_json(&file, &s)?;
        write_file(
            &ctx.paths.inputs.join("external_stations.csv"),
            crate::external::stations_csv(&s, MODEL_STATUS),
        )?;
        (s, xm)
    };
    st.external = Some(setup);
    st.station_model = Some(xm);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn area_types_map_to_the_fhwa_table() {
        // Types 0 to 3 map by the model's own type, whatever the share.
        for share in [0.0, 1.0] {
            let got: Vec<AreaType> = (0..4).map(|t| link_area_type(t, share)).collect();
            assert_eq!(
                got,
                vec![
                    AreaType::Cbd,
                    AreaType::Cbd,
                    AreaType::Urban,
                    AreaType::Urban
                ]
            );
        }
        // Types 4 and 5 follow the share of population in Census urban
        // blocks: a town neighborhood the density formula calls rural is
        // suburban, and a zone typed suburban with a rural population is
        // rural.
        assert_eq!(link_area_type(5, 0.9), AreaType::Suburban);
        assert_eq!(link_area_type(5, 0.5), AreaType::Suburban);
        assert_eq!(link_area_type(4, 0.49), AreaType::Rural);
        assert_eq!(link_area_type(5, 0.0), AreaType::Rural);
        assert_eq!(link_area_type(4, 1.0), AreaType::Suburban);
    }

    #[test]
    fn only_a_zone_cut_off_from_roads_stops_the_run() {
        let issue = |mode, zone_id, length_mi, over_limit| tm_roadnet::ConnectorIssue {
            mode,
            zone_id,
            length_mi,
            outside_zone: true,
            over_limit,
        };
        let issues = vec![
            // Connected outside its boundary, within the limit: a warning.
            issue(Mode::Car, 3, 1.2, false),
            // No walk network in reach: a warning, pairs use car distance.
            issue(Mode::Walk, 4, 9.0, true),
            // No road in reach: the run cannot model this zone.
            issue(Mode::Car, 7, 6.4, true),
        ];
        assert_eq!(
            zones_cut_off_from_roads(&issues),
            vec!["zone 7 (6.4 miles to the nearest road it could use)".to_string()]
        );
        assert!(zones_cut_off_from_roads(&issues[..2]).is_empty());
    }

    #[test]
    fn geojson_gets_the_status_label() {
        let s = add_geojson_status("{\"type\":\"FeatureCollection\",\"features\":[]}");
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["model_status"], MODEL_STATUS);
        assert_eq!(v["type"], "FeatureCollection");
    }

    fn ledger_record(id: &str, vintage: &str, sha: &str) -> tm_data::provenance::ProvenanceRecord {
        serde_json::from_value(serde_json::json!({
            "dataset_id": id,
            "title": format!("OpenStreetMap extract: {id} (Geofabrik)"),
            "publisher": "Geofabrik GmbH",
            "source_url": format!("https://download.geofabrik.de/{id}-latest.osm.pbf"),
            "vintage": vintage,
            "vintage_method": "header",
            "retrieved_utc": "2026-11-17T00:00:00Z",
            "size_bytes": 1,
            "sha256": sha,
            "license": "ODbL",
            "attribution": "OpenStreetMap contributors",
            "cache_path": "x",
            "cache_status": "reused",
        }))
        .unwrap()
    }

    /// Decision 147: every neighboring extract the region file was read
    /// from is named in run.json and in the notice, once each.
    #[test]
    fn run_json_names_each_neighboring_extract_once() {
        let ct = ledger_record("osm-geofabrik-us-connecticut", "2026-11-15T21:22:28Z", "aa");
        let ma = ledger_record(
            "osm-geofabrik-us-massachusetts",
            "2026-11-16T21:22:36Z",
            "bb",
        );
        let ri = ledger_record(
            "osm-geofabrik-us-rhode-island",
            "2026-11-16T21:22:36Z",
            "cc",
        );
        let region = ledger_record("osm-region", "2026-11-15T212228Z", "dd");
        let records = vec![
            ct.clone(),
            ma.clone(),
            ri.clone(),
            region,
            ma.clone(),
            ct.clone(),
        ];
        let (record, notice) = osm_record(&records, "2026-11-15T21:22:28Z").unwrap();
        assert_eq!(record["extract"], "osm-geofabrik-us-connecticut");
        assert_eq!(record["edits_up_to"], "2026-11-15T21:22:28Z");
        assert_eq!(record["sha256"], "aa");
        let n = record["neighbors"].as_array().unwrap();
        assert_eq!(n.len(), 2, "{n:?}");
        assert_eq!(n[0]["extract"], "osm-geofabrik-us-massachusetts");
        assert_eq!(n[0]["edits_up_to"], "2026-11-16T21:22:36Z");
        assert_eq!(n[0]["sha256"], "bb");
        assert_eq!(n[0]["title"], ma.title);
        assert_eq!(n[0]["source_url"], ma.source_url);
        assert_eq!(n[1]["extract"], "osm-geofabrik-us-rhode-island");
        assert!(notice.contains("neighboring extracts"), "{notice}");
        assert!(
            notice.contains(&ma.title) && notice.contains(&ri.title),
            "{notice}"
        );
        assert!(!notice.contains('\u{2014}'));
        // One extract: no neighbors key, and the notice as it was.
        let (alone, notice) =
            osm_record(std::slice::from_ref(&ct), "2026-11-15T21:22:28Z").unwrap();
        assert!(alone.get("neighbors").is_none());
        assert_eq!(
            alone.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["edits_up_to", "extract", "sha256", "source_url", "title"]
        );
        assert!(!notice.contains("neighboring"));
        assert!(notice.contains("A data cache keeps the extract it first downloads"));
        assert!(osm_record(&[], "x").is_none());
    }
}
