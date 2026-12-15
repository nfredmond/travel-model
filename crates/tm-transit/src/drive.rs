//! Drive access to transit: the park-and-ride lots and stations a zone can
//! drive to, for the `DRV_<class>_WLK_*` skims (drive, then transit, then a
//! walk to the destination) and the `WLK_<class>_DRV_*` skims (walk, transit,
//! then a drive home from the lot).
//!
//! The rules follow MTC Travel Model One (TM1), which builds drive access
//! links from each zone to park-and-ride lots and reverses them for the trip
//! home (`model-files/scripts/skims/BuildTransitNetworks.job`, steps 2, 3,
//! and 5; `Select_PNRs.awk`; `TransitSkims.job`):
//!
//! - A zone may drive to a lot within [`DEFAULT_MAX_DRIVE_MIN`] minutes
//!   (`pnr ... maxtime = 40`, "40 minutes the maximum time allowed to reach
//!   the pnr lot"), on the road skim the caller passes in. TM1 uses the
//!   period's congested time (`PNR_TIME = CTIM` in PrepHwyNet.job); here one
//!   skim serves every period, and the notice names it.
//! - For each zone and each kind of lot, the [`DEFAULT_LOTS_PER_KIND`]
//!   nearest lots by drive distance are kept, and lots tied with the second
//!   are kept too (`Select_PNRs.awk`, `KEEP_PNRS=2`, "select two best park
//!   and ride locations for each mode"; it ranks by distance as "more stable
//!   across scenarios").
//! - A class reads the lots of its own kind and the kinds above it, as the
//!   `token_drivelinks_*` switches in TransitSkims.job do: commuter rail
//!   reads commuter rail lots; heavy rail adds heavy rail lots; express bus
//!   adds express bus lots; light rail and ferry and local bus read every
//!   premium lot. A lot's kinds are the classes of the routes that board at
//!   the stops within walking distance of it ("allow higher-class PNRs to be
//!   read in case of shared lots").
//! - The walk from the lot to the stop counts as walk other time (WAUX), as
//!   TM1's mode 4 "drive access walk funnel links" do (`mw[6] =
//!   time(3,4,5)`). DTIM and DDIST are the drive alone (`mw[8] =
//!   time(2,7)`, `mw[9] = dist(2,7)`, "minutes x 100" and "miles x 100").
//!
//! Where this program departs from TM1, each step says so in
//! [`DriveAccess::notices`]: lots come from OpenStreetMap and from the GTFS
//! stops of premium routes, not from a hand-coded lot file; a lot served only
//! by local bus is a lot for the local bus class, which TM1 has none of; the
//! drive to a lot is the road skim's time to the zone whose point is nearest
//! the lot; and TM1's kiss-and-ride links to local bus stops near each zone
//! (`createLocalBusKNRs.awk`) are not built.

use serde::{Deserialize, Serialize};

use crate::classes::PathClass;
use crate::notice::TransitNotice;
use crate::timetable::Timetable;
use crate::walk::{WalkLink, WalkParams, Zone, haversine_m, near_pairs};

/// 40 minutes: TM1's `maxtime = 40` for park-and-ride links
/// (BuildTransitNetworks.job, step 2).
pub const DEFAULT_MAX_DRIVE_MIN: f64 = 40.0;

/// 2 lots per zone and kind of lot: TM1's `KEEP_PNRS=2` (Select_PNRs.awk).
pub const DEFAULT_LOTS_PER_KIND: usize = 2;

/// 8,047 m (5 miles): a lot or station farther than this from every zone
/// point is left out, because the drive to it is measured to the nearest
/// zone point and would be understated by that much. This program's choice.
pub const DEFAULT_MAX_LOT_ZONE_M: f64 = 8_046.72;

/// Source of the TM1 rules, read 2026-11-16.
pub const TM1_DRIVE_ACCESS_SOURCE: &str = "MTC Travel Model One, model-files/scripts/skims/\
     BuildTransitNetworks.job (step 2 \"pnr mode = 2 lotmode = 4 oneway = y maxtime = 40\", step 3 \
     reversed egress links, step 5 \"select two best park and ride locations for each mode\"), \
     Select_PNRs.awk (KEEP_PNRS=2, by distance), PrepHwyNet.job (PNR_TIME = CTIM), and \
     TransitSkims.job (token_drivelinks_* per path; mw[6] = time(3,4,5), mw[8] = time(2,7), \
     mw[9] = dist(2,7)), github.com/BayAreaMetro/travel-model-one (master branch), read 2026-11-16";

