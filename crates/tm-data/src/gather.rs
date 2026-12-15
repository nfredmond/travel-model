//! Planning and fetching every dataset a region's model needs, for an app
//! screen or a command line.
//!
//! A [`GatherStep`] is one call into a source module (TIGER block groups,
//! one ACS table, LODES, OpenStreetMap, and so on). [`model_input_steps`]
//! lists them; a new source adds one entry there and appears on the app's
//! data screen with no interface change, because the screen shows the
//! provenance ledger and notices the steps produce.
//!
//! - [`plan`] runs every step in offline mode. Files already cached are
//!   read and recorded in the ledger; files that are not are collected from
//!   the `MissingFromCache` errors the sources raise. When the session is
//!   online, a missing directory listing or catalog (an `_index/` entry) is
//!   read and the step is run again. No data file is downloaded. Online,
//!   each file's size is then asked of its server with a one-byte range
//!   request.
//! - [`fetch_model`] downloads independent model inputs concurrently. Custom
//!   lists still run one step at a time through [`fetch`]. A
//!   cancelled or interrupted fetch keeps every finished file, and the
//!   sources that use resumable transfers (the OpenStreetMap extract)
//!   continue from the bytes already received.
//!
//! # What a plan can and cannot list
//!
//! A source stops at its first missing file, so a file that depends on an
//! earlier one is not in the source's own answer. A plan closes that gap in
//! three ways, and says so when it cannot:
//!
//! - A source whose files are per state or per county is run again for each
//!   state or county ([`Split`]), so every state's files are listed. A
//!   source that picks its files for the region as a whole (the
//!   OpenStreetMap extract) is not, because a county-by-county run would
//!   name files a download never fetches.
//! - A step can carry a planning helper ([`GatherStep::plan_more`]). The
//!   OpenStreetMap and transit steps need county polygons before they can
//!   name their files; until the TIGER/Line county file is downloaded the
//!   helper uses the 1:500,000 cartographic boundary outlines the region
//!   picker already cached, and the step's report says so.
//! - When later files still cannot be listed, the step's report carries
//!   `not_sized` text naming what follows, and the caller must present the
//!   total as "at least".
//!
//! Years shown by a plan come from directory listings in the cache, which
//! may be up to a day old (any age offline). A fetch re-reads a listing
//! older than the session's index age.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, OnceLock};

mod downloads;
pub use downloads::fetch_model;

use serde::{Deserialize, Serialize};

use crate::acs::{AcsOptions, MODEL_TABLES};
use crate::cache::NetworkMode;
use crate::cpi::BLS_CU_ALL_ITEMS_URL;
use crate::error::{DataError, MissingItem, Result};
use crate::fetch::{CancelFlag, Expect};
use crate::geo::RegionShape;
use crate::gtfs::GtfsOptions;
use crate::lodes::{Crosswalk, LodesOptions, LodesRegion, LodesState, LodesTable, OdTable};
use crate::osm::{GEOFABRIK_INDEX_URL, OsmOptions, choose_extracts, parse_geofabrik_index};
use crate::picker::CbScale;
use crate::provenance::Ledger;
use crate::region::{LonLat, Region};
use crate::schools::SchoolOptions;
use crate::session::DataSession;
use crate::tiger::{Boundaries, Feature, Ring, TIGER_COORDINATES, TigerLayer};
use crate::utc;
use crate::vintage::YearChoice;

/// One source call.
pub type StepFn = Box<dyn Fn(&mut DataSession, &Region) -> Result<()> + Send + Sync>;

/// A planning helper: lists files the step's own run cannot reach yet by
/// returning `MissingFromCache`, or returns `Ok` when it has nothing to add.
/// It must not download or write anything.
pub type PlanFn =
    Box<dyn Fn(&mut DataSession, &Region, &PlanContext<'_>) -> Result<()> + Send + Sync>;

/// What a planning helper is told.
pub struct PlanContext<'a> {
    /// True when the planner allows the network. The helper itself still
    /// runs against the cache.
    pub online: bool,
    /// County polygons from the cached 1:500,000 cartographic boundary
    /// file, given only when the step is waiting for the TIGER/Line county
    /// file and those outlines are in the cache.
    pub stand_in_counties: Option<&'a Boundaries>,
    /// The files the step's own run listed as missing.
    pub missing: &'a [MissingItem],
}

/// How a step's files divide among a region's counties.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    /// The files are national, or chosen for the region as a whole, or all
    /// reported at once. The step is run once.
    Whole,
    /// One set of files per state, and the source stops at the first state
    /// with a missing file. A plan runs it again for each state.
    ByState,
    /// One file (or one read) per county, and the source stops at the first
    /// county with a missing file. A plan runs it again for each county.
    ByCounty,
}

/// One step of gathering a region's data.
pub struct GatherStep {
    /// Stable identifier, for example `acs-b19001`.
    pub id: String,
    /// Plain-language title for a progress list.
    pub title: String,
    pub run: StepFn,
    pub split: Split,
    /// Lists files `run` cannot reach until an earlier file is downloaded.
    pub plan_more: Option<PlanFn>,
    /// What to tell the planner when later files cannot be listed yet:
    /// pairs of (cache dataset the step is waiting for, what follows it).
    pub later: Vec<(String, String)>,
    /// Something the planner should know before a download, for example
    /// that a first run is long.
    pub note: Option<String>,
}

impl GatherStep {
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        run: impl Fn(&mut DataSession, &Region) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            run: Box::new(run),
            split: Split::Whole,
            plan_more: None,
            later: Vec::new(),
            note: None,
        }
    }

    pub fn split(mut self, split: Split) -> Self {
        self.split = split;
        self
    }

    pub fn plan_more(
        mut self,
        f: impl Fn(&mut DataSession, &Region, &PlanContext<'_>) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.plan_more = Some(Box::new(f));
        self
    }

    /// When a file of `dataset` is missing and nothing else can list what
    /// comes after it, the step's report says `follows`.
    pub fn later(mut self, dataset: &str, follows: impl Into<String>) -> Self {
        self.later.push((dataset.to_string(), follows.into()));
        self
    }

    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

/// Choices that change which steps run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GatherOptions {
    /// The planner has been shown
    /// [`crate::schools::NCES_DATA_USAGE_AGREEMENT`] and agreed. Without it
    /// the Private School Survey step is left out.
    pub accept_nces_data_usage_agreement: bool,
}

/// Cache dataset of the national TIGER/Line county file.
const COUNTY_FILE_DATASET: &str = "tiger-county-us/";

const STAND_IN_NOTE: &str = "Listed from the 1:500,000 county outlines, because the county boundary file is \
     not downloaded yet. The download uses the full TIGER/Line boundaries, so its list can differ at the \
     edges of the region.";

const AFTER_COUNTIES_OSM: &str = "The OpenStreetMap extract is chosen from the county boundaries, so it is \
     listed after they are downloaded. State extracts run from about 45 MB to 1.3 GB.";
const AFTER_COUNTIES_GTFS: &str = "Transit feeds are matched to the county boundaries, so they are listed \
     after those are downloaded.";
const AFTER_COUNTIES_NTD: &str = "The National Transit Database files are listed after the county boundaries \
     are downloaded.";
const AFTER_SHELLS: &str = "After the table shells, the app reads this region's rows of the table with \
     range requests, usually well under 1 MB. If the server refuses range requests it downloads the whole \
     national file, 7 to 200 MB.";
const AFTER_MEMBERSHIP: &str = "After the membership file, the app downloads the public school locations \
     file (EDGE geocodes).";
const AFTER_LODES: &str = "The other states' files (about 50) are listed after this region's own LODES \
     files are downloaded.";
const OUTBOUND_NOTE: &str = "The first download reads one file for each other state, about 50 files, and \
     can take more than seven minutes.";

/// The ACS tract tables the reality check reads.
pub const REALITY_CHECK_TRACT_TABLES: [&str; 4] = ["B25044", "B08301", "B08303", "B08013"];

/// Every dataset the model builders and the reality check read today, in
/// the order a fetch runs them, without the Private School Survey (see
/// [`model_input_steps_with`]).
pub fn model_input_steps() -> Vec<GatherStep> {
    model_input_steps_with(&GatherOptions::default())
}

/// Every dataset the model builders and the reality check read today, in
/// the order a fetch runs them. Sources added later go here.
pub fn model_input_steps_with(opts: &GatherOptions) -> Vec<GatherStep> {
    inputs(opts, None, None)
}