/// A park-and-ride lot from public data, as the caller found it (for
/// example an OpenStreetMap `amenity=parking` with `park_ride=yes`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParkRideLot {
    /// Stable ID, for example `osm:way/123456`.
    pub id: String,
    pub name: String,
    pub lon: f64,
    pub lat: f64,
    /// Spaces, when the source states them. Not used to limit demand.
    pub capacity: Option<u32>,
    /// Where the lot comes from, for the planner.
    pub source: String,
}

/// Settings for drive access.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DriveParams {
    /// Longest drive to a lot, minutes ([`DEFAULT_MAX_DRIVE_MIN`]).
    pub max_drive_min: f64,
    /// Lots kept per zone and kind of lot ([`DEFAULT_LOTS_PER_KIND`]).
    pub lots_per_kind: usize,
    /// Lots farther than this from every zone point are left out
    /// ([`DEFAULT_MAX_LOT_ZONE_M`]).
    pub max_lot_zone_m: f64,
    /// Treat every stop of an express bus, light rail, ferry, heavy rail, or
    /// commuter rail route as a station a rider can be driven to.
    pub stations: bool,
}

impl Default for DriveParams {
    fn default() -> Self {
        Self {
            max_drive_min: DEFAULT_MAX_DRIVE_MIN,
            lots_per_kind: DEFAULT_LOTS_PER_KIND,
            max_lot_zone_m: DEFAULT_MAX_LOT_ZONE_M,
            stations: true,
        }
    }
}

/// The road skim drive access reads: zone to zone, in the order of the
/// zones given to the skimmer, row-major by origin.
#[derive(Clone, Copy, Debug)]
pub struct RoadSkim<'a> {
    /// Minutes; a value that is not finite means no road path.
    pub time_min: &'a [f64],
    /// Miles along the same paths.
    pub distance_mi: &'a [f64],
    /// What the skim is, for the notice: for example "free-flow car times
    /// from the run's road network".
    pub label: &'a str,
}

/// What kind of place a lot is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LotKind {
    /// A park-and-ride lot from the caller's list.
    ParkAndRide,
    /// A stop of a premium route (express bus, light rail, ferry, heavy
    /// rail, commuter rail).
    Station,
}

/// A lot or station drive access can use.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lot {
    pub id: String,
    pub name: String,
    pub kind: LotKind,
    pub lon: f64,
    pub lat: f64,
    pub capacity: Option<u32>,
    pub source: String,
    /// Index of the zone whose point is nearest; the drive is measured to it.
    pub zone: u32,
    pub zone_id: i64,
    /// Meters from the lot to that zone's point, in a straight line.
    pub zone_m: f64,
    /// Classes of the routes that board within walking distance (`LOC` ...
    /// `COM`): the kinds of lot this is.
    pub classes: Vec<PathClass>,
    /// Stops within walking distance, sorted by stop.
    pub stops: Vec<WalkLink>,
}

/// One drive link from a zone to a stop by way of a lot (access), or from a
/// stop to a zone by way of a lot (egress).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DriveLink {
    pub stop: u32,
    /// Drive plus walk, whole seconds: what the router charges.
    pub seconds: u32,
    pub drive_s: u32,
    pub drive_mi: f64,
    /// Walk between the lot and the stop, seconds.
    pub walk_s: u32,
    /// Index into [`DriveAccess::lots`].
    pub lot: u32,
}

/// Drive access links for one set of zones.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DriveAccess {
    pub lots: Vec<Lot>,
    /// (lot ID and name, why it is not used).
    pub dropped: Vec<(String, String)>,
    pub params: DriveParams,
    /// Longest walk between a lot and a stop, walking meters.
    pub lot_walk_m: f64,
    pub road_label: String,
    /// `[class][zone]`: the drive access links, sorted by stop, one per stop
    /// (the shortest drive plus walk).
    pub access: Vec<Vec<Vec<DriveLink>>>,
    /// `[class][zone]`: the drive egress links (stop, lot, drive home).
    pub egress: Vec<Vec<Vec<DriveLink>>>,
    /// The same links as walking-table rows, for the router.
    pub(crate) access_rows: Vec<Vec<Vec<WalkLink>>>,
    pub(crate) egress_rows: Vec<Vec<Vec<WalkLink>>>,
    pub notices: Vec<TransitNotice>,
}

/// A place before it is checked: (ID, name, kind, longitude, latitude,
/// capacity, source).
type Candidate = (String, String, LotKind, f64, f64, Option<u32>, String);

/// Position of a class in [`PathClass::ALL`].
pub(crate) fn class_ix(c: PathClass) -> usize {
    PathClass::ALL.iter().position(|x| *x == c).expect("class")
}

/// The kinds of lot a class reads (TransitSkims.job `token_drivelinks_*`:
/// path 1 commuter rail reads commuter rail lots; path 2 heavy rail adds
/// heavy rail; path 3 express bus adds express bus; paths 4 and 5 read all).
/// Local bus lots are this program's addition, for local bus only.
pub fn lot_kinds_read(c: PathClass) -> &'static [PathClass] {
    use PathClass::*;
    match c {
        Com => &[Com],
        Hvy => &[Hvy, Com],
        Exp => &[Exp, Hvy, Com],
        Lrf => &[Lrf, Exp, Hvy, Com],
        Loc => &[Loc, Lrf, Exp, Hvy, Com],
    }
}

fn to_rows(v: &[Vec<Vec<DriveLink>>]) -> Vec<Vec<Vec<WalkLink>>> {
    v.iter()
        .map(|zs| {
            zs.iter()
                .map(|ls| {
                    ls.iter()
                        .map(|l| WalkLink {
                            stop: l.stop,
                            seconds: l.seconds,
                            meters: 0.0,
                        })
                        .collect()
                })
                .collect()
        })
        .collect()
}

/// Keeps the better link per stop: less drive plus walk, then less drive,
/// then the lower lot index.
fn keep_best(mut v: Vec<DriveLink>) -> Vec<DriveLink> {
    v.sort_by(|a, b| {
        a.stop
            .cmp(&b.stop)
            .then(a.seconds.cmp(&b.seconds))
            .then(a.drive_s.cmp(&b.drive_s))
            .then(a.lot.cmp(&b.lot))
    });
    v.dedup_by_key(|l| l.stop);
    v
}