/// A count from the block group boundaries already read during a data check.
/// A new check gets a new counter. Missing files leave the count unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZonePreview {
    pub year: u16,
    pub zones: usize,
}

impl ZonePreview {
    fn from_groups(region: &Region, groups: &Boundaries) -> Self {
        let zones = groups
            .features
            .iter()
            .filter(|f| {
                f.land_area_m2 > 0 && f.geoid.len() == 12 && region.contains_geoid(&f.geoid)
            })
            .count();
        Self {
            year: groups.year,
            zones,
        }
    }
}

/// Make a single data review with a zone count. The count is available
/// after the block group step succeeds, without a second boundary read.
pub fn review_input_steps(opts: &GatherOptions) -> (Vec<GatherStep>, Arc<OnceLock<ZonePreview>>) {
    let preview = Arc::new(OnceLock::new());
    (inputs(opts, None, Some(preview.clone())), preview)
}

// Only a full online fetch supplies a one-use boundary snapshot. It keeps
// the network worker from touching TIGER files being read by other steps.
fn inputs(
    opts: &GatherOptions,
    counties: Option<Arc<OnceLock<Boundaries>>>,
    preview: Option<Arc<OnceLock<ZonePreview>>>,
) -> Vec<GatherStep> {
    let save = counties.clone();
    let roads = counties.clone();
    // The region's LODES tables, kept so the outbound step does not read
    // the same files again in the same plan or fetch.
    let lodes_cell: Arc<Mutex<Option<(Region, LodesRegion)>>> = Arc::default();
    let mut v = vec![
        GatherStep::new(
            "tiger-county",
            "County boundaries (Census TIGER/Line)",
            move |s, r| {
                let boundaries = s.tiger_boundaries(TigerLayer::County, r, YearChoice::Latest)?;
                if let Some(cell) = &save {
                    let _ = cell.set(boundaries);
                }
                Ok(())
            },
        ),
        GatherStep::new(
            "tiger-tract",
            "Census tract boundaries (TIGER/Line)",
            |s, r| {
                s.tiger_boundaries(TigerLayer::Tract, r, YearChoice::Latest)
                    .map(|_| ())
            },
        ),
        GatherStep::new(
            "tiger-bg",
            "Block group boundaries, the default model zones (TIGER/Line)",
            move |s, r| {
                let bgs = s.tiger_boundaries(TigerLayer::BlockGroup, r, YearChoice::Latest)?;
                if let Some(cell) = &preview {
                    let _ = cell.set(ZonePreview::from_groups(r, &bgs));
                }
                Ok(())
            },
        ),
        GatherStep::new(
            "tiger-blocks",
            "2020 Census block population and housing (TIGER/Line)",
            |s, r| s.tiger_blocks(r, YearChoice::Latest).map(|_| ()),
        ),
    ];
    for t in MODEL_TABLES {
        v.push(
            GatherStep::new(
                format!("acs-{}", t.to_ascii_lowercase()),
                format!("American Community Survey 5-year table {t}"),
                move |s, r| s.acs_tables(r, &[t], AcsOptions::default()).map(|_| ()),
            )
            .split(Split::ByCounty)
            .later("acs5-table-shells/", AFTER_SHELLS),
        );
    }
    v.push(
        GatherStep::new(
            "acs-tracts",
            "American Community Survey 5-year tables B26001 and B08202 by census tract",
            |s, r| {
                s.acs_tract_tables(r, &["B26001", "B08202"], AcsOptions::default())
                    .map(|_| ())
            },
        )
        .split(Split::ByCounty)
        .later("acs5-table-shells/", AFTER_SHELLS),
    );
    v.push(
        GatherStep::new(
            "acs-tracts-check",
            "American Community Survey 5-year tables B25044, B08301, B08303, and B08013 by census tract \
             (work from home, commuting, optional adjustment and comparison)",
            |s, r| {
                s.acs_tract_tables(r, &REALITY_CHECK_TRACT_TABLES, AcsOptions::default())
                    .map(|_| ())
            },
        )
        .split(Split::ByCounty)
        .later("acs5-table-shells/", AFTER_SHELLS),
    );
    v.push(
        GatherStep::new(
            "pums",
            "ACS Public Use Microdata Sample (households and persons)",
            |s, r| s.pums(r, YearChoice::Latest).map(|_| ()),
        )
        .split(Split::ByState),
    );
    v.push(GatherStep::new(
        "puma",
        "Census tracts to PUMAs relationship (for the microdata sample)",
        |s, r| s.tract_puma(r).map(|_| ()),
    ));
    v.push(
        GatherStep::new(
            "pl94-group-quarters",
            "2020 Census group quarters population by block group (redistricting data, table P5)",
            |s, r| s.group_quarters_2020(r).map(|_| ()),
        )
        .split(Split::ByState),
    );
    v.push(
        GatherStep::new(
            "cpi-u",
            "Consumer Price Index (BLS CPI-U), to convert incomes to the model's dollar year",
            |s, _r| {
                // The population builder (tm-synth, data::prepare) converts
                // incomes from the release year of its control tables
                // (tm_synth::data::CONTROL_TABLES, listed here) to 2000 dollars,
                // so it asks for these two years.
                let control_tables = ["B11001", "B11016", "B19001", "B01001", "B08202"];
                let y = s.acs_year(&control_tables, YearChoice::Latest)?.year;
                s.cpi_u(&[2000, y]).map(|_| ())
            },
        )
        // Without the BLS file the source answers from a built-in table,
        // so its own run reports nothing missing. A planner who is online
        // will download the file, so the plan lists it.
        .plan_more(|s, _r, ctx| {
            if !ctx.online || bls_file_cached(s) {
                return Ok(());
            }
            Err(DataError::MissingFromCache {
                items: vec![MissingItem {
                    what: "Consumer Price Index for All Urban Consumers (CPI-U), all items series \
                           (cu.data.1.AllItems)"
                        .into(),
                    url: BLS_CU_ALL_ITEMS_URL.into(),
                    cache_path: "bls-cpi-u/<years>/cu.data.1.AllItems".into(),
                    reason: None,
                }],
            })
        }),
    );
    v.push(GatherStep::new(
        "county-list",
        "National county list with names (Census Gazetteer)",
        |s, _r| s.county_list(YearChoice::Latest).map(|_| ()),
    ));
    v.push(
        GatherStep::new(
            "schools-public",
            "Public schools and high school enrollment (NCES)",
            |s, r| s.public_schools(r, SchoolOptions::default()).map(|_| ()),
        )
        .later("nces-ccd-school-membership/", AFTER_MEMBERSHIP),
    );
    // The Private School Survey is distributed under the NCES Data Usage
    // Agreement, which the planner must see and accept first.
    if opts.accept_nces_data_usage_agreement {
        v.push(GatherStep::new(
            "schools-private",
            "Private schools and enrollment (NCES Private School Survey)",
            |s, r| {
                let o = SchoolOptions {
                    accept_nces_data_usage_agreement: true,
                    ..SchoolOptions::default()
                };
                s.private_schools(r, o).map(|_| ())
            },
        ));
    }
    v.push(GatherStep::new(
        "colleges",
        "Colleges and universities (NCES IPEDS)",
        |s, r| s.colleges(r, YearChoice::Latest).map(|_| ()),
    ));
    v.push(
        GatherStep::new(
            "lodes-workplace",
            "Employment by industry for land use and freight (Census LODES, all jobs, JT00)",
            |s, r| s.lodes_workplace(r, LodesOptions::employment()).map(|_| ()),
        )
        .split(Split::ByState),
    );
    let cell = lodes_cell.clone();
    v.push(
        GatherStep::new(
            "lodes",
            "Home-to-work flows and comparison totals (Census LODES, primary jobs, JT01)",
            move |s, r| {
                let l = s.commuting_lodes(r)?;
                *cell.lock().unwrap_or_else(|p| p.into_inner()) = Some((r.clone(), l));
                Ok(())
            },
        )
        .split(Split::Whole),
    );
    let cell = lodes_cell;
    v.push(
        GatherStep::new(
            "lodes-outbound",
            "Residents who work in other states (Census LODES, primary jobs, JT01)",
            move |s, r| {
                let kept = {
                    let mut c = cell.lock().unwrap_or_else(|p| p.into_inner());
                    match c.take() {
                        Some((region, l)) if &region == r => Some(l),
                        _ => None,
                    }
                };
                let l = match kept {
                    Some(l) => l,
                    None => s.commuting_lodes(r)?,
                };
                s.lodes_outbound(r, &l).map(|_| ())
            },
        )
        // Until the region's own LODES files are cached the source cannot
        // run, but the other states' files depend only on the data year,
        // which the names of the missing files give.
        .plan_more(|s, r, ctx| match lodes_year_of(ctx.missing) {
            Some(year) => s.lodes_outbound(r, &lodes_stub(r, year)).map(|_| ()),
            None => Ok(()),
        })
        .later("lodes8-", AFTER_LODES)
        .note(OUTBOUND_NOTE),
    );
    v.push(
        GatherStep::new("osm", "Roads and paths (OpenStreetMap)", move |s, r| {
            let opts = OsmOptions::default();
            match roads.as_ref().and_then(|cell| cell.get()) {
                Some(c) => s.osm_network_in(r, c, &opts),
                None => s.osm_network(r, &opts),
            }
            .map(|_| ())
        })
        .plan_more(plan_osm_extract)
        .later(COUNTY_FILE_DATASET, AFTER_COUNTIES_OSM),
    );
    v.push(
        GatherStep::new("gtfs", "Transit schedules (GTFS feeds)", move |s, r| {
            let opts = GtfsOptions::default();
            match counties.as_ref().and_then(|cell| cell.get()) {
                Some(c) => s.transit_feeds_in(r, c, &opts),
                None => s.transit_feeds(r, &opts),
            }
            .map(|_| ())
        })
        .plan_more(|s, r, ctx| match ctx.stand_in_counties {
            // Reads cached feeds and reports the missing ones; it writes
            // nothing.
            Some(c) => s
                .transit_feeds_in(r, c, &GtfsOptions::default())
                .map(|_| ()),
            None => Ok(()),
        })
        .later(COUNTY_FILE_DATASET, AFTER_COUNTIES_GTFS),
    );
    v.push(
        GatherStep::new(
            "hpms",
            "Traffic counts on the highway system (FHWA HPMS, boundary traffic and comparison)",
            |s, r| s.hpms(r, YearChoice::Latest).map(|_| ()),
        )
        .split(Split::ByState),
    );
    v.push(
        GatherStep::new(
            "ntd",
            "Transit agency service and ridership (FTA National Transit Database, for the reality check)",
            |s, r| s.ntd(r, YearChoice::Latest).map(|_| ()),
        )
        .later(COUNTY_FILE_DATASET, AFTER_COUNTIES_NTD),
    );
    v
}

/// True when a BLS CPI-U file with its provenance record is in the cache.
fn bls_file_cached(s: &DataSession) -> bool {
    let dir = s.cache().root().join("bls-cpi-u");
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    rd.filter_map(|e| e.ok()).any(|e| {
        let f = e.path().join("cu.data.1.AllItems");
        f.is_file() && crate::cache::Cache::load_sidecar(&f).is_some()
    })
}

/// The LODES data year in the names of a region's missing files, for
/// example `vt_od_main_JT01_2024.csv.gz`. LEHD names every state's files
/// this way.
fn lodes_year_of(missing: &[MissingItem]) -> Option<u16> {
    missing
        .iter()
        .filter_map(|m| {
            let name = m.url.rsplit('/').next()?;
            if !name.contains("_JT01_") {
                return None;
            }
            let stem = name.strip_suffix(".csv.gz")?;
            let y: u16 = stem.rsplit('_').next()?.parse().ok()?;
            (2002..=2200).contains(&y).then_some(y)
        })
        .max()
}

/// A region's LODES result with no rows, carrying only what
/// `lodes_outbound` reads from it (the states, the year, and the job type),
/// so a plan can list the other states' files before the region's own are
/// downloaded.
fn lodes_stub(region: &Region, year: u16) -> LodesRegion {
    let table = || LodesTable {
        geocode_column: String::new(),
        columns: Vec::new(),
        rows: Vec::new(),
        create_dates: Vec::new(),
    };
    LodesRegion {
        states: region
            .states()
            .into_iter()
            .map(|state| LodesState {
                state,
                year,
                job_type: LodesOptions::commuting().job_type,
                release_format: String::new(),
                data_vintage: String::new(),
                wac_blocks: table(),
                wac_block_groups: table(),
                rac_blocks: table(),
                rac_block_groups: table(),
                od: OdTable {
                    columns: Vec::new(),
                    flows: Vec::new(),
                },
                crosswalk: Crosswalk {
                    columns: Vec::new(),
                    rows: Vec::new(),
                },
            })
            .collect(),
    }
}

/// Estimate the required extracts using the same rule as the road reader
/// with the stand-in county polygons. Buffer crossings require the actual roads.
fn plan_osm_extract(s: &mut DataSession, _region: &Region, ctx: &PlanContext<'_>) -> Result<()> {
    let Some(counties) = ctx.stand_in_counties else {
        return Ok(());
    };
    let shape = RegionShape::from_boundaries(counties, 0.0)?;
    let index = s.index_text(
        GEOFABRIK_INDEX_URL,
        "Geofabrik extract catalog",
        Expect::Json,
    )?;
    let all = parse_geofabrik_index(&index.text)?;
    let Some((required, _)) = choose_extracts(&all, counties, &shape) else {
        return Ok(());
    };
    let mut items = Vec::new();
    for e in required {
        let slug = crate::osm::slug(&e.id);
        let id = format!("osm-geofabrik-{slug}");
        if !s.snapshots(&id, ".osm.pbf").0.is_empty() {
            continue;
        }
        items.push(MissingItem {
            what: format!("OpenStreetMap extract for {}", e.name),
            url: e.pbf_url.clone(),
            cache_path: format!("{id}/<data timestamp>/"),
            reason: None,
        });
    }
    if items.is_empty() {
        Ok(())
    } else {
        Err(DataError::MissingFromCache { items })
    }
}

/// County polygons for planning, from the cached 1:500,000 cartographic
/// boundary file. `None` when that file, its listings, or one of the
/// region's counties is not there. Nothing is downloaded and nothing is
/// added to the ledger.
fn stand_in_counties(s: &mut DataSession, region: &Region) -> Option<Boundaries> {
    // The caller has already taken the step's ledger, so dropping what
    // this lookup records loses nothing.
    let mode = s.mode();
    s.set_mode(NetworkMode::Offline);
    let outlines = s.cb_outlines("county", CbScale::K500, YearChoice::Latest);
    s.set_mode(mode);
    let _ = s.take_ledger();
    let outlines = outlines.ok()?;
    let mut features = Vec::new();
    for c in region.counties() {
        let geoid = c.geoid();
        let i = outlines
            .areas
            .binary_search_by(|a| a.id.as_str().cmp(geoid.as_str()))
            .ok()?;
        let a = &outlines.areas[i];
        let rings: Vec<Ring> = a
            .polygons
            .iter()
            .flat_map(|poly| {
                poly.iter().enumerate().map(|(k, ring)| Ring {
                    exterior: k == 0,
                    points: ring.clone(),
                })
            })
            .collect();
        features.push(Feature {
            geoid,
            name: a.name.clone(),
            land_area_m2: 0,
            water_area_m2: 0,
            internal_point: LonLat {
                lon: (a.bbox[0] + a.bbox[2]) / 2.0,
                lat: (a.bbox[1] + a.bbox[3]) / 2.0,
            },
            rings,
            attributes: Vec::new(),
        });
    }
    Some(Boundaries {
        layer: TigerLayer::County,
        year: outlines.year,
        coordinates: TIGER_COORDINATES.to_string(),
        prj: String::new(),
        features,
    })
}

/// Where a step stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    /// Every file is in the cache.
    Ready,
    /// Some files must be downloaded.
    ToDownload,
    /// The step failed for a reason other than missing files.
    Failed,
    /// Stopped by the user.
    Cancelled,
    /// Not run yet.
    NotRun,
}

/// A file a download would fetch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedFile {
    pub step_id: String,
    /// What the file is, in plain language, as the source names it.
    pub what: String,
    pub url: String,
    pub cache_path: String,
    /// Why a cached copy could not be used, when one exists.
    pub reason: Option<String>,
    /// Size the server reported, when it did. `None` for a file read by
    /// range requests (see `size_note`), for a listing, and when the size
    /// is not known.
    pub size_bytes: Option<u64>,
    /// How to read the size, when it needs explaining.
    pub size_note: Option<String>,
    /// A directory listing or catalog rather than a data file.
    pub is_listing: bool,
    /// A national file the app reads only this region's rows of, with
    /// range requests. It is not counted in the total.
    #[serde(default)]
    pub range_read: bool,
}