impl DriveAccess {
    /// Builds the lots and links. `zones` are the skim zones, `walk` the
    /// walking settings (a lot reaches the stops within the zone access
    /// limit), and `road` a zone-to-zone road skim in zone order.
    pub fn build(
        tt: &Timetable,
        zones: &[Zone],
        walk: &WalkParams,
        lots_in: &[ParkRideLot],
        road: RoadSkim<'_>,
        params: &DriveParams,
    ) -> DriveAccess {
        let n = zones.len();
        let ns = tt.stops.len();
        // Classes boarding at each stop.
        let mut stop_classes: Vec<Vec<PathClass>> = vec![Vec::new(); ns];
        for p in &tt.patterns {
            for (pos, &s) in p.stops.iter().enumerate() {
                if p.board[pos] {
                    stop_classes[s as usize].push(tt.routes[p.route_at[pos] as usize].class);
                }
            }
        }
        for v in stop_classes.iter_mut() {
            v.sort();
            v.dedup();
        }
        // Candidate places: the caller's lots, then stations.
        let mut cands: Vec<Candidate> = lots_in
            .iter()
            .map(|l| {
                (
                    l.id.clone(),
                    l.name.clone(),
                    LotKind::ParkAndRide,
                    l.lon,
                    l.lat,
                    l.capacity,
                    l.source.clone(),
                )
            })
            .collect();
        if params.stations {
            for (s, cl) in stop_classes.iter().enumerate() {
                if cl.iter().any(|c| *c != PathClass::Loc) {
                    let st = &tt.stops[s];
                    let feed = tt
                        .feed_ids
                        .get(st.feed as usize)
                        .cloned()
                        .unwrap_or_default();
                    cands.push((
                        format!("station:{feed}:{}", st.stop_id),
                        st.name.clone(),
                        LotKind::Station,
                        st.lon,
                        st.lat,
                        None,
                        format!("GTFS stop {} of feed {feed}", st.stop_id),
                    ));
                }
            }
        }
        let pts: Vec<(f64, f64)> = cands.iter().map(|c| (c.3, c.4)).collect();
        let stop_pts: Vec<(f64, f64)> = tt.stops.iter().map(|s| (s.lon, s.lat)).collect();
        let reach = near_pairs(&pts, &stop_pts, walk.max_access_m / walk.circuity);
        let mut lots = Vec::new();
        let mut dropped = Vec::new();
        for (i, c) in cands.into_iter().enumerate() {
            let label = format!(
                "{} ({})",
                c.0,
                if c.1.is_empty() { "no name" } else { &c.1 }
            );
            // Nearest zone point.
            let mut best: Option<(f64, usize)> = None;
            for (z, zz) in zones.iter().enumerate() {
                let d = haversine_m(c.3, c.4, zz.lon, zz.lat);
                if best.is_none_or(|b| d < b.0) {
                    best = Some((d, z));
                }
            }
            let Some((zone_m, z)) = best else { continue };
            if zone_m > params.max_lot_zone_m {
                dropped.push((
                    label,
                    format!(
                        "{:.1} miles from the nearest zone point, beyond the {:.1}-mile limit",
                        zone_m / crate::walk::METERS_PER_MILE,
                        params.max_lot_zone_m / crate::walk::METERS_PER_MILE
                    ),
                ));
                continue;
            }
            let stops: Vec<WalkLink> = reach[i]
                .iter()
                .map(|&(s, d)| {
                    let meters = d * walk.circuity;
                    WalkLink {
                        stop: s,
                        seconds: (meters / walk.speed_mps).round() as u32,
                        meters,
                    }
                })
                .collect();
            let mut classes: Vec<PathClass> = stops
                .iter()
                .flat_map(|l| stop_classes[l.stop as usize].iter().copied())
                .collect();
            classes.sort();
            classes.dedup();
            if classes.is_empty() {
                dropped.push((
                    label,
                    "no stop with a scheduled boarding is within walking distance".into(),
                ));
                continue;
            }
            lots.push(Lot {
                id: c.0,
                name: c.1,
                kind: c.2,
                lon: c.3,
                lat: c.4,
                capacity: c.5,
                source: c.6,
                zone: z as u32,
                zone_id: zones[z].id,
                zone_m,
                classes,
                stops,
            });
        }

        // Lots kept per zone and kind (TM1: two nearest by distance).
        let max_s = params.max_drive_min * 60.0;
        let cell = |a: usize, b: usize| a * n + b;
        let usable = |t: f64| t.is_finite() && t * 60.0 <= max_s;
        // kept[z][kind] = lot indices.
        let mut kept: Vec<Vec<Vec<u32>>> = vec![vec![Vec::new(); PathClass::ALL.len()]; n];
        for (z, kz) in kept.iter_mut().enumerate() {
            for (ki, &kind) in PathClass::ALL.iter().enumerate() {
                let mut c: Vec<(f64, u32)> = lots
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| l.classes.contains(&kind))
                    .filter(|(_, l)| usable(road.time_min[cell(z, l.zone as usize)]))
                    .map(|(i, l)| (road.distance_mi[cell(z, l.zone as usize)], i as u32))
                    .filter(|(d, _)| d.is_finite())
                    .collect();
                c.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                if c.is_empty() || params.lots_per_kind == 0 {
                    continue;
                }
                let limit = c[(params.lots_per_kind - 1).min(c.len() - 1)].0;
                kz[ki] = c
                    .into_iter()
                    .take_while(|x| x.0 <= limit)
                    .map(|x| x.1)
                    .collect();
            }
        }
        let secs = |t: f64| (t * 60.0).round() as u32;
        let mut access = Vec::new();
        let mut egress = Vec::new();
        for &class in &PathClass::ALL {
            let kinds = lot_kinds_read(class);
            let mut acc = Vec::with_capacity(n);
            let mut egr = Vec::with_capacity(n);
            for (z, kz) in kept.iter().enumerate() {
                let mut ls: Vec<u32> = kinds
                    .iter()
                    .flat_map(|k| kz[class_ix(*k)].iter().copied())
                    .collect();
                ls.sort_unstable();
                ls.dedup();
                let mut a = Vec::new();
                let mut e = Vec::new();
                for &li in &ls {
                    let lot = &lots[li as usize];
                    let lz = lot.zone as usize;
                    let (ta, da) = (road.time_min[cell(z, lz)], road.distance_mi[cell(z, lz)]);
                    let (te, de) = (road.time_min[cell(lz, z)], road.distance_mi[cell(lz, z)]);
                    for w in &lot.stops {
                        if usable(ta) {
                            let ds = secs(ta);
                            a.push(DriveLink {
                                stop: w.stop,
                                seconds: ds + w.seconds,
                                drive_s: ds,
                                drive_mi: da,
                                walk_s: w.seconds,
                                lot: li,
                            });
                        }
                        if usable(te) && de.is_finite() {
                            let ds = secs(te);
                            e.push(DriveLink {
                                stop: w.stop,
                                seconds: ds + w.seconds,
                                drive_s: ds,
                                drive_mi: de,
                                walk_s: w.seconds,
                                lot: li,
                            });
                        }
                    }
                }
                acc.push(keep_best(a));
                egr.push(keep_best(e));
            }
            access.push(acc);
            egress.push(egr);
        }
        let mut d = DriveAccess {
            access_rows: to_rows(&access),
            egress_rows: to_rows(&egress),
            lots,
            dropped,
            params: params.clone(),
            lot_walk_m: walk.max_access_m,
            road_label: road.label.to_string(),
            access,
            egress,
            notices: Vec::new(),
        };
        d.notices = d.make_notices(n, lots_in.len());
        d
    }

    /// Drive access links of `class` from zone `z`.
    pub fn access_links(&self, class: PathClass, z: usize) -> &[DriveLink] {
        &self.access[class_ix(class)][z]
    }

    /// Drive egress links of `class` to zone `z`.
    pub fn egress_links(&self, class: PathClass, z: usize) -> &[DriveLink] {
        &self.egress[class_ix(class)][z]
    }

    /// Zones with at least one drive access link for `class`.
    pub fn zones_with_access(&self, class: PathClass) -> usize {
        self.access[class_ix(class)]
            .iter()
            .filter(|v| !v.is_empty())
            .count()
    }

    fn make_notices(&self, n: usize, given: usize) -> Vec<TransitNotice> {
        let p = &self.params;
        let mut v = Vec::new();
        let pnr = self
            .lots
            .iter()
            .filter(|l| l.kind == LotKind::ParkAndRide)
            .count();
        let st = self.lots.len() - pnr;
        v.push(
            TransitNotice::info(
                "drive-access",
                format!(
                    "Drive access to transit (DRV_*_WLK_* going out, WLK_*_DRV_* coming home) uses \
                     {pnr} park-and-ride lot(s) of the {given} given and {st} station(s) (stops \
                     of express bus, light rail, ferry, heavy rail, or commuter rail routes). A \
                     zone may drive to a lot within {:.0} minutes. For each zone and each kind of \
                     lot, the {} nearest lots by drive distance are kept (ties kept). A lot's \
                     kinds are the classes of the routes that board within walking distance of \
                     it ({:.2} miles); commuter rail reads commuter rail lots, heavy rail adds \
                     heavy rail lots, express bus adds express bus lots, and light rail, ferry, \
                     and local bus read every premium lot, as in TM1. Drive times and distances \
                     come from {} and are the same in every period; TM1 uses each period's \
                     congested times. The walk between the lot and the stop is walk other time \
                     (WAUX). DTIM and DDIST are the drive alone.",
                    p.max_drive_min,
                    p.lots_per_kind,
                    self.lot_walk_m / crate::walk::METERS_PER_MILE,
                    self.road_label
                ),
            )
            .with_source(TM1_DRIVE_ACCESS_SOURCE),
        );
        v.push(TransitNotice::info(
            "drive-access",
            format!(
                "The drive to a lot is the road skim's time and distance to the zone whose point \
                 is nearest the lot, so a lot is reached as if it stood at that point; a lot or \
                 station more than {:.1} miles from every zone point is left out. A lot served \
                 only by local bus is used for local bus, which TM1 has no lots for. TM1's \
                 kiss-and-ride links to local bus stops near each zone (createLocalBusKNRs.awk) \
                 are not built, so drive to local bus means a park-and-ride lot or a station. \
                 Lot capacity does not limit use. These are this program's choices.",
                p.max_lot_zone_m / crate::walk::METERS_PER_MILE
            ),
        ));
        if !self.dropped.is_empty() {
            let list: Vec<String> = self
                .dropped
                .iter()
                .map(|(l, why)| format!("{l}: {why}"))
                .collect();
            v.push(TransitNotice::info(
                "drive-access",
                format!(
                    "{} lot(s) or station(s) are not used: {}.",
                    self.dropped.len(),
                    list.join("; ")
                ),
            ));
        }
        if self.lots.is_empty() {
            v.push(TransitNotice::warning(
                "drive-access",
                format!(
                    "No park-and-ride lot or station with transit service in walking distance was \
                     found for the {n} zones, so every DRV_*_WLK_* and WLK_*_DRV_* skim stays 0 \
                     and drive to transit is never available. {}",
                    if given == 0 {
                        "No park-and-ride lot was given (OpenStreetMap has none tagged \
                         park_ride in the region), and no route is express bus or rail."
                    } else {
                        "None of the lots given is near a stop with service."
                    }
                ),
            ));
        } else {
            let by_class: Vec<String> = PathClass::ALL
                .iter()
                .map(|c| format!("{} {}", c.code(), self.zones_with_access(*c)))
                .collect();
            v.push(TransitNotice::info(
                "drive-access",
                format!(
                    "Zones with a lot or station within {:.0} minutes' drive, by class (of {n}): \
                     {}.",
                    p.max_drive_min,
                    by_class.join(", ")
                ),
            ));
        }
        v
    }
}