/// One step's outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepReport {
    pub id: String,
    pub title: String,
    pub state: StepState,
    /// Files this step still needs.
    pub missing: Vec<PlannedFile>,
    pub error: Option<String>,
    /// Something to tell the planner about this step's list: that it was
    /// made from stand-in outlines, or that a first download is long.
    #[serde(default)]
    pub note: Option<String>,
    /// Set when the step needs more files than `missing` lists and they
    /// cannot be named until an earlier file is downloaded. The text says
    /// what follows. A total that includes this step is a minimum.
    #[serde(default)]
    pub not_sized: Option<String>,
}

/// What a plan or fetch found for a region.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatherReport {
    pub region: Region,
    /// `plan` or `fetch`.
    pub kind: String,
    /// True when the session could not use the network.
    pub offline: bool,
    pub created_utc: String,
    pub steps: Vec<StepReport>,
    /// Every file read, with notices about gaps and fallbacks.
    pub ledger: Ledger,
    /// Files still needed, each listed once.
    pub to_download: Vec<PlannedFile>,
    /// Sum of the sizes servers reported for `to_download`, leaving out
    /// files read by range requests.
    pub known_bytes: u64,
    /// How many files in `to_download` a server was asked about and gave
    /// no size for.
    pub unknown_sizes: usize,
    /// How many files in `to_download` are read by range requests.
    #[serde(default)]
    pub range_read_files: usize,
    /// How many files' sizes could not be asked because a request failed.
    #[serde(default)]
    pub size_probe_failures: usize,
    /// The first error from a failed size request.
    #[serde(default)]
    pub size_probe_error: Option<String>,
}

impl GatherReport {
    /// Titles of the steps that need files not yet listed. When this is
    /// not empty, the total is a minimum and must be shown as "at least".
    pub fn not_sized_steps(&self) -> Vec<&str> {
        self.steps
            .iter()
            .filter(|s| s.not_sized.is_some())
            .map(|s| s.title.as_str())
            .collect()
    }
}

fn is_listing(item: &MissingItem) -> bool {
    item.cache_path.starts_with("_index/")
}

/// True for a range-read extract of a national file: its cache folder is
/// named `<dataset>-extract` or `<dataset>-extract-tracts`.
fn is_range_read(cache_path: &str) -> bool {
    cache_path
        .split('/')
        .next()
        .is_some_and(|d| d.contains("-extract"))
}

/// What kind of body an index URL returns, for the HTML-page guard.
fn index_expect(url: &str) -> Expect {
    let path = url.split('?').next().unwrap_or(url);
    if path.ends_with('/') {
        Expect::Html
    } else if path.ends_with(".json") || url.contains("f=json") || url.contains("f=pjson") {
        Expect::Json
    } else {
        Expect::Data
    }
}

enum Outcome {
    Ready,
    Missing(Vec<MissingItem>),
    Failed(String, Vec<MissingItem>),
    Cancelled,
}

/// Runs a call against the cache, reading missing listings online (when
/// allowed) and trying again.
fn run_cached(
    s: &mut DataSession,
    online: bool,
    call: &dyn Fn(&mut DataSession) -> Result<()>,
) -> Outcome {
    const ROUNDS: usize = 12;
    for _ in 0..ROUNDS {
        s.set_mode(NetworkMode::Offline);
        match call(s) {
            Ok(()) => return Outcome::Ready,
            Err(DataError::Cancelled) => return Outcome::Cancelled,
            Err(DataError::MissingFromCache { items }) => {
                let listings: Vec<&MissingItem> = items.iter().filter(|i| is_listing(i)).collect();
                if listings.is_empty() || !online {
                    return Outcome::Missing(items);
                }
                for it in listings {
                    s.set_mode(NetworkMode::Online);
                    // A probe ("does this file exist") is answered by a
                    // one-byte range request; a 404 is an answer, not an
                    // error, so it goes through the probe, which caches it.
                    let r = if it.cache_path.ends_with(".probe.json") {
                        s.probe_exists(&it.url, &it.what).map(|_| ())
                    } else {
                        s.index_text(&it.url, &it.what, index_expect(&it.url))
                            .map(|_| ())
                    };
                    s.set_mode(NetworkMode::Offline);
                    match r {
                        Ok(()) => {}
                        Err(DataError::Cancelled) => return Outcome::Cancelled,
                        Err(e) => {
                            return Outcome::Failed(
                                format!("could not read {} at {}: {e}", it.what, it.url),
                                items.clone(),
                            );
                        }
                    }
                }
            }
            Err(e) => return Outcome::Failed(e.to_string(), Vec::new()),
        }
    }
    Outcome::Failed(
        format!("the step still needed new listings after {ROUNDS} rounds"),
        Vec::new(),
    )
}

fn planned(step_id: &str, it: MissingItem) -> PlannedFile {
    let listing = is_listing(&it);
    PlannedFile {
        step_id: step_id.to_string(),
        what: it.what,
        url: it.url,
        range_read: !listing && is_range_read(&it.cache_path),
        cache_path: it.cache_path,
        reason: it.reason,
        size_bytes: None,
        size_note: listing
            .then(|| "a directory listing or catalog, read before the files it lists".to_string()),
        is_listing: listing,
    }
}

/// The region cut into the parts a step is planned by.
fn parts(region: &Region, split: Split) -> Vec<Region> {
    let groups: Vec<Vec<crate::region::CountyFips>> = match split {
        Split::Whole => Vec::new(),
        Split::ByState => region
            .states()
            .iter()
            .map(|st| region.counties_in(st).into_iter().cloned().collect())
            .collect(),
        Split::ByCounty => region.counties().map(|c| vec![c.clone()]).collect(),
    };
    if groups.len() < 2 {
        return Vec::new();
    }
    groups
        .into_iter()
        .filter_map(|g| Region::new(format!("part of {}", region.name), g).ok())
        .collect()
}

/// Stand-in county polygons, looked up at most once per plan.
enum StandIn {
    NotTried,
    Tried(Option<Boundaries>),
}

impl StandIn {
    fn get(&mut self, s: &mut DataSession, region: &Region) -> Option<&Boundaries> {
        if matches!(self, StandIn::NotTried) {
            *self = StandIn::Tried(stand_in_counties(s, region));
        }
        match self {
            StandIn::Tried(b) => b.as_ref(),
            StandIn::NotTried => None,
        }
    }
}

/// Plans one step.
fn plan_one(
    s: &mut DataSession,
    step: &GatherStep,
    region: &Region,
    online: bool,
    stand_in: &mut StandIn,
) -> (StepReport, Ledger) {
    let _ = s.take_ledger();
    let outcome = run_cached(s, online, &|s| (step.run)(s, region));
    let mut ledger = s.take_ledger();
    let (mut state, mut items, error) = match outcome {
        Outcome::Ready => (StepState::Ready, Vec::new(), None),
        Outcome::Missing(i) => (StepState::ToDownload, i, None),
        Outcome::Failed(e, i) => (StepState::Failed, i, Some(e)),
        Outcome::Cancelled => (StepState::Cancelled, Vec::new(), None),
    };
    let mut note = None;
    let mut resolved = false;

    // Files the step's own run cannot reach yet.
    if let Some(more) = &step.plan_more
        && matches!(state, StepState::Ready | StepState::ToDownload)
    {
        let waits_for_counties = items
            .iter()
            .any(|i| i.cache_path.starts_with(COUNTY_FILE_DATASET));
        let counties = if waits_for_counties {
            stand_in.get(s, region)
        } else {
            None
        };
        let own = items.clone();
        let extra = run_cached(s, online, &|s| {
            more(
                s,
                region,
                &PlanContext {
                    online,
                    stand_in_counties: counties,
                    missing: &own,
                },
            )
        });
        // Keep the files the helper read, not its notices: notices describe
        // the region only when the step itself runs.
        for r in s.take_ledger().records {
            ledger.add_record(r);
        }
        match extra {
            Outcome::Missing(found) | Outcome::Failed(_, found) if !found.is_empty() => {
                if state == StepState::Ready {
                    // The step answered from a fallback that a download
                    // replaces, so what it said about the fallback no
                    // longer describes what the planner will get.
                    ledger.notices.clear();
                }
                state = StepState::ToDownload;
                if counties.is_some() {
                    note = Some(STAND_IN_NOTE.to_string());
                }
                items.extend(found);
                resolved = true;
            }
            Outcome::Cancelled => state = StepState::Cancelled,
            _ => {}
        }
    }

    // A source that stops at its first missing state or county is asked
    // again for each one.
    if state == StepState::ToDownload {
        for part in parts(region, step.split) {
            if let Outcome::Missing(more) | Outcome::Failed(_, more) =
                run_cached(s, online, &|s| (step.run)(s, &part))
            {
                items.extend(more);
            }
            // Keep the files these runs read, not their notices: notices
            // describe the whole region only when it is run whole.
            for r in s.take_ledger().records {
                ledger.add_record(r);
            }
        }
    }

    let mut not_sized = None;
    if state == StepState::ToDownload && !resolved {
        not_sized = step
            .later
            .iter()
            .find(|(dataset, _)| {
                items
                    .iter()
                    .any(|i| i.cache_path.starts_with(dataset.as_str()))
            })
            .map(|(_, follows)| follows.clone());
    }
    if state == StepState::ToDownload && note.is_none() {
        note = step.note.clone();
    }

    let mut seen = BTreeSet::new();
    let missing: Vec<PlannedFile> = items
        .into_iter()
        .filter(|i| seen.insert((i.url.clone(), i.cache_path.clone())))
        .map(|i| planned(&step.id, i))
        .collect();
    if state == StepState::ToDownload && missing.is_empty() {
        state = StepState::Ready;
    }
    (
        StepReport {
            id: step.id.clone(),
            title: step.title.clone(),
            state,
            missing,
            error,
            note,
            not_sized,
        },
        ledger,
    )
}

fn human_mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1e6)
}

/// What asking the servers for sizes found.
#[derive(Default)]
struct Probes {
    failures: usize,
    first_error: Option<String>,
}

/// After this many size requests in a row fail, the rest are not sent: the
/// network is not reachable, and each further request would only wait.
const PROBE_GIVE_UP_AFTER: usize = 3;

/// Lists every file the region needs that is not cached, without
/// downloading any data file. `on_step` is called after each step.
pub fn plan(
    s: &mut DataSession,
    steps: &[GatherStep],
    region: &Region,
    cancel: &CancelFlag,
    on_step: &mut dyn FnMut(usize, &StepReport),
) -> GatherReport {
    let user_mode = s.mode();
    let online = user_mode == NetworkMode::Online;
    let mut reports = Vec::new();
    let mut ledger = Ledger::default();
    let mut stand_in = StandIn::NotTried;
    for (i, step) in steps.iter().enumerate() {
        let rep = if cancel.is_cancelled() {
            StepReport {
                id: step.id.clone(),
                title: step.title.clone(),
                state: StepState::Cancelled,
                missing: Vec::new(),
                error: None,
                note: None,
                not_sized: None,
            }
        } else {
            let (rep, l) = plan_one(s, step, region, online, &mut stand_in);
            ledger.merge(l);
            rep
        };
        on_step(i, &rep);
        reports.push(rep);
    }
    s.set_mode(user_mode);

    // Each file once, in step order. Two items with one URL are two ways of
    // getting the same file (an ACS extract and its national file, or the
    // same national file read for several counties); the first, which the
    // source tries first, is kept, and the note says how many counties it
    // is read for.
    let mut seen_url = BTreeSet::new();
    let mut readers: BTreeMap<String, usize> = BTreeMap::new();
    let mut to_download: Vec<PlannedFile> = Vec::new();
    for r in &reports {
        for f in &r.missing {
            if f.range_read {
                *readers.entry(f.url.clone()).or_default() += 1;
            }
            if seen_url.insert(f.url.clone()) {
                to_download.push(f.clone());
            }
        }
    }
    let mut probes = Probes::default();
    if online && !cancel.is_cancelled() {
        let mut failed_in_a_row = 0;
        let waiting = to_download.iter().filter(|f| !f.is_listing).count();
        for (asked, f) in to_download.iter_mut().filter(|f| !f.is_listing).enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            if failed_in_a_row >= PROBE_GIVE_UP_AFTER {
                probes.failures += waiting - asked;
                break;
            }
            let size = match s.fetcher_mut().get_range(&f.url, 0, 0) {
                Ok(Some(rb)) => {
                    failed_in_a_row = 0;
                    Some(rb.total_len)
                }
                Ok(None) => {
                    failed_in_a_row = 0;
                    None
                }
                Err(DataError::Cancelled) => break,
                Err(e) => {
                    failed_in_a_row += 1;
                    probes.failures += 1;
                    probes.first_error.get_or_insert_with(|| e.to_string());
                    f.size_note = Some("the size could not be asked: the request failed".into());
                    None
                }
            };
            if f.range_read {
                let counties = readers.get(&f.url).copied().unwrap_or(1);
                let for_whom = if counties > 1 {
                    format!(" for {counties} of this region's counties")
                } else {
                    String::new()
                };
                f.size_note = Some(match size {
                    Some(b) => format!(
                        "read with range requests{for_whom}, usually well under 1 MB; up to {}, the whole \
                         national file, if the server refuses range requests",
                        human_mb(b)
                    ),
                    None => format!(
                        "read with range requests{for_whom}, usually well under 1 MB; the national file's \
                         size was not reported"
                    ),
                });
            } else {
                f.size_bytes = size;
            }
        }
        // Copy the sizes and notes back onto the step lists.
        for r in &mut reports {
            for f in &mut r.missing {
                if let Some(d) = to_download.iter().find(|d| d.url == f.url) {
                    f.size_bytes = d.size_bytes;
                    f.size_note = d.size_note.clone();
                }
            }
        }
    }
    finish(
        "plan",
        region,
        !online,
        reports,
        ledger,
        to_download,
        probes,
    )
}

fn finish(
    kind: &str,
    region: &Region,
    offline: bool,
    steps: Vec<StepReport>,
    ledger: Ledger,
    to_download: Vec<PlannedFile>,
    probes: Probes,
) -> GatherReport {
    let known_bytes = to_download.iter().filter_map(|f| f.size_bytes).sum();
    let range_read_files = to_download.iter().filter(|f| f.range_read).count();
    let unknown_sizes = to_download
        .iter()
        .filter(|f| !f.is_listing && !f.range_read && f.size_bytes.is_none())
        .count()
        .saturating_sub(probes.failures);
    GatherReport {
        region: region.clone(),
        kind: kind.to_string(),
        offline,
        created_utc: utc::now_rfc3339(),
        steps,
        ledger,
        to_download,
        known_bytes,
        unknown_sizes,
        range_read_files,
        size_probe_failures: probes.failures,
        size_probe_error: probes.first_error,
    }
}

/// Runs every step online, downloading what is missing. A step that fails
/// does not stop the others; a cancel stops the rest. `on_step` is called
/// with a step's index before it starts (`None`) and after it ends.
pub fn fetch(
    s: &mut DataSession,
    steps: &[GatherStep],
    region: &Region,
    on_step: &mut dyn FnMut(usize, Option<&StepReport>),
) -> GatherReport {
    let user_mode = s.mode();
    let mut reports = Vec::new();
    let mut ledger = Ledger::default();
    for (i, step) in steps.iter().enumerate() {
        let (rep, used) = downloads::one(s, step, region, || on_step(i, None));
        ledger.merge(used);
        on_step(i, Some(&rep));
        reports.push(rep);
    }
    s.set_mode(user_mode);
    fetched(region, user_mode, reports, ledger)
}

fn fetched(
    region: &Region,
    user_mode: NetworkMode,
    reports: Vec<StepReport>,
    ledger: Ledger,
) -> GatherReport {
    let to_download = reports.iter().flat_map(|r| r.missing.clone()).collect();
    finish(
        "fetch",
        region,
        user_mode == NetworkMode::Offline,
        reports,
        ledger,
        to_download,
        Probes::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::tests::{Reply, Script, ok};
    use crate::http::TransportErrorKind;
    use crate::provenance::{CacheStatus, Severity};
    use crate::session::FileSpec;
    use crate::session::tests::{meta, session, temp_dir};

    pub(super) fn spec(dataset: &str, name: &str) -> FileSpec {
        FileSpec {
            dataset_id: dataset.into(),
            file_name: name.into(),
            url: format!("https://h.test/{dataset}/{name}"),
            with_key: false,
            expect: Expect::Data,
            label: name.into(),
            meta: meta("2025"),
            checksum: None,
        }
    }

    /// A step shaped like a real source: it reads a listing to find a file
    /// name, then needs that file.
    fn listing_step() -> GatherStep {
        GatherStep::new("demo", "Demo data", |s, _r| {
            let l = s.index_text("https://h.test/demo/", "demo listing", Expect::Html)?;
            let name = l.names().into_iter().find(|n| n.ends_with(".csv")).unwrap();
            let spec = FileSpec {
                dataset_id: "demo-ds".into(),
                file_name: name.clone(),
                url: format!("https://h.test/demo/{name}"),
                with_key: false,
                expect: Expect::Data,
                label: name.clone(),
                meta: meta("2025"),
                checksum: None,
            };
            s.ensure_files(&[spec])?;
            s.add_notice("demo-ds", Severity::Warning, "a demo gap".into());
            Ok(())
        })
    }

    pub(super) fn region() -> Region {
        Region::new("Test", [crate::CountyFips::new("50", "007").unwrap()]).unwrap()
    }

    #[test]
    fn zone_preview_excludes_water_and_neighboring_counties() {
        let feature = |code: &str, land| Feature {
            geoid: code.into(),
            name: String::new(),
            land_area_m2: land,
            water_area_m2: 10,
            internal_point: LonLat {
                lon: -73.,
                lat: 44.,
            },
            rings: Vec::new(),
            attributes: Vec::new(),
        };
        let bgs = Boundaries {
            layer: TigerLayer::BlockGroup,
            year: 2024,
            coordinates: TIGER_COORDINATES.into(),
            prj: String::new(),
            features: vec![
                feature("500070001001", 10),
                feature("500070001002", 0),
                feature("500070001003", 500),
                feature("500090001001", 500),
            ],
        };
        assert_eq!(
            ZonePreview::from_groups(&region(), &bgs),
            ZonePreview {
                year: 2024,
                zones: 2
            }
        );
        let (steps, first) = review_input_steps(&GatherOptions::default());
        assert!(first.get().is_none());
        first
            .set(ZonePreview::from_groups(&region(), &bgs))
            .unwrap();
        let (next, second) = review_input_steps(&GatherOptions::default());
        assert!(second.get().is_none());
        assert!(steps.iter().map(|s| &s.id).eq(next.iter().map(|s| &s.id)));
    }

    /// Two counties in Vermont and one in New Hampshire.
    fn two_state_region() -> Region {
        let c = |s: &str, c: &str| crate::CountyFips::new(s, c).unwrap();
        Region::new(
            "Two states",
            [c("50", "007"), c("50", "011"), c("33", "009")],
        )
        .unwrap()
    }

    fn offline_plan(steps: &[GatherStep], region: &Region, tag: &str) -> GatherReport {
        let root = temp_dir(tag);
        let mut s = session(&Script::new(vec![]), &root, NetworkMode::Offline);
        let p = plan(&mut s, steps, region, &CancelFlag::new(), &mut |_, _| {});
        assert_eq!(s.stats().requests, 0);
        std::fs::remove_dir_all(&root).ok();
        p
    }

    fn range_reply(total: usize) -> Reply {
        ok(
            206,
            vec![("content-range", format!("bytes 0-0/{total}"))],
            b"a",
        )
    }

    fn whats(files: &[PlannedFile]) -> Vec<&str> {
        files
            .iter()
            .map(|f| f.url.rsplit('/').next().unwrap())
            .collect()
    }

    #[test]
    fn plan_reads_listings_probes_size_then_fetch_downloads() {
        let root = temp_dir("gather");
        let listing = r#"<a href="d2025.csv">d2025.csv</a>"#;
        let body = b"a,b\n1,2\n";
        let script = Script::new(vec![
            // plan: the listing, then a one-byte range probe.
            ok(200, vec![], listing.as_bytes()),
            range_reply(body.len()),
            // fetch: the file (the listing is cached and fresh).
            ok(200, vec![], body),
        ]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let steps = vec![listing_step()];
        let mut calls = 0;
        let p = plan(
            &mut s,
            &steps,
            &region(),
            &CancelFlag::new(),
            &mut |_, _| calls += 1,
        );
        assert_eq!(calls, 1);
        assert_eq!(p.steps[0].state, StepState::ToDownload);
        assert_eq!(p.to_download.len(), 1);
        let f = &p.to_download[0];
        assert_eq!(f.url, "https://h.test/demo/d2025.csv");
        assert_eq!(f.size_bytes, Some(body.len() as u64));
        assert_eq!(p.known_bytes, body.len() as u64);
        assert_eq!(
            (p.unknown_sizes, p.range_read_files, p.size_probe_failures),
            (0, 0, 0)
        );
        assert!(p.not_sized_steps().is_empty());
        assert_eq!(s.mode(), NetworkMode::Online, "the plan restores the mode");
        // No data file was downloaded by the plan.
        assert_eq!(s.stats().files_downloaded, 0);
        assert!(!root.join("demo-ds/2025/d2025.csv").exists());

        let r = fetch(&mut s, &steps, &region(), &mut |_, _| {});
        assert_eq!(r.steps[0].state, StepState::Ready);
        assert_eq!(r.ledger.records.len(), 1);
        assert_eq!(r.ledger.records[0].cache_status, CacheStatus::Downloaded);
        assert_eq!(r.ledger.notices[0].message, "a demo gap");

        // A second plan finds everything cached and sends nothing.
        let before = s.stats().requests;
        let p2 = plan(
            &mut s,
            &steps,
            &region(),
            &CancelFlag::new(),
            &mut |_, _| {},
        );
        assert_eq!(p2.steps[0].state, StepState::Ready);
        assert!(p2.to_download.is_empty());
        assert_eq!(p2.ledger.records[0].cache_status, CacheStatus::Reused);
        assert_eq!(s.stats().requests, before);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn offline_plan_lists_the_missing_listing_and_sends_nothing() {
        let root = temp_dir("gather-off");
        let script = Script::new(vec![]);
        let mut s = session(&script, &root, NetworkMode::Offline);
        let p = plan(
            &mut s,
            &[listing_step()],
            &region(),
            &CancelFlag::new(),
            &mut |_, _| {},
        );
        assert!(p.offline);
        assert_eq!(p.steps[0].state, StepState::ToDownload);
        assert!(p.to_download[0].is_listing);
        assert_eq!(
            p.unknown_sizes, 0,
            "listings are not counted as unknown sizes"
        );
        assert_eq!(s.stats().requests, 0);

        // A failing step reports its error and does not stop the next.
        let bad = GatherStep::new("bad", "Bad", |_, _| {
            Err(DataError::Invalid("broken source".into()))
        });
        let p = plan(
            &mut s,
            &[bad, listing_step()],
            &region(),
            &CancelFlag::new(),
            &mut |_, _| {},
        );
        assert_eq!(p.steps[0].state, StepState::Failed);
        assert_eq!(p.steps[0].error.as_deref(), Some("broken source"));
        assert_eq!(p.steps[1].state, StepState::ToDownload);

        // A cancel before the plan marks every step cancelled.
        let c = CancelFlag::new();
        c.cancel();
        let p = plan(&mut s, &[listing_step()], &region(), &c, &mut |_, _| {});
        assert_eq!(p.steps[0].state, StepState::Cancelled);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A download with a failing step keeps going and reports each error.
    #[test]
    fn a_failed_download_step_keeps_its_error_and_does_not_stop_the_next() {
        let root = temp_dir("gather-fetch-fail");
        let body = b"x\n";
        // First step: four attempts, all refused. Second step: its file.
        let mut replies: Vec<Reply> = (0..4)
            .map(|_| Reply::Err(TransportErrorKind::Connect, "connection refused".into()))
            .collect();
        replies.push(ok(200, vec![], body));
        let mut s = session(&Script::new(replies), &root, NetworkMode::Online);
        let steps = vec![
            GatherStep::new("first", "First", |s, _| {
                s.ensure_files(&[spec("ds-a", "a.csv")]).map(|_| ())
            }),
            GatherStep::new("second", "Second", |s, _| {
                s.ensure_files(&[spec("ds-b", "b.csv")]).map(|_| ())
            }),
        ];
        let mut order = Vec::new();
        let r = fetch(&mut s, &steps, &region(), &mut |i, rep| {
            order.push((i, rep.map(|r| r.state)));
        });
        assert_eq!(r.kind, "fetch");
        assert_eq!(r.steps[0].state, StepState::Failed);
        let e = r.steps[0].error.as_deref().unwrap();
        assert!(
            e.contains("connection refused") && e.contains("a.csv"),
            "{e}"
        );
        assert_eq!(r.steps[1].state, StepState::Ready);
        assert!(root.join("ds-b/2025/b.csv").exists());
        assert_eq!(
            order,
            vec![
                (0, None),
                (0, Some(StepState::Failed)),
                (1, None),
                (1, Some(StepState::Ready))
            ]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// LODES, PUMS, and the redistricting file stop at the first state with
    /// a missing file. The plan asks again for each state, so every state's
    /// files are listed and sized.
    #[test]
    fn a_source_that_stops_at_the_first_state_is_planned_state_by_state() {
        let per_state = || {
            GatherStep::new("per-state", "Per state", |s, r| {
                for st in r.states() {
                    s.ensure_files(&[spec("state-ds", &format!("{}.csv", st.usps_lower()))])?;
                }
                Ok(())
            })
        };
        let p = offline_plan(
            &[per_state().split(Split::ByState)],
            &two_state_region(),
            "by-state",
        );
        assert_eq!(whats(&p.to_download), vec!["nh.csv", "vt.csv"]);
        assert_eq!(p.steps[0].state, StepState::ToDownload);
        // Run whole, the same source shows only the first state.
        let p = offline_plan(&[per_state()], &two_state_region(), "by-state-whole");
        assert_eq!(whats(&p.to_download), vec!["nh.csv"]);
    }

    /// The OpenStreetMap step picks one extract for the whole region. Run
    /// county by county it named two more extracts, 780 MB a download
    /// never fetches, in a two-state check.
    #[test]
    fn a_source_chosen_for_the_whole_region_is_not_planned_county_by_county() {
        let calls = Arc::new(Mutex::new(0usize));
        let seen = calls.clone();
        let whole = GatherStep::new("whole", "Whole", move |s, r| {
            *seen.lock().unwrap() += 1;
            let name = format!("extract-for-{}-counties.pbf", r.counties().count());
            s.ensure_files(&[spec("extract-ds", &name)]).map(|_| ())
        });
        let p = offline_plan(&[whole], &two_state_region(), "whole");
        assert_eq!(whats(&p.to_download), vec!["extract-for-3-counties.pbf"]);
        assert_eq!(*calls.lock().unwrap(), 1, "the step ran once");

        let by_county = GatherStep::new("county", "By county", |s, r| {
            for c in r.counties() {
                s.ensure_files(&[spec("county-ds", &format!("{}.csv", c.geoid()))])?;
            }
            Ok(())
        })
        .split(Split::ByCounty);
        let p = offline_plan(&[by_county], &two_state_region(), "by-county");
        assert_eq!(
            whats(&p.to_download),
            vec!["33009.csv", "50007.csv", "50011.csv"]
        );
    }

    /// A range-read extract (block groups or tracts) is not in the total
    /// and is not called a file "whose size was not reported". Tract
    /// extracts were counted at the national file's full size.
    #[test]
    fn range_read_extracts_are_left_out_of_the_total_and_explained() {
        let root = temp_dir("gather-extract");
        let script = Script::new(vec![range_reply(7_328_564), range_reply(1000)]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let step = GatherStep::new("acs", "ACS", |s, r| {
            for c in r.counties() {
                let mut e = spec(
                    "acs5-sf-b26001-extract-tracts",
                    &format!("{}-tracts.dat", c.geoid()),
                );
                e.url = "https://h.test/national-b26001.dat".into();
                s.ensure_files(&[e, spec("plain-ds", "plain.csv")])?;
            }
            Ok(())
        })
        .split(Split::ByCounty);
        let p = plan(
            &mut s,
            &[step],
            &two_state_region(),
            &CancelFlag::new(),
            &mut |_, _| {},
        );
        assert_eq!(p.to_download.len(), 2, "{:?}", whats(&p.to_download));
        let e = &p.to_download[0];
        assert!(e.range_read && e.size_bytes.is_none());
        let note = e.size_note.as_deref().unwrap();
        assert!(
            note.contains("range requests for 3 of this region's counties")
                && note.contains("up to 7.3 MB"),
            "{note}"
        );
        assert_eq!(p.to_download[1].size_bytes, Some(1000));
        assert_eq!(p.known_bytes, 1000);
        assert_eq!((p.range_read_files, p.unknown_sizes), (1, 0));
        assert!(is_range_read("acs5-sf-b01001-extract/2020-2024/x.dat"));
        assert!(!is_range_read("acs5-sf-b01001/2020-2024/x.dat"));
        std::fs::remove_dir_all(&root).ok();
    }

    /// The price index step answers from a built-in table when its file is
    /// not cached, so its own run reports nothing missing. Online, the check
    /// called it complete and showed a notice that began "Offline".
    #[test]
    fn a_step_that_answers_from_a_fallback_lists_the_file_a_download_fetches() {
        let fallback = || {
            GatherStep::new("cpi", "Price index", |s, _| {
                s.add_notice("bls", Severity::Info, "Offline with no cached file".into());
                Ok(())
            })
            .plan_more(|_, _, ctx| {
                if !ctx.online {
                    return Ok(());
                }
                Err(DataError::MissingFromCache {
                    items: vec![MissingItem {
                        what: "price file".into(),
                        url: "https://h.test/cu.data".into(),
                        cache_path: "bls/x/cu.data".into(),
                        reason: None,
                    }],
                })
            })
        };
        let root = temp_dir("gather-fallback");
        let mut s = session(
            &Script::new(vec![range_reply(2_693_413)]),
            &root,
            NetworkMode::Online,
        );
        let p = plan(
            &mut s,
            &[fallback()],
            &region(),
            &CancelFlag::new(),
            &mut |_, _| {},
        );
        assert_eq!(p.steps[0].state, StepState::ToDownload);
        assert_eq!(p.known_bytes, 2_693_413);
        assert!(p.ledger.notices.is_empty(), "{:?}", p.ledger.notices);
        std::fs::remove_dir_all(&root).ok();

        // Offline, the fallback is what the planner gets, and the notice says so.
        let p = offline_plan(&[fallback()], &region(), "gather-fallback-off");
        assert_eq!(p.steps[0].state, StepState::Ready);
        assert_eq!(p.ledger.notices.len(), 1);
    }

    /// When later files cannot be listed, the step says what follows, and
    /// the report names the step so the total can be shown as a minimum.
    #[test]
    fn later_files_that_cannot_be_listed_are_named() {
        let staged = || {
            GatherStep::new("staged", "Staged source", |s, _| {
                s.ensure_files(&[spec("first-ds", "first.zip")])?;
                s.ensure_files(&[spec("second-ds", "second.zip")])
                    .map(|_| ())
            })
            .later("first-ds/", "After the first file, the second follows.")
        };
        let p = offline_plan(&[staged(), listing_step()], &region(), "later");
        assert_eq!(whats(&p.steps[0].missing), vec!["first.zip"]);
        assert_eq!(
            p.steps[0].not_sized.as_deref(),
            Some("After the first file, the second follows.")
        );
        assert_eq!(p.not_sized_steps(), vec!["Staged source"]);
        assert_eq!(p.steps[1].not_sized, None);

        // A helper that can list the later file clears the text.
        let helped = staged().plan_more(|s, _, _| {
            s.ensure_files(&[spec("second-ds", "second.zip")])
                .map(|_| ())
        });
        let p = offline_plan(&[helped], &region(), "later-helped");
        assert_eq!(whats(&p.steps[0].missing), vec!["first.zip", "second.zip"]);
        assert_eq!(p.steps[0].not_sized, None);
        assert!(p.not_sized_steps().is_empty());

        // A step waiting for county boundaries with no stand-in outlines in
        // the cache says so, and a step note is carried when files remain.
        let waits = GatherStep::new("osm-like", "Roads", |s, _| {
            s.ensure_files(&[spec("tiger-county-us", "tl_us_county.zip")])
                .map(|_| ())
        })
        .plan_more(|_, _, ctx| {
            assert!(ctx.stand_in_counties.is_none());
            Ok(())
        })
        .later(COUNTY_FILE_DATASET, AFTER_COUNTIES_OSM)
        .note("A long first run.");
        let p = offline_plan(&[waits], &region(), "later-counties");
        assert_eq!(p.steps[0].not_sized.as_deref(), Some(AFTER_COUNTIES_OSM));
        assert_eq!(p.steps[0].note.as_deref(), Some("A long first run."));
    }

    #[test]
    fn a_cancel_inside_a_step_is_reported_as_stopped_not_failed() {
        let cancelled = GatherStep::new("c", "Cancelled", |_, _| Err(DataError::Cancelled));
        let p = offline_plan(&[cancelled], &region(), "cancel-inside");
        assert_eq!(p.steps[0].state, StepState::Cancelled);
        assert_eq!(p.steps[0].error, None);
    }

    /// With the network unreachable the check asked every file's size, one
    /// 22 second wait each, and then said the sizes were "not reported".
    #[test]
    fn unreachable_servers_stop_the_size_requests_and_are_reported_as_failures() {
        let root = temp_dir("gather-unreachable");
        let replies: Vec<Reply> = (0..40)
            .map(|_| Reply::Err(TransportErrorKind::Connect, "connection refused".into()))
            .collect();
        let script = Script::new(replies);
        let mut s = session(&script, &root, NetworkMode::Online);
        let five = GatherStep::new("five", "Five files", |s, _| {
            let specs: Vec<FileSpec> = (0..5)
                .map(|i| spec("five-ds", &format!("f{i}.csv")))
                .collect();
            s.ensure_files(&specs).map(|_| ())
        });
        let p = plan(
            &mut s,
            &[five],
            &region(),
            &CancelFlag::new(),
            &mut |_, _| {},
        );
        assert_eq!(p.to_download.len(), 5);
        assert_eq!(p.size_probe_failures, 5);
        assert!(
            p.size_probe_error
                .as_deref()
                .unwrap()
                .contains("connection refused")
        );
        assert_eq!((p.unknown_sizes, p.known_bytes), (0, 0));
        // Three files were asked (four attempts each), not five.
        assert_eq!(script.requests().len(), PROBE_GIVE_UP_AFTER * 4);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn multi_state_estimate_names_the_same_required_files_as_the_road_reader() {
        let root = temp_dir("osm-pair-plan");
        let east = "https://h.test/nextland-latest.osm.pbf";
        let west = "https://h.test/testland-latest.osm.pbf";
        let script = Script::new(vec![ok(
            200,
            vec![],
            crate::osm::tests::neighbor_catalog(west, east).as_bytes(),
        )]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let bounds = crate::osm::tests::two_state_counties();
        let region = crate::osm::tests::test_region();
        let ctx = PlanContext {
            online: true,
            stand_in_counties: Some(&bounds),
            missing: &[],
        };
        let Outcome::Missing(items) =
            run_cached(&mut s, true, &|s| plan_osm_extract(s, &region, &ctx))
        else {
            panic!("missing multistate estimate");
        };
        assert_eq!(
            items.iter().map(|f| f.url.as_str()).collect::<Vec<_>>(),
            [east, west]
        );
        assert_eq!(script.requests().len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_osm_helper_names_the_extract_from_stand_in_counties() {
        let root = temp_dir("gather-osm-plan");
        let pbf = "https://h.test/testland-latest.osm.pbf";
        let script = Script::new(vec![ok(
            200,
            vec![],
            crate::osm::tests::catalog_json(pbf).as_bytes(),
        )]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let counties = crate::osm::tests::county_boundaries();
        let region = crate::osm::tests::test_region();
        let out = run_cached(&mut s, true, &|s| {
            plan_osm_extract(
                s,
                &region,
                &PlanContext {
                    online: true,
                    stand_in_counties: Some(&counties),
                    missing: &[],
                },
            )
        });
        let Outcome::Missing(items) = out else {
            panic!("the extract should be listed as missing");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].url, pbf);
        assert_eq!(items[0].what, "OpenStreetMap extract for us/testland");
        assert_eq!(
            items[0].cache_path,
            "osm-geofabrik-us-testland/<data timestamp>/"
        );
        // Without stand-in counties the helper adds nothing and sends nothing.
        let before = s.stats().requests;
        let none = PlanContext {
            online: true,
            stand_in_counties: None,
            missing: &[],
        };
        assert!(plan_osm_extract(&mut s, &region, &none).is_ok());
        assert_eq!(s.stats().requests, before);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn lodes_year_and_stub_for_planning_the_other_states() {
        let item = |url: &str| MissingItem {
            what: String::new(),
            url: url.into(),
            cache_path: "lodes8-od-main-vt-JT01/2024/x".into(),
            reason: None,
        };
        let root = "https://lehd.ces.census.gov/data/lodes/LODES8/vt/";
        let missing = [
            item(&format!("{root}wac/vt_wac_S000_JT00_2024.csv.gz")),
            item(&format!("{root}od/vt_od_main_JT00_2025.csv.gz")),
            item(&format!("{root}od/vt_od_main_JT01_2021.csv.gz")),
            item(&format!("{root}od/vt_od_main_JT01_2024.csv.gz")),
        ];
        assert_eq!(lodes_year_of(&missing), Some(2024));
        assert_eq!(lodes_year_of(&missing[..2]), None);
        assert_eq!(
            LodesOptions::employment().job_type,
            crate::lodes::JobType::JT00
        );
        assert_eq!(
            LodesOptions::commuting().job_type,
            crate::lodes::JobType::JT01
        );
        assert_eq!(
            lodes_year_of(&[item("https://x.test/vt_od_main_JT01_latest.csv.gz")]),
            None
        );
        let stub = lodes_stub(&two_state_region(), 2024);
        assert_eq!(stub.states.len(), 2);
        assert!(stub.states.iter().all(|s| s.year == 2024
            && s.job_type == crate::lodes::JobType::JT01
            && s.od.flows.is_empty()));
    }

    #[test]
    fn expect_from_url() {
        assert_eq!(index_expect("https://x.test/a/"), Expect::Html);
        assert_eq!(index_expect("https://x.test/index-v1.json"), Expect::Json);
        assert_eq!(
            index_expect("https://x.test/FeatureServer?f=json"),
            Expect::Json
        );
        assert_eq!(index_expect("https://x.test/feeds_v2.csv"), Expect::Data);
    }

    #[test]
    fn the_step_list_and_the_private_school_agreement() {
        let ids = |o: &GatherOptions| -> Vec<String> {
            model_input_steps_with(o)
                .into_iter()
                .map(|s| s.id)
                .collect()
        };
        let plain = ids(&GatherOptions::default());
        for id in [
            "tiger-county",
            "acs-b08202",
            "acs-tracts",
            "acs-tracts-check",
            "pums",
            "pl94-group-quarters",
            "cpi-u",
            "county-list",
            "schools-public",
            "colleges",
            "lodes-workplace",
            "lodes",
            "lodes-outbound",
            "osm",
            "gtfs",
            "hpms",
            "ntd",
        ] {
            assert!(
                plain.contains(&id.to_string()),
                "{id} is missing from {plain:?}"
            );
        }
        // The Private School Survey runs only after the planner accepts the
        // NCES agreement.
        assert!(!plain.contains(&"schools-private".to_string()));
        let accepted = ids(&GatherOptions {
            accept_nces_data_usage_agreement: true,
        });
        assert_eq!(accepted.len(), plain.len() + 1);
        assert!(accepted.contains(&"schools-private".to_string()));
        assert_eq!(
            model_input_steps()
                .into_iter()
                .map(|s| s.id)
                .collect::<Vec<_>>(),
            plain
        );
        // The outbound step follows the region's own LODES step and warns
        // about its long first run.
        let steps = model_input_steps();
        let at = |id: &str| steps.iter().position(|s| s.id == id).unwrap();
        assert_eq!(at("lodes-outbound"), at("lodes") + 1);
        assert_eq!(at("lodes"), at("lodes-workplace") + 1);
        assert_eq!(steps[at("lodes-workplace")].split, Split::ByState);
        assert!(
            steps[at("lodes-outbound")]
                .note
                .as_deref()
                .unwrap()
                .contains("seven minutes")
        );
        // Only sources whose files are per state or per county are split.
        assert_eq!(steps[at("osm")].split, Split::Whole);
        assert_eq!(steps[at("gtfs")].split, Split::Whole);
        assert_eq!(steps[at("lodes")].split, Split::Whole);
        assert_eq!(steps[at("acs-b01001")].split, Split::ByCounty);
    }
}
