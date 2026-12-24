//! Traffic volumes: model daily link volumes against HPMS AADT.
//!
//! **Matching HPMS sections to model links.** HPMS and OpenStreetMap draw
//! the same roads with different lines, and HPMS draws a divided highway
//! once (the inventory direction) with a two-way AADT, where OpenStreetMap
//! draws each carriageway as a one-way road. So each HPMS section is
//! sampled at points every [`MatchOptions::spacing_m`] along its line, and
//! at each point:
//!
//! 1. The nearest model road link (connectors excluded) within
//!    [`MatchOptions::radius_m`] whose direction is within
//!    [`MatchOptions::max_angle_deg`] of the HPMS line is found. A link of a
//!    facility class that does not fit the HPMS functional system is
//!    penalized by [`MatchOptions::class_penalty_m`], so a parallel road of
//!    the right class wins over a closer road of the wrong class.
//! 2. For a two-way HPMS section (facility type 2): a two-way link gives
//!    both directions' volume. A one-way link must be paired with a one-way
//!    link running the other way within [`MatchOptions::pair_radius_m`] (the
//!    other carriageway); the point's volume is the sum. Separate bridges and
//!    wide medians put the two sides farther apart, so with no partner there
//!    the search goes on to [`MatchOptions::wide_pair_radius_m`], among
//!    links of the same class that share the road's number or name. With no
//!    partner the point is unmatched.
//! 3. For a one-way HPMS section or a ramp (facility types 1 and 4): the
//!    link must be one-way, and its volume is used. A two-way link leaves the
//!    point unmatched, because the HPMS count is for one direction only.
//!    Where one-way links running both ways lie about equally near (within
//!    [`MatchOptions::direction_margin_m`]), the point is unmatched: the HPMS
//!    line does not say which way its traffic runs.
//! 4. A ramp count is compared only with a ramp. A point of an HPMS ramp
//!    whose nearest link is a freeway or expressway carriageway is unmatched
//!    (the HPMS ramp line often starts beside the mainline before the model's
//!    ramp link does), so freeway volume never enters a ramp's figure.
//! 5. A point on a link outside the connected network
//!    ([`ModelLink::assignable`] false) is unmatched: assignment can put no
//!    traffic there, so a volume of zero would say nothing about the model.
//!
//! A section is matched when at least [`MatchOptions::min_point_share`] of
//! its points match; its model volume is the mean over matched points
//! (points are evenly spaced, so this is a length-weighted mean). The
//! facility class check (does the matched link's class fit the HPMS
//! functional system?) is reported, not used to accept or reject a match.
//!
//! **Count sections.** HPMS splits a road wherever any attribute changes,
//! so one count often covers many sections. Consecutive sections of the same
//! route, facility type, functional system, and AADT are merged into one
//! count section, and the measures count each count section once. A count section is compared when
//! at least half its length matched.
//!
//! These distances and shares are engineering choices for this app, not
//! published values. Unmatched sections are reported with their reason and
//! never counted as agreement.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use tm_data::hpms::{HpmsRegion, HpmsSection};
use tm_data::region::LonLat;

use crate::guidelines::{
    self, CAUTIONS, VOLUME_GROUPS, fclass_group, volume_group, volume_group_label,
};
use crate::report::{Cell, Comparison, SourceNote, Table, Unit, pct, thousands};

/// Facility class of a model link (the classes of `tm-roadnet`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LinkClass {
    Freeway,
    Expressway,
    Ramp,
    Arterial,
    Collector,
    Local,
    Connector,
}

impl LinkClass {
    pub fn label(self) -> &'static str {
        match self {
            LinkClass::Freeway => "freeway",
            LinkClass::Expressway => "expressway",
            LinkClass::Ramp => "ramp",
            LinkClass::Arterial => "arterial",
            LinkClass::Collector => "collector",
            LinkClass::Local => "local",
            LinkClass::Connector => "connector",
        }
    }
}

/// One model road link with its daily volume.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelLink {
    pub id: i64,
    pub class: LinkClass,
    /// True when the link carries traffic only from its first to its last
    /// geometry point.
    pub one_way: bool,
    /// From the A node to the B node.
    pub geometry: Vec<LonLat>,
    /// Daily vehicles from A to B and from B to A (0 on one-way links).
    pub daily_ab: f64,
    pub daily_ba: f64,
    /// True when OpenStreetMap tags the way as a `*_link`: a ramp or a slip
    /// road. A one-way link road fits an HPMS ramp whatever its class.
    pub link_road: bool,
    /// False when assignment can put no traffic on the link because it lies
    /// outside the connected network (the `core` flag of `tm-roadnet`): a
    /// stub at the edge of the extract, such as a freeway carriageway between
    /// the last interchange and the region boundary. A count on such a link
    /// is left out and listed, not compared with a volume of zero.
    pub assignable: bool,
    /// The road's route numbers and name ([`tm_roadnet::road_ids`]); empty
    /// for a road with neither.
    pub road_ids: BTreeSet<String>,
}

/// Turns `tm-roadnet`'s car links and period assignments into model links
/// with daily vehicles (summed over vehicle classes and periods, not PCE).
pub fn links_from_roadnet(
    net: &tm_roadnet::RoadNetwork,
    periods: &[tm_roadnet::PeriodAssignment],
) -> Vec<ModelLink> {
    let mut vol: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
    for p in periods {
        for l in &p.links {
            let e = vol.entry(l.link_id).or_default();
            e.0 += l.ab_by_class.iter().sum::<f64>();
            e.1 += l.ba_by_class.iter().filter(|v| v.is_finite()).sum::<f64>();
        }
    }
    net.car
        .links
        .iter()
        .map(|l| {
            let (ab, ba) = vol.get(&l.id).copied().unwrap_or((0.0, 0.0));
            ModelLink {
                id: l.id,
                class: match l.class {
                    tm_roadnet::FacilityClass::Freeway => LinkClass::Freeway,
                    tm_roadnet::FacilityClass::Expressway => LinkClass::Expressway,
                    tm_roadnet::FacilityClass::Ramp => LinkClass::Ramp,
                    tm_roadnet::FacilityClass::Arterial => LinkClass::Arterial,
                    tm_roadnet::FacilityClass::Collector => LinkClass::Collector,
                    tm_roadnet::FacilityClass::Local => LinkClass::Local,
                    tm_roadnet::FacilityClass::Connector => LinkClass::Connector,
                },
                one_way: !l.two_way(),
                geometry: l.geometry.clone(),
                daily_ab: ab,
                daily_ba: ba,
                link_road: l.highway.ends_with("_link"),
                assignable: l.core,
                road_ids: tm_roadnet::road_ids(l.route_ref.as_deref(), l.name.as_deref()),
            }
        })
        .collect()
}

/// Matching settings. The defaults are this app's engineering choices.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MatchOptions {
    /// Distance between sample points along an HPMS section, meters.
    pub spacing_m: f64,
    /// Points closer than this to a section end are not used, meters (the
    /// lines of crossing roads meet there).
    pub end_margin_m: f64,
    /// Search radius for the nearest link, meters.
    pub radius_m: f64,
    /// Search radius for the other carriageway of a divided road, meters.
    pub pair_radius_m: f64,
    /// Search radius for the other carriageway where none is within
    /// [`MatchOptions::pair_radius_m`], among links of the same class with
    /// the same route number or name, meters.
    pub wide_pair_radius_m: f64,
    /// Largest angle between the HPMS line and a link, degrees.
    pub max_angle_deg: f64,
    /// Added to the distance of a link whose class does not fit, meters.
    pub class_penalty_m: f64,
    /// Share of a section's points that must match.
    pub min_point_share: f64,
    /// For a road HPMS counts in one direction: when a one-way link running
    /// the other way lies within this many meters of being as close as the
    /// nearest one, the point is left unmatched, because the HPMS line does
    /// not say which way its traffic runs.
    pub direction_margin_m: f64,
}

impl Default for MatchOptions {
    fn default() -> Self {
        MatchOptions {
            spacing_m: 20.0,
            end_margin_m: 10.0,
            radius_m: 25.0,
            pair_radius_m: 60.0,
            wide_pair_radius_m: 300.0,
            max_angle_deg: 30.0,
            class_penalty_m: 15.0,
            min_point_share: 0.6,
            direction_margin_m: 5.0,
        }
    }
}

/// Why a section did not match.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Unmatched {
    /// No model road within the radius running the same way.
    NoLinkNearby,
    /// A one-way model link with no opposite carriageway, on a road HPMS
    /// counts in both directions.
    OneCarriageway,
    /// A two-way model link on a road HPMS counts in one direction.
    DirectionDiffers,
    /// Some points matched, fewer than the required share.
    TooFewPoints,
    /// The section has no usable line.
    NoGeometry,
    /// An HPMS ramp whose only nearby model road is a freeway or expressway
    /// carriageway: the model has no ramp there to compare.
    RampNotInModel,
    /// The model road is outside the connected network, so assignment can
    /// put no traffic on it.
    NotInConnectedNetwork,
    /// One-way model links running both ways lie about equally near a road
    /// HPMS counts in one direction.
    DirectionUnclear,
}

impl Unmatched {
    pub fn label(self) -> &'static str {
        match self {
            Unmatched::NoLinkNearby => "no model road nearby running the same way",
            Unmatched::OneCarriageway => {
                "model has one one-way carriageway where HPMS counts both directions"
            }
            Unmatched::DirectionDiffers => "model road is two-way where HPMS counts one direction",
            Unmatched::TooFewPoints => "too few points along the section matched",
            Unmatched::NoGeometry => "the HPMS section has no usable line",
            Unmatched::RampNotInModel => "the model has no ramp here, only the freeway beside it",
            Unmatched::NotInConnectedNetwork => {
                "the model road is outside the connected network and can carry no assigned traffic"
            }
            Unmatched::DirectionUnclear => {
                "one-way model roads run both ways beside a road HPMS counts in one direction"
            }
        }
    }
}

/// The match of one HPMS section.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SectionMatch {
    #[serde(default)]
    pub layer: HpmsLayer,
    pub objectid: i64,
    pub route_id: String,
    pub f_system: u8,
    pub facility_type: u8,
    pub aadt: i64,
    /// Trucks (single-unit plus combination AADT) where both are reported.
    pub trucks: Option<i64>,
    pub length_mi: f64,
    pub points: usize,
    pub matched_points: usize,
    /// Mean model daily volume over matched points, when matched.
    pub model_volume: Option<f64>,
    pub unmatched: Option<Unmatched>,
    /// The model link matched at the most points.
    pub main_link: Option<i64>,
    pub main_link_class: Option<LinkClass>,
    /// Whether the main link's class fits the HPMS functional system.
    pub class_fits: Option<bool>,
}

/// ArcGIS object IDs are unique within a state service and release only.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HpmsLayer {
    pub state_fips: String,
    pub year: u16,
}

impl From<&tm_data::hpms::HpmsState> for HpmsLayer {
    fn from(state: &tm_data::hpms::HpmsState) -> Self {
        Self {
            state_fips: state.state.code().to_string(),
            year: state.data_year,
        }
    }
}

/// The source of a count used directly in demand. The road and value
/// guard against a revised layer that reuses an object ID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputCount {
    pub layer: HpmsLayer,
    pub objectid: i64,
    pub route_id: String,
    pub aadt: i64,
}

/// A count section: consecutive HPMS sections of one route, facility type,
/// and functional system with one count.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CountSection {
    #[serde(default)]
    pub layer: HpmsLayer,
    /// None when original input identifiers are unavailable for comparison.
    #[serde(default)]
    pub direct_model_input: Option<bool>,
    pub route_id: String,
    pub f_system: u8,
    pub facility_type: u8,
    pub aadt: f64,
    pub length_mi: f64,
    pub matched_length_mi: f64,
    /// Length-weighted model volume over the matched parts.
    pub model_volume: Option<f64>,
    /// Truck and bus AADT, length-weighted over the sections that report it.
    pub trucks: Option<f64>,
    /// Miles of the count section that report truck AADT.
    pub trucks_length_mi: f64,
    pub sections: Vec<i64>,
}

impl CountSection {
    pub fn compared(&self) -> bool {
        self.model_volume.is_some() && self.matched_length_mi >= 0.5 * self.length_mi
    }
}

/// Whether a model class fits an HPMS functional system and facility type.
pub fn class_fits(f_system: u8, facility_type: u8, class: LinkClass) -> bool {
    use LinkClass::*;
    if facility_type == 4 {
        return class == Ramp;
    }
    match f_system {
        1 => matches!(class, Freeway),
        2 => matches!(class, Freeway | Expressway | Arterial),
        3 => matches!(class, Expressway | Arterial),
        4 => matches!(class, Arterial | Collector),
        5 => matches!(class, Collector | Arterial | Local),
        6 => matches!(class, Collector | Local),
        _ => matches!(class, Local | Collector),
    }
}

/// Whether a model link fits an HPMS functional system and facility type.
/// A ramp (facility type 4) fits a link of class ramp, and also any one-way
/// `*_link` road: OpenStreetMap tags the ramps of a road that is not a
/// motorway or trunk road as `primary_link` or `secondary_link`, which the
/// network builder gives the class of the road they serve.
pub fn link_fits(f_system: u8, facility_type: u8, link: &ModelLink) -> bool {
    if facility_type == 4 {
        link.class == LinkClass::Ramp || (link.one_way && link.link_road)
    } else {
        class_fits(f_system, facility_type, link.class)
    }
}

// ------------------------------------------------------------- geometry

/// A local flat projection in meters around a center point.
#[derive(Clone, Copy, Debug)]
struct Proj {
    lon0: f64,
    lat0: f64,
    kx: f64,
    ky: f64,
}

impl Proj {
    fn new(lon0: f64, lat0: f64) -> Proj {
        // Mean Earth radius 6,371,008.8 m.
        let r = 6_371_008.8f64;
        let ky = r * std::f64::consts::PI / 180.0;
        Proj {
            lon0,
            lat0,
            kx: ky * libm_cos(lat0.to_radians()),
            ky,
        }
    }
    fn xy(&self, p: LonLat) -> (f64, f64) {
        ((p.lon - self.lon0) * self.kx, (p.lat - self.lat0) * self.ky)
    }
}

/// `cos` from the software math library, identical on every platform.
fn libm_cos(x: f64) -> f64 {
    libm::cos(x)
}

type Seg = ((f64, f64), (f64, f64));

/// Closest point on a segment: (distance, unit direction of the segment).
fn seg_dist(p: (f64, f64), s: Seg) -> (f64, (f64, f64)) {
    let (a, b) = s;
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (cx, cy) = (a.0 + t * dx, a.1 + t * dy);
    let d = ((p.0 - cx) * (p.0 - cx) + (p.1 - cy) * (p.1 - cy)).sqrt();
    let len = len2.sqrt();
    let dir = if len > 0.0 {
        (dx / len, dy / len)
    } else {
        (0.0, 0.0)
    };
    (d, dir)
}

/// A grid of link segments for nearest-link searches.
struct Grid {
    cell: f64,
    cells: BTreeMap<(i64, i64), Vec<(usize, Seg)>>,
}

impl Grid {
    fn new(links: &[(usize, Vec<(f64, f64)>)], cell: f64) -> Grid {
        let mut cells: BTreeMap<(i64, i64), Vec<(usize, Seg)>> = BTreeMap::new();
        for (li, pts) in links {
            for w in pts.windows(2) {
                let s = (w[0], w[1]);
                let (x0, x1) = (w[0].0.min(w[1].0), w[0].0.max(w[1].0));
                let (y0, y1) = (w[0].1.min(w[1].1), w[0].1.max(w[1].1));
                for cx in (x0 / cell).floor() as i64..=(x1 / cell).floor() as i64 {
                    for cy in (y0 / cell).floor() as i64..=(y1 / cell).floor() as i64 {
                        cells.entry((cx, cy)).or_default().push((*li, s));
                    }
                }
            }
        }
        Grid { cell, cells }
    }

    /// Every segment within `r` of `p`, as (link index, distance, direction).
    fn near(&self, p: (f64, f64), r: f64) -> Vec<(usize, f64, (f64, f64))> {
        let mut out: Vec<(usize, f64, (f64, f64))> = Vec::new();
        let (cx0, cx1) = (
            ((p.0 - r) / self.cell).floor() as i64,
            ((p.0 + r) / self.cell).floor() as i64,
        );
        let (cy0, cy1) = (
            ((p.1 - r) / self.cell).floor() as i64,
            ((p.1 + r) / self.cell).floor() as i64,
        );
        for cx in cx0..=cx1 {
            for cy in cy0..=cy1 {
                if let Some(v) = self.cells.get(&(cx, cy)) {
                    for (li, s) in v {
                        let (d, dir) = seg_dist(p, *s);
                        if d <= r {
                            out.push((*li, d, dir));
                        }
                    }
                }
            }
        }
        // Keep the nearest segment of each link, in a fixed order.
        out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        out.dedup_by_key(|x| x.0);
        out
    }
}

/// Sample points along a polyline (meters): position and unit direction.
fn samples(line: &[(f64, f64)], spacing: f64, margin: f64) -> Vec<((f64, f64), (f64, f64))> {
    let mut cum = vec![0.0];
    for w in line.windows(2) {
        let d =
            ((w[1].0 - w[0].0) * (w[1].0 - w[0].0) + (w[1].1 - w[0].1) * (w[1].1 - w[0].1)).sqrt();
        cum.push(cum.last().unwrap() + d);
    }
    let total = *cum.last().unwrap_or(&0.0);
    if total <= 0.0 {
        return Vec::new();
    }
    let stations: Vec<f64> = if total <= 2.0 * margin + spacing {
        vec![total / 2.0]
    } else {
        let usable = total - 2.0 * margin;
        // The small tolerance keeps a length that is a whole number of
        // spacings (after projection rounding) from losing a point.
        let n = (usable / spacing + 1e-6).floor() as usize + 1;
        let start = margin + (usable - (n - 1) as f64 * spacing) / 2.0;
        (0..n).map(|k| start + k as f64 * spacing).collect()
    };
    let mut out = Vec::with_capacity(stations.len());
    let mut j = 0;
    for s in stations {
        while j + 2 < cum.len() && cum[j + 1] < s {
            j += 1;
        }
        let seg_len = cum[j + 1] - cum[j];
        let t = if seg_len > 0.0 {
            (s - cum[j]) / seg_len
        } else {
            0.0
        };
        let (a, b) = (line[j], line[j + 1]);
        let dir = if seg_len > 0.0 {
            ((b.0 - a.0) / seg_len, (b.1 - a.1) / seg_len)
        } else {
            (0.0, 0.0)
        };
        out.push(((a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1)), dir));
    }
    out
}

// ------------------------------------------------------------- matching

struct Prepared<'a> {
    links: &'a [ModelLink],
    grid: Grid,
}

/// Matches every HPMS section that carries a count (AADT above zero on
/// facility types 1, 2, and 4).
pub fn match_sections(
    links: &[ModelLink],
    hpms: &HpmsRegion,
    opts: &MatchOptions,
) -> Vec<SectionMatch> {
    let secs: Vec<_> = hpms
        .states
        .iter()
        .flat_map(|st| {
            let layer = HpmsLayer::from(st);
            st.counted().map(move |s| (layer.clone(), s))
        })
        .collect();
    // Projection center: mean of the sections' first points (fixed order).
    let (mut sx, mut sy, mut n) = (0.0, 0.0, 0.0);
    for (_, s) in &secs {
        if let Some(p) = s.paths.first().and_then(|p| p.first()) {
            sx += p.lon;
            sy += p.lat;
            n += 1.0;
        }
    }
    let proj = if n > 0.0 {
        Proj::new(sx / n, sy / n)
    } else {
        Proj::new(0.0, 0.0)
    };
    let projected: Vec<(usize, Vec<(f64, f64)>)> = links
        .iter()
        .enumerate()
        .filter(|(_, l)| l.class != LinkClass::Connector && l.geometry.len() >= 2)
        .map(|(i, l)| (i, l.geometry.iter().map(|p| proj.xy(*p)).collect()))
        .collect();
    let prep = Prepared {
        links,
        grid: Grid::new(&projected, 100.0),
    };
    secs.into_iter()
        .map(|(layer, s)| match_one(&prep, layer, s, &proj, opts))
        .collect()
}

/// Daily volume of a one-way link (it carries traffic A to B only).
fn one_way_volume(l: &ModelLink) -> f64 {
    l.daily_ab
}

fn match_one(
    prep: &Prepared,
    layer: HpmsLayer,
    s: &HpmsSection,
    proj: &Proj,
    o: &MatchOptions,
) -> SectionMatch {
    let f_system = s.f_system.unwrap_or(7);
    let ft = s.facility_type.unwrap_or(2);
    let trucks = match (s.aadt_single_unit, s.aadt_combination) {
        (Some(a), Some(b)) => Some(a + b),
        _ => None,
    };
    let mut out = SectionMatch {
        layer,
        objectid: s.objectid,
        route_id: s.route_id.clone(),
        f_system,
        facility_type: ft,
        aadt: s.aadt.unwrap_or(0),
        trucks,
        length_mi: s.section_length_mi.unwrap_or(0.0),
        points: 0,
        matched_points: 0,
        model_volume: None,
        unmatched: None,
        main_link: None,
        main_link_class: None,
        class_fits: None,
    };
    let mut pts = Vec::new();
    for path in &s.paths {
        let line: Vec<(f64, f64)> = path.iter().map(|p| proj.xy(*p)).collect();
        pts.extend(samples(&line, o.spacing_m, o.end_margin_m));
    }
    if pts.is_empty() {
        out.unmatched = Some(Unmatched::NoGeometry);
        return out;
    }
    out.points = pts.len();
    let cos_max = libm::cos(o.max_angle_deg.to_radians());
    let mut vols = Vec::new();
    let mut reasons: BTreeMap<Unmatched, usize> = BTreeMap::new();
    // Link ID to (points matched, index of the link).
    let mut link_hits: BTreeMap<i64, (usize, usize)> = BTreeMap::new();
    for (p, dir) in pts {
        // Candidates within a radius, with their alignment.
        let near = |r: f64| -> Vec<(usize, f64, f64)> {
            prep.grid
                .near(p, r)
                .into_iter()
                .filter_map(|(li, d, ldir)| {
                    let dot = dir.0 * ldir.0 + dir.1 * ldir.1;
                    (dot.abs() >= cos_max).then_some((li, d, dot))
                })
                .collect()
        };
        let cands = near(o.pair_radius_m.max(o.radius_m));
        let score = |li: usize, d: f64| {
            d + if link_fits(f_system, ft, &prep.links[li]) {
                0.0
            } else {
                o.class_penalty_m
            }
        };
        let best = cands.iter().filter(|c| c.1 <= o.radius_m).min_by(|a, b| {
            score(a.0, a.1)
                .total_cmp(&score(b.0, b.1))
                .then(a.0.cmp(&b.0))
        });
        let Some(&(li, d_best, dot)) = best else {
            *reasons.entry(Unmatched::NoLinkNearby).or_default() += 1;
            continue;
        };
        let l = &prep.links[li];
        let fast = |c: LinkClass| matches!(c, LinkClass::Freeway | LinkClass::Expressway);
        // A ramp count is never compared with a freeway carriageway. Where
        // the HPMS ramp line runs beside the mainline and the model's ramp
        // has not begun (or the model has no ramp), the point is unmatched.
        if ft == 4 && fast(l.class) {
            *reasons.entry(Unmatched::RampNotInModel).or_default() += 1;
            continue;
        }
        // A one-direction count beside one-way links running both ways: the
        // HPMS line does not say which way its traffic runs, so when the
        // other direction is about as near, the point is unmatched.
        if ft != 2
            && l.one_way
            && cands.iter().any(|c| {
                let r = &prep.links[c.0];
                c.0 != li
                    && r.one_way
                    && c.1 <= o.radius_m
                    && c.2.signum() != dot.signum()
                    && c.1 - d_best < o.direction_margin_m
                    && !(ft == 4 && fast(r.class))
            })
        {
            *reasons.entry(Unmatched::DirectionUnclear).or_default() += 1;
            continue;
        }
        // The volume, and whether every link behind it can carry traffic.
        let v = if ft == 2 {
            if !l.one_way {
                Some((l.daily_ab + l.daily_ba, l.assignable))
            } else {
                // The other carriageway: one-way, running the other way.
                let opposite = |c: &&(usize, f64, f64)| {
                    c.0 != li && prep.links[c.0].one_way && c.2.signum() != dot.signum()
                };
                let nearest = |a: &&(usize, f64, f64), b: &&(usize, f64, f64)| {
                    score(a.0, a.1)
                        .total_cmp(&score(b.0, b.1))
                        .then(a.0.cmp(&b.0))
                };
                // Route numbers, then names, in common. Two numbered roads
                // without a common number are not one road.
                let shared = |k: usize| {
                    let r = &prep.links[k];
                    let numbered = |s: &&String| s.starts_with("ref ");
                    let all = r.road_ids.intersection(&l.road_ids).count();
                    let numbers = r
                        .road_ids
                        .intersection(&l.road_ids)
                        .filter(numbered)
                        .count();
                    let differ = numbers == 0
                        && r.road_ids.iter().any(|s| numbered(&s))
                        && l.road_ids.iter().any(|s| numbered(&s));
                    if differ { (0, 0) } else { (numbers, all) }
                };
                let partner = cands
                    .iter()
                    .filter(opposite)
                    .min_by(nearest)
                    .copied()
                    .or_else(|| {
                        near(o.wide_pair_radius_m)
                            .iter()
                            .filter(opposite)
                            .filter(|c| {
                                let r = &prep.links[c.0];
                                r.class == l.class
                                    && !l.link_road
                                    && !r.link_road
                                    && shared(c.0) > (0, 0)
                            })
                            // The road with the most numbers in common.
                            .min_by(|a, b| shared(b.0).cmp(&shared(a.0)).then(nearest(a, b)))
                            .copied()
                    });
                match partner {
                    Some((pi, _, _)) => {
                        let p = &prep.links[pi];
                        Some((
                            one_way_volume(l) + one_way_volume(p),
                            l.assignable && p.assignable,
                        ))
                    }
                    None => {
                        *reasons.entry(Unmatched::OneCarriageway).or_default() += 1;
                        None
                    }
                }
            }
        } else if l.one_way {
            Some((one_way_volume(l), l.assignable))
        } else {
            *reasons.entry(Unmatched::DirectionDiffers).or_default() += 1;
            None
        };
        match v {
            Some((v, true)) => {
                vols.push(v);
                link_hits.entry(l.id).or_insert((0, li)).0 += 1;
            }
            Some((_, false)) => {
                *reasons.entry(Unmatched::NotInConnectedNetwork).or_default() += 1;
            }
            None => {}
        }
    }
    out.matched_points = vols.len();
    if let Some((id, (_, li))) = link_hits
        .iter()
        .max_by(|a, b| a.1.0.cmp(&b.1.0).then(b.0.cmp(a.0)))
    {
        let l = &prep.links[*li];
        out.main_link = Some(*id);
        out.main_link_class = Some(l.class);
        out.class_fits = Some(link_fits(f_system, ft, l));
    }
    if (vols.len() as f64) >= o.min_point_share * out.points as f64 && !vols.is_empty() {
        out.model_volume = Some(vols.iter().sum::<f64>() / vols.len() as f64);
    } else if vols.is_empty() {
        out.unmatched = Some(
            reasons
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
                .map(|(r, _)| *r)
                .unwrap_or(Unmatched::NoLinkNearby),
        );
    } else {
        out.unmatched = Some(Unmatched::TooFewPoints);
    }
    out
}

/// Merges consecutive sections of one route with the same facility type,
/// functional system, and AADT into count sections.
pub fn count_sections(matches: &[SectionMatch], hpms: &HpmsRegion) -> Vec<CountSection> {
    let geo: BTreeMap<_, _> = hpms
        .states
        .iter()
        .flat_map(|state| {
            let layer = HpmsLayer::from(state);
            state
                .sections
                .iter()
                .map(move |s| ((layer.clone(), s.objectid), (s.begin_point, s.end_point)))
        })
        .collect();
    let location = |m: &SectionMatch| geo.get(&(m.layer.clone(), m.objectid)).copied();
    let mut v: Vec<&SectionMatch> = matches.iter().collect();
    v.sort_by(|a, b| {
        let (ab, bb) = (
            location(a).map_or(0.0, |g| g.0),
            location(b).map_or(0.0, |g| g.0),
        );
        (&a.layer, &a.route_id, a.facility_type)
            .cmp(&(&b.layer, &b.route_id, b.facility_type))
            .then(ab.total_cmp(&bb))
            .then(a.objectid.cmp(&b.objectid))
    });
    let mut out: Vec<CountSection> = Vec::new();
    let mut last_end: Option<f64> = None;
    for m in v {
        let (b, e) = location(m).unwrap_or((f64::NAN, f64::NAN));
        let continues = out.last().is_some_and(|c| {
            c.layer == m.layer
                && c.route_id == m.route_id
                && c.facility_type == m.facility_type
                && c.f_system == m.f_system
                && c.aadt == m.aadt as f64
                && last_end.is_some_and(|le| (le - b).abs() < 0.001)
        });
        if !continues {
            out.push(CountSection {
                layer: m.layer.clone(),
                direct_model_input: None,
                route_id: m.route_id.clone(),
                f_system: m.f_system,
                facility_type: m.facility_type,
                aadt: m.aadt as f64,
                length_mi: 0.0,
                matched_length_mi: 0.0,
                model_volume: None,
                trucks: None,
                trucks_length_mi: 0.0,
                sections: Vec::new(),
            });
        }
        let c = out.last_mut().expect("pushed");
        c.length_mi += m.length_mi;
        c.sections.push(m.objectid);
        if let Some(t) = m.trucks {
            let prev = c.trucks.unwrap_or(0.0) * c.trucks_length_mi;
            c.trucks_length_mi += m.length_mi;
            c.trucks = Some(if c.trucks_length_mi > 0.0 {
                (prev + t as f64 * m.length_mi) / c.trucks_length_mi
            } else {
                t as f64
            });
        }
        if let Some(mv) = m.model_volume {
            let prev = c.model_volume.unwrap_or(0.0) * c.matched_length_mi;
            c.matched_length_mi += m.length_mi;
            c.model_volume = Some(if c.matched_length_mi > 0.0 {
                (prev + mv * m.length_mi) / c.matched_length_mi
            } else {
                mv
            });
        }
        last_end = Some(e);
    }
    out
}

/// The standard measures for a set of count sections.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Measures {
    pub n: usize,
    pub count_sum: f64,
    pub model_sum: f64,
    pub count_vmt: f64,
    pub model_vmt: f64,
    /// (model VMT - count VMT) / count VMT, percent.
    pub vmt_difference_pct: f64,
    /// FHWA 2010 formula: sqrt(sum (m - c)^2 / N) / (sum c / N) x 100.
    pub pct_rmse: f64,
    /// Pearson correlation of model volume and count.
    pub correlation: f64,
    /// Trucks as a percent of the count, over sections that report both
    /// truck AADTs.
    pub truck_share_pct: f64,
}

pub fn measures(cs: &[&CountSection]) -> Measures {
    let n = cs.len();
    let nf = n as f64;
    let (mut c, mut m, mut cv, mut mv, mut se) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
    let (mut tr, mut tr_base) = (0.0, 0.0);
    for s in cs {
        let mo = s.model_volume.unwrap_or(0.0);
        c += s.aadt;
        m += mo;
        cv += s.aadt * s.matched_length_mi;
        mv += mo * s.matched_length_mi;
        se += (mo - s.aadt) * (mo - s.aadt);
        sxx += mo * mo;
        syy += s.aadt * s.aadt;
        sxy += mo * s.aadt;
        if let Some(t) = s.trucks {
            tr += t;
            tr_base += s.aadt;
        }
    }
    let rmse = (se / nf).sqrt();
    let corr = if n >= 3 {
        (nf * sxy - m * c) / ((nf * sxx - m * m).sqrt() * (nf * syy - c * c).sqrt())
    } else {
        f64::NAN
    };
    Measures {
        n,
        count_sum: c,
        model_sum: m,
        count_vmt: cv,
        model_vmt: mv,
        vmt_difference_pct: 100.0 * (mv - cv) / cv,
        pct_rmse: 100.0 * rmse / (c / nf),
        correlation: corr,
        truck_share_pct: 100.0 * tr / tr_base,
    }
}

/// What the daily volumes on the model links stand for. AADT is a whole
/// day's traffic from every vehicle, so the comparison is made only when the
/// model volumes cover 24 hours for every household.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VolumeBasis {
    /// Labels of the assignment periods summed into the daily volume, for
    /// example `EA`, `AM`, `MD`, `PM`, `EV`.
    pub periods: Vec<String>,
    /// Hours of the day those periods cover together.
    pub hours: f64,
    /// True when the volumes stand for every household: the run simulated
    /// all of them, or a sampled run's trips were expanded by one over the
    /// sample rate before assignment.
    pub all_households: bool,
}

impl VolumeBasis {
    /// Why these volumes cannot be compared with AADT, if they cannot.
    pub fn problem(&self) -> Option<String> {
        let mut seen = std::collections::BTreeSet::new();
        if let Some(d) = self.periods.iter().find(|p| !seen.insert(p.as_str())) {
            return Some(format!(
                "the period {d} is listed twice, so its traffic would be counted twice"
            ));
        }
        if self.periods.is_empty() || (self.hours - 24.0).abs() > 1e-6 {
            return Some(format!(
                "the model volumes cover {} hours ({}), not a whole day, and HPMS counts are daily",
                self.hours,
                if self.periods.is_empty() {
                    "no periods".to_string()
                } else {
                    self.periods.join(", ")
                }
            ));
        }
        if !self.all_households {
            return Some(
                "the model volumes come from a sample of households and were not expanded to all of them".into(),
            );
        }
        None
    }
}

/// The distinct period labels of a set of assignments, or an error when one
/// appears twice (its volume would be summed twice by [`links_from_roadnet`]).
pub fn period_labels(
    periods: &[tm_roadnet::PeriodAssignment],
) -> crate::model::Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for p in periods {
        if out.contains(&p.period) {
            return Err(crate::model::CheckError::Invalid(format!(
                "the assignment period {} appears twice",
                p.period
            )));
        }
        out.push(p.period.clone());
    }
    Ok(out)
}

/// [`traffic_volumes`] after checking that the model volumes are a whole
/// day's traffic for every household ([`VolumeBasis::problem`]). The basis
/// is stated in the comparison's notes.
pub fn traffic_volumes_checked(
    links: &[ModelLink],
    basis: &VolumeBasis,
    hpms: &HpmsRegion,
    opts: &MatchOptions,
) -> crate::model::Result<TrafficCheck> {
    if let Some(p) = basis.problem() {
        return Err(crate::model::CheckError::Invalid(format!(
            "traffic volumes are not compared with HPMS counts: {p}"
        )));
    }
    let mut tc = traffic_volumes(links, hpms, opts);
    tc.comparison.notes.insert(
        0,
        format!(
            "The model's daily volume on a link is the sum of its assignment periods ({}, {} hours), in vehicles, for \
             every household in the region.",
            basis.periods.join(", "),
            basis.hours
        ),
    );
    Ok(tc)
}

/// The traffic comparison and the section matches behind it (for a map).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrafficCheck {
    pub comparison: Comparison,
    pub matches: Vec<SectionMatch>,
    pub count_sections: Vec<CountSection>,
}

const MEASURE_COLUMNS: [(&str, &str, Unit); 11] = [
    ("count_sections", "Count sections compared", Unit::Count),
    ("not_compared", "Count sections not matched", Unit::Count),
    ("count_mean", "Mean count (AADT)", Unit::Count),
    ("model_mean", "Mean model daily volume", Unit::Count),
    (
        "count_vmt",
        "Counted vehicle miles per day",
        Unit::VehicleMiles,
    ),
    (
        "model_vmt",
        "Model vehicle miles per day on the same sections",
        Unit::VehicleMiles,
    ),
    (
        "vmt_difference",
        "VMT, model minus count, percent of count",
        Unit::PercentDifference,
    ),
    ("pct_rmse", "Percent root mean square error", Unit::Percent),
    ("correlation", "Correlation (model with count)", Unit::Ratio),
    (
        "truck_share",
        "Trucks in the count (where reported)",
        Unit::Percent,
    ),
    ("guideline", "Published guideline range", Unit::Text),
];

fn measure_row(
    t: &mut Table,
    key: &str,
    label: &str,
    cs: &[&CountSection],
    not_compared: usize,
    guideline: String,
) {
    let m = measures(cs);
    let empty = "no count sections compared";
    let miles = |v| {
        if cs.is_empty() {
            Cell::Missing(empty.into())
        } else {
            Cell::of(v, empty)
        }
    };
    t.push(
        key,
        label,
        vec![
            Cell::Number(m.n as f64),
            Cell::Number(not_compared as f64),
            Cell::of(m.count_sum / m.n as f64, empty),
            Cell::of(m.model_sum / m.n as f64, empty),
            miles(m.count_vmt),
            miles(m.model_vmt),
            Cell::of(m.vmt_difference_pct, empty),
            Cell::of(m.pct_rmse, empty),
            Cell::of(
                m.correlation,
                "fewer than 3 count sections, or no variation",
            ),
            Cell::of(m.truck_share_pct, "no truck counts reported"),
            Cell::Text(guideline),
        ],
    );
}

/// Keep a count group intact if even one of its HPMS segments was an
/// input. The other groups can still inform class medians or share a route
/// with a station. They are not a statistically independent sample.
pub(crate) fn separate_input_counts(
    c: &mut Comparison,
    groups: &mut [CountSection],
    inputs: &[InputCount],
    matches: &[SectionMatch],
) {
    if inputs.is_empty() {
        return;
    }
    // A later refresh may serve a different release. Never label unmatched
    // original inputs as though their role could be determined.
    let mut expected = BTreeMap::new();
    for input in inputs {
        expected.insert(
            (&input.layer, input.objectid),
            (input.route_id.as_str(), input.aadt),
        );
    }
    let mut found = std::collections::BTreeSet::new();
    let mut used = Vec::with_capacity(groups.len());
    for group in groups.iter() {
        let mut input = false;
        for &id in &group.sections {
            let key = (&group.layer, id);
            if expected.get(&key).is_some_and(|&(route, value)| {
                route == group.route_id && value as f64 == group.aadt
            }) {
                found.insert(key);
                input = true;
            }
        }
        used.push(input);
    }
    if found.len() != expected.len() {
        c.summary.push("The original HPMS inputs could not all be matched to the current release. The comparison includes counts that may have determined boundary traffic. It cannot serve as independent validation.".into());
        return;
    }
    for (group, direct) in groups.iter_mut().zip(used) {
        group.direct_model_input = Some(direct);
    }
    let mut table = Table::new(
        "by_input_use",
        "Traffic by use of HPMS counts in the model",
        &MEASURE_COLUMNS,
    );
    let mut numbers = [0; 2];
    for (i, (direct, key, label)) in [
        (false, "other", "Other count sections"),
        (
            true,
            "input",
            "Count sections used directly for boundary demand",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let (yes, no): (Vec<_>, Vec<_>) = groups
            .iter()
            .filter(|g| g.direct_model_input == Some(direct))
            .partition(|g| g.compared());
        numbers[i] = yes.len();
        measure_row(&mut table, key, label, &yes, no.len(), String::new());
    }
    c.summary.push(format!(
        "Of the matched count sections, {} supplied traffic directly to the boundary model and {} did not. The first group checks accounting and routing. Other sections may contribute to road-class medians or share the same traffic. Neither group establishes independent validation.",
        numbers[1], numbers[0]));
    c.tables.insert(0, table);
    if let Some(routes) = route_differences(groups, matches) {
        c.tables.insert(1, routes);
        c.notes.push(
            "The route table ranks daily vehicle-mile differences by absolute size. It uses only matched sections outside the direct boundary inputs. A positive difference means the model assigns more traffic than the counts imply. Check the road match, parallel routes, and count year before attributing a difference to travel behavior. HPMS route identifiers can differ from posted road numbers. The example link is the most frequent road match on the individual HPMS section with the largest absolute vehicle-mile difference on that route. It shows one place to inspect. The totals cover all qualifying sections on the route.".into(),
        );
    }
}

/// Keep route IDs local to a state and a release. Weight each comparison
/// by its matched miles, as in the overall vehicle-mile comparison.
fn route_differences(groups: &[CountSection], matches: &[SectionMatch]) -> Option<Table> {
    let mut routes = BTreeMap::new();
    for g in groups
        .iter()
        .filter(|g| g.direct_model_input == Some(false) && g.compared())
    {
        routes
            .entry((&g.layer, g.route_id.as_str()))
            .or_insert_with(Vec::new)
            .push(g);
    }
    if routes.is_empty() {
        return None;
    }
    let sections: BTreeMap<_, _> = matches
        .iter()
        .map(|m| ((&m.layer, m.objectid), m))
        .collect();
    let mut ranked = routes
        .into_iter()
        .map(|(key, parts)| {
            let m = measures(&parts);
            let miles: f64 = parts.iter().map(|g| g.matched_length_mi).sum();
            // Never use a link from a direct input or an ineligible count section.
            // The lower object ID breaks ties independently of source order.
            let example = parts
                .iter()
                .flat_map(|g| &g.sections)
                .filter_map(|id| sections.get(&(key.0, *id)))
                .filter_map(|s| {
                    Some((
                        (s.model_volume? - s.aadt as f64).abs() * s.length_mi,
                        s.objectid,
                        s.main_link?,
                    ))
                })
                .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
                .map(|x| x.2);
            (key, m.model_vmt - m.count_vmt, miles, m, example)
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()).then_with(|| a.0.cmp(&b.0)));
    let mut table = Table::new(
        "route_differences",
        "Daily traffic by HPMS route, excluding direct boundary inputs",
        &[
            ("difference", "Model minus count", Unit::VehicleMiles),
            ("count_vmt", "From counts", Unit::VehicleMiles),
            ("model_vmt", "From model", Unit::VehicleMiles),
            (
                "vmt_difference",
                "Difference from count",
                Unit::PercentDifference,
            ),
            ("matched_miles", "Matched length", Unit::Miles),
            ("count_sections", "Count sections compared", Unit::Count),
            ("example_link", "Example road link", Unit::Text),
        ],
    );
    for ((layer, id), difference, miles, m, example) in ranked {
        let state = tm_data::region::StateFips::new(&layer.state_fips)
            .map(|s| s.usps())
            .unwrap_or(&layer.state_fips);
        let route = if id.trim().is_empty() {
            "Route ID missing"
        } else {
            id
        };
        table.push(
            &format!("{}-{}-{id}", layer.state_fips, layer.year),
            &format!("{state} · {} · {route}", layer.year),
            vec![
                Cell::Number(difference),
                Cell::Number(m.count_vmt),
                Cell::Number(m.model_vmt),
                Cell::of(m.vmt_difference_pct, "zero counted vehicle miles"),
                Cell::Number(miles),
                Cell::Number(m.n as f64),
                example
                    .map(|id| Cell::Text(id.to_string()))
                    .unwrap_or_else(|| Cell::Missing("no matched road link".into())),
            ],
        );
    }
    Some(table)
}

/// Compares model daily volumes with HPMS counts. This function trusts that
/// `links` hold a whole day's vehicles for every household; callers with a
/// run in hand use [`traffic_volumes_checked`], which checks and states it.
pub fn traffic_volumes(
    links: &[ModelLink],
    hpms: &HpmsRegion,
    opts: &MatchOptions,
) -> TrafficCheck {
    let matches = match_sections(links, hpms, opts);
    let cs = count_sections(&matches, hpms);
    let mut c = Comparison::new(
        "traffic_volumes",
        "Daily traffic volumes against HPMS counts",
    );

    // Match rate by HPMS class.
    let class_key = |fs: u8, ft: u8| -> (String, String) {
        if ft == 4 {
            ("ramp".into(), "Ramps (HPMS facility type 4)".into())
        } else {
            let (k, l) = fclass_group(fs);
            (k.into(), l.into())
        }
    };
    let order = [
        "freeway",
        "principal_arterial",
        "minor_arterial",
        "collector",
        "local",
        "ramp",
    ];
    let mut mr = Table::new(
        "match_rate",
        "HPMS sections with a count matched to model links, by HPMS class",
        &[
            ("sections", "HPMS sections with AADT", Unit::Count),
            ("matched", "Matched", Unit::Count),
            ("matched_share", "Matched, share of sections", Unit::Percent),
            ("miles", "Miles with AADT", Unit::Miles),
            (
                "matched_miles_share",
                "Matched, share of miles",
                Unit::Percent,
            ),
            (
                "class_fits",
                "Matched link class fits the HPMS class",
                Unit::Percent,
            ),
            ("no_link", Unmatched::NoLinkNearby.label(), Unit::Count),
            (
                "one_carriageway",
                Unmatched::OneCarriageway.label(),
                Unit::Count,
            ),
            (
                "direction",
                Unmatched::DirectionDiffers.label(),
                Unit::Count,
            ),
            ("few_points", Unmatched::TooFewPoints.label(), Unit::Count),
            ("no_geometry", Unmatched::NoGeometry.label(), Unit::Count),
            (
                "ramp_not_in_model",
                Unmatched::RampNotInModel.label(),
                Unit::Count,
            ),
            (
                "not_connected",
                Unmatched::NotInConnectedNetwork.label(),
                Unit::Count,
            ),
            (
                "direction_unclear",
                Unmatched::DirectionUnclear.label(),
                Unit::Count,
            ),
        ],
    );
    let mut rows: BTreeMap<String, (String, [f64; 14])> = BTreeMap::new();
    for m in &matches {
        let (k, l) = class_key(m.f_system, m.facility_type);
        for key in [k.as_str(), "all"] {
            let e = rows.entry(key.to_string()).or_insert_with(|| {
                (
                    if key == "all" {
                        "All classes".to_string()
                    } else {
                        l.clone()
                    },
                    [0.0; 14],
                )
            });
            let a = &mut e.1;
            a[0] += 1.0;
            a[3] += m.length_mi;
            if m.model_volume.is_some() {
                a[1] += 1.0;
                a[4] += m.length_mi;
                if m.class_fits == Some(true) {
                    a[5] += 1.0;
                }
            }
            match m.unmatched {
                Some(Unmatched::NoLinkNearby) => a[6] += 1.0,
                Some(Unmatched::OneCarriageway) => a[7] += 1.0,
                Some(Unmatched::DirectionDiffers) => a[8] += 1.0,
                Some(Unmatched::TooFewPoints) => a[9] += 1.0,
                Some(Unmatched::NoGeometry) => a[10] += 1.0,
                Some(Unmatched::RampNotInModel) => a[11] += 1.0,
                Some(Unmatched::NotInConnectedNetwork) => a[12] += 1.0,
                Some(Unmatched::DirectionUnclear) => a[13] += 1.0,
                None => {}
            }
        }
    }
    for key in order.iter().chain(["all"].iter()) {
        let Some((label, a)) = rows.get(*key) else {
            continue;
        };
        mr.push(
            key,
            label,
            vec![
                Cell::Number(a[0]),
                Cell::Number(a[1]),
                Cell::of(100.0 * a[1] / a[0], "no sections"),
                Cell::Number(a[3]),
                Cell::of(100.0 * a[4] / a[3], "no length"),
                Cell::of(100.0 * a[5] / a[1], "no matched sections"),
                Cell::Number(a[6]),
                Cell::Number(a[7]),
                Cell::Number(a[8]),
                Cell::Number(a[9]),
                Cell::Number(a[10]),
                Cell::Number(a[11]),
                Cell::Number(a[12]),
                Cell::Number(a[13]),
            ],
        );
    }
    c.tables.push(mr);

    // Measures by volume group.
    let compared: Vec<&CountSection> = cs.iter().filter(|s| s.compared()).collect();
    let mut vg = Table::new(
        "by_volume",
        "Count sections by daily count",
        &MEASURE_COLUMNS,
    );
    for gi in 0..VOLUME_GROUPS.len() {
        let these: Vec<&CountSection> = compared
            .iter()
            .copied()
            .filter(|s| volume_group(s.aadt) == gi)
            .collect();
        let not = cs
            .iter()
            .filter(|s| !s.compared() && volume_group(s.aadt) == gi)
            .count();
        let gl: Vec<String> = guidelines::rmse_for_group(gi)
            .iter()
            .map(|g| {
                format!(
                    "%RMSE {} ({} {}, {})",
                    g.range,
                    g.citation.publisher.split(',').next().unwrap_or(""),
                    g.citation.year,
                    g.citation.location.split(',').next().unwrap_or("")
                )
            })
            .collect();
        measure_row(
            &mut vg,
            &format!("group{gi}"),
            &format!("{} vehicles per day", volume_group_label(gi)),
            &these,
            not,
            gl.join("; "),
        );
    }
    let not_all = cs.iter().filter(|s| !s.compared()).count();
    measure_row(
        &mut vg,
        "all",
        "All count sections",
        &compared,
        not_all,
        "%RMSE 40 percent (FDOT 2026, Table 6) or below 40 percent (CTC 2024); correlation at least 0.88 (CTC 2024); \
         VMT within 2 percent (FDOT 2026, Table 4)"
            .into(),
    );
    c.tables.push(vg);

    // Measures by functional class group.
    let mut fc = Table::new(
        "by_class",
        "Count sections by HPMS functional class",
        &MEASURE_COLUMNS,
    );
    for key in order {
        let these: Vec<&CountSection> = compared
            .iter()
            .copied()
            .filter(|s| class_key(s.f_system, s.facility_type).0 == key)
            .collect();
        let not = cs
            .iter()
            .filter(|s| !s.compared() && class_key(s.f_system, s.facility_type).0 == key)
            .count();
        if these.is_empty() && not == 0 {
            continue;
        }
        let label = rows
            .get(key)
            .map(|r| r.0.clone())
            .unwrap_or_else(|| key.to_string());
        let gl: Vec<String> = guidelines::vmt_for_class(key)
            .iter()
            .map(|g| {
                format!(
                    "VMT {} ({} {})",
                    g.range,
                    if g.citation.year == 2026 {
                        "FDOT"
                    } else {
                        "FHWA"
                    },
                    g.citation.year
                )
            })
            .collect();
        let gl = if gl.is_empty() {
            "no published range for this class".to_string()
        } else {
            gl.join("; ")
        };
        measure_row(&mut fc, key, &label, &these, not, gl);
    }
    c.tables.push(fc);

    // Facility class check: HPMS class against the matched link's class.
    let mut cross: BTreeMap<(String, LinkClass), usize> = BTreeMap::new();
    for m in matches.iter().filter(|m| m.model_volume.is_some()) {
        if let Some(lc) = m.main_link_class {
            *cross
                .entry((class_key(m.f_system, m.facility_type).0, lc))
                .or_default() += 1;
        }
    }
    let classes = [
        LinkClass::Freeway,
        LinkClass::Expressway,
        LinkClass::Ramp,
        LinkClass::Arterial,
        LinkClass::Collector,
        LinkClass::Local,
    ];
    let cols: Vec<(String, String)> = classes
        .iter()
        .map(|c| (c.label().to_string(), format!("Model {}", c.label())))
        .collect();
    let col_refs: Vec<(&str, &str, Unit)> = cols
        .iter()
        .map(|(k, l)| (k.as_str(), l.as_str(), Unit::Count))
        .collect();
    let mut ct = Table::new(
        "class_check",
        "Matched sections: HPMS class (rows) against the model link class (columns)",
        &col_refs,
    );
    for key in order {
        if !cross.keys().any(|(k, _)| k == key) {
            continue;
        }
        let label = rows
            .get(key)
            .map(|r| r.0.clone())
            .unwrap_or_else(|| key.to_string());
        ct.push(
            key,
            &label,
            classes
                .iter()
                .map(|lc| Cell::Number(*cross.get(&(key.to_string(), *lc)).unwrap_or(&0) as f64))
                .collect(),
        );
    }
    c.tables.push(ct);

    // Summary.
    let all = measures(&compared);
    let a = rows.get("all").map(|r| r.1).unwrap_or([0.0; 14]);
    if a[0] == 0.0 {
        c.summary
            .push("HPMS has no section with a count in the region's counties.".into());
    } else {
        c.summary.push(format!(
            "{} of {} HPMS sections with a count ({}) matched a model road; {} of {} count sections are compared.",
            thousands(a[1]),
            thousands(a[0]),
            pct(100.0 * a[1] / a[0]),
            thousands(compared.len() as f64),
            thousands(cs.len() as f64)
        ));
    }
    if compared.is_empty() {
        c.summary.push(
            "No count section could be compared with a model volume, so no volume measure is reported.".into(),
        );
    } else {
        // Pearson's r needs three sections and some variation on both sides.
        let corr = if all.correlation.is_finite() {
            format!("correlation {:.2}", all.correlation)
        } else {
            "correlation not computed (it needs at least three count sections with differing values)".to_string()
        };
        c.summary.push(format!(
            "On the compared sections the model carries {} vehicle miles a day against {} counted ({:+.1} percent). \
             Percent RMSE {:.0}, {corr}.",
            thousands(all.model_vmt),
            thousands(all.count_vmt),
            all.vmt_difference_pct,
            all.pct_rmse
        ));
    }
    if a[12] > 0.0 {
        c.summary.push(format!(
            "{} HPMS sections with a count lie on model roads outside the connected network (stubs at the edge of \
             the region), where the model can carry no traffic. They are left out of every measure and listed in \
             the match table.",
            thousands(a[12])
        ));
    }
    c.summary.push(
        "Model volumes will run low until trucks, visitors, and through trips are modeled: the model has residents' \
         travel only, while the counts include every vehicle."
            .into(),
    );
    if all.truck_share_pct.is_finite() {
        c.summary.push(format!(
            "Trucks are {} of the count on sections that report truck volumes; the model has no trucks.",
            pct(all.truck_share_pct)
        ));
    }
    c.notes.extend([
        "Unmatched sections are never counted as agreement: they are left out of every measure and listed in the \
         match-rate table with the reason."
            .to_string(),
        "HPMS AADT on two-way roads counts both directions; on one-way roads and ramps, one direction (HPMS Field \
         Manual, Item 21). Where no count was taken in the data year, the state grows an older count. The model \
         volume is the sum over the matched direction or directions for one simulated weekday; AADT averages every \
         day of the year, weekends included."
            .to_string(),
        "Percent RMSE is computed with N in the denominator, as the FHWA manual prints it (2010, Section 9.1.2, \
         printed p. 9-8); its footnote 33 notes that some analysts use N - 1, as FDOT's 2008 report does. Correlation is Pearson's r between model volume and count across count sections."
            .to_string(),
        "Volume groups follow FDOT (2026) Table 6. The table does not say which group a shared endpoint belongs to; \
         this app places it in the higher group."
            .to_string(),
        "The match settings (sample spacing, search radius, angle, carriageway pairing, required share of points, \
         direction margin) are this app's engineering choices, not published values."
            .to_string(),
        "A ramp count is compared only with a model ramp. Where an HPMS ramp runs beside the freeway and the model \
         has no ramp link there, those points are unmatched, so a ramp count is never set against a freeway \
         carriageway. A road HPMS counts in one direction is unmatched where one-way model roads running both ways \
         lie about equally near, because the HPMS line does not say which way its traffic runs."
            .to_string(),
        "Each count section counts once in percent RMSE and correlation, whatever its length, and its model volume \
         is the length-weighted mean along the section. The guideline ranges were written for link-by-link \
         comparisons, which average less."
            .to_string(),
        "Local roads (HPMS functional system 7) and most rural minor collectors carry no AADT in HPMS, so traffic on \
         them is not checked."
            .to_string(),
    ]);
    c.notes.extend(CAUTIONS.iter().map(|s| s.to_string()));
    for st in &hpms.states {
        c.sources.push(SourceNote {
            dataset: format!(
                "Highway Performance Monitoring System, {} (sections with AADT)",
                st.state.name()
            ),
            publisher: tm_data::hpms::HPMS_PUBLISHER.into(),
            vintage: st.data_year.to_string(),
            detail: format!(
                "{} sections in the region's counties from {}",
                st.sections.len(),
                st.service_url
            ),
        });
    }
    let mut gl: Vec<guidelines::Guideline> = guidelines::all_links();
    for gi in 0..VOLUME_GROUPS.len() {
        gl.extend(guidelines::rmse_for_group(gi));
    }
    for key in [
        "freeway",
        "principal_arterial",
        "minor_arterial",
        "collector",
    ] {
        gl.extend(guidelines::vmt_for_class(key));
    }
    c.guidelines = gl;
    TrafficCheck {
        comparison: c,
        matches,
        count_sections: cs,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tm_data::hpms::HpmsState;
    use tm_data::region::StateFips;

    /// A point `dx`, `dy` meters from a base point at 44.5 N.
    fn at(dx: f64, dy: f64) -> LonLat {
        let p = Proj::new(-73.2, 44.5);
        LonLat {
            lon: -73.2 + dx / p.kx,
            lat: 44.5 + dy / p.ky,
        }
    }

    pub(crate) fn link(
        id: i64,
        class: LinkClass,
        one_way: bool,
        pts: &[(f64, f64)],
        ab: f64,
        ba: f64,
    ) -> ModelLink {
        ModelLink {
            id,
            class,
            one_way,
            geometry: pts.iter().map(|(x, y)| at(*x, *y)).collect(),
            daily_ab: ab,
            daily_ba: ba,
            link_road: false,
            assignable: true,
            road_ids: BTreeSet::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sec(
        id: i64,
        route: &str,
        fs: u8,
        ft: u8,
        aadt: i64,
        b: f64,
        e: f64,
        pts: &[(f64, f64)],
    ) -> HpmsSection {
        HpmsSection {
            objectid: id,
            data_year: Some(2025),
            route_id: route.into(),
            begin_point: b,
            end_point: e,
            f_system: Some(fs),
            facility_type: Some(ft),
            county_id: Some(7),
            urban_id: None,
            through_lanes: None,
            aadt: Some(aadt),
            aadt_value_text: None,
            aadt_value_date: None,
            aadt_single_unit: Some(aadt / 20),
            aadt_combination: Some(aadt / 20),
            section_length_mi: Some(e - b),
            route_number: None,
            route_name: None,
            nhs: None,
            paths: vec![pts.iter().map(|(x, y)| at(*x, *y)).collect()],
        }
    }

    pub(crate) fn region(secs: Vec<HpmsSection>) -> HpmsRegion {
        HpmsRegion {
            states: vec![HpmsState {
                state: StateFips::new("50").unwrap(),
                data_year: 2025,
                service_url: "https://x.test/HPMS_FULL_VT_2025/FeatureServer".into(),
                sections: secs,
            }],
        }
    }

    #[test]
    fn two_way_road_matches_a_two_way_link() {
        // An east-west arterial, 400 m, model line 5 m north of the HPMS line.
        let links = vec![
            link(
                1,
                LinkClass::Arterial,
                false,
                &[(0.0, 5.0), (400.0, 5.0)],
                4000.0,
                3000.0,
            ),
            // A crossing local road, perpendicular: never chosen.
            link(
                2,
                LinkClass::Local,
                false,
                &[(200.0, -200.0), (200.0, 200.0)],
                99.0,
                99.0,
            ),
        ];
        let h = region(vec![sec(
            10,
            "US7",
            3,
            2,
            8000,
            0.0,
            0.25,
            &[(0.0, 0.0), (400.0, 0.0)],
        )]);
        let m = match_sections(&links, &h, &MatchOptions::default());
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].model_volume, Some(7000.0));
        assert_eq!(m[0].main_link, Some(1));
        assert_eq!(m[0].class_fits, Some(true));
        assert_eq!(m[0].matched_points, m[0].points);
        // The points avoid the section ends: 400 m less 2 x 10 m at 20 m spacing gives 20 points.
        assert_eq!(m[0].points, 20);
    }

    #[test]
    fn divided_highway_pairs_two_carriageways() {
        // HPMS draws the northbound carriageway; OSM draws both, 30 m apart.
        let links = vec![
            link(
                1,
                LinkClass::Freeway,
                true,
                &[(0.0, 0.0), (0.0, 1000.0)],
                20000.0,
                0.0,
            ),
            link(
                2,
                LinkClass::Freeway,
                true,
                &[(30.0, 1000.0), (30.0, 0.0)],
                18000.0,
                0.0,
            ),
        ];
        let h = region(vec![sec(
            1,
            "I89",
            1,
            2,
            40000,
            0.0,
            0.62,
            &[(2.0, 0.0), (2.0, 1000.0)],
        )]);
        let m = match_sections(&links, &h, &MatchOptions::default());
        assert_eq!(m[0].model_volume, Some(38000.0));
        // Only one carriageway in the model: unmatched with that reason.
        let m2 = match_sections(&links[..1], &h, &MatchOptions::default());
        assert_eq!(m2[0].model_volume, None);
        assert_eq!(m2[0].unmatched, Some(Unmatched::OneCarriageway));
    }

    #[test]
    fn separate_bridges_pair_only_with_the_same_road() {
        let road = |id, class, x: f64, up: bool, ids: &[&str], v| {
            let mut pts = [(x, 0.0), (x, 1000.0)];
            if !up {
                pts.reverse();
            }
            let mut l = link(id, class, true, &pts, v, 0.0);
            l.road_ids = ids.iter().map(|s| s.to_string()).collect();
            l
        };
        let h = region(vec![sec(
            1,
            "I680",
            1,
            2,
            100_000,
            0.0,
            0.62,
            &[(2.0, 0.0), (2.0, 1000.0)],
        )]);
        let volume = |links: &[ModelLink]| {
            let m = match_sections(links, &h, &MatchOptions::default());
            (m[0].model_volume, m[0].unmatched)
        };
        let north = road(1, LinkClass::Freeway, 0.0, true, &["ref i 680"], 50_000.0);
        let none = (None, Some(Unmatched::OneCarriageway));
        // The other span is 200 m away. It shares one of its two numbers.
        let south = road(
            2,
            LinkClass::Freeway,
            200.0,
            false,
            &["ref i 680", "ref ca 21"],
            40_000.0,
        );
        assert_eq!(
            volume(&[north.clone(), south.clone()]),
            (Some(90_000.0), None)
        );
        // Another road nearer than the span is not the other side, whatever
        // its class, and neither is a road without a number or name.
        let other = road(3, LinkClass::Freeway, 100.0, false, &["ref i 780"], 9.0);
        let bare = road(4, LinkClass::Freeway, 90.0, false, &[], 9.0);
        assert_eq!(
            volume(&[north.clone(), south.clone(), other.clone(), bare.clone()]),
            (Some(90_000.0), None)
        );
        assert_eq!(volume(&[north.clone(), other, bare]), none);
        // A nearer one-way street with one of the same numbers is not the
        // other side, and neither is a freeway that shares fewer numbers.
        let mut both = north.clone();
        both.road_ids = south.road_ids.clone();
        let street = road(8, LinkClass::Arterial, 100.0, false, &["ref ca 21"], 9.0);
        let fewer = road(9, LinkClass::Freeway, 100.0, false, &["ref ca 21"], 9.0);
        assert_eq!(
            volume(&[both.clone(), south.clone(), street.clone(), fewer]),
            (Some(90_000.0), None)
        );
        assert_eq!(volume(&[both, street]), none);
        // A shared number outranks a shared name. A road with a number of its
        // own is another road, whatever its name, and a ramp has no other
        // side.
        let mut named = north.clone();
        named.road_ids.insert("name river road".into());
        let alley = road(
            10,
            LinkClass::Freeway,
            100.0,
            false,
            &["ref ca 14", "name river road"],
            9.0,
        );
        assert_eq!(
            volume(&[named.clone(), south.clone(), alley.clone()]),
            (Some(90_000.0), None)
        );
        let mut unnumbered = alley.clone();
        unnumbered.road_ids.remove("ref ca 14");
        assert_eq!(
            volume(&[named.clone(), south.clone(), unnumbered]),
            (Some(90_000.0), None)
        );
        assert_eq!(volume(&[named, alley]), none);
        let mut ramp = north.clone();
        ramp.link_road = true;
        assert_eq!(volume(&[ramp, south.clone()]), none);
        // Nor are a road running the same way, a ramp of the same road, or a
        // span past the limit.
        let same_way = road(5, LinkClass::Freeway, 200.0, true, &["ref i 680"], 9.0);
        let mut slip = road(6, LinkClass::Ramp, 200.0, false, &["ref i 680"], 9.0);
        slip.link_road = true;
        let far = road(7, LinkClass::Freeway, 310.0, false, &["ref i 680"], 9.0);
        assert_eq!(volume(&[north.clone(), same_way, slip, far]), none);
        // Two roads without a number or name are not known to be one road.
        let mut a = north;
        let mut b = south;
        a.road_ids.clear();
        b.road_ids.clear();
        assert_eq!(volume(&[a, b]), none);
    }

    #[test]
    fn ramps_need_one_way_links_and_far_roads_do_not_match() {
        let h = region(vec![
            sec(1, "R1", 1, 4, 5000, 0.0, 0.1, &[(0.0, 0.0), (150.0, 0.0)]),
            sec(
                2,
                "R2",
                4,
                2,
                9000,
                0.0,
                0.1,
                &[(0.0, 500.0), (150.0, 500.0)],
            ),
        ]);
        let one = vec![link(
            1,
            LinkClass::Ramp,
            true,
            &[(0.0, 3.0), (150.0, 3.0)],
            4500.0,
            0.0,
        )];
        let two = vec![link(
            1,
            LinkClass::Ramp,
            false,
            &[(0.0, 3.0), (150.0, 3.0)],
            4500.0,
            100.0,
        )];
        let m = match_sections(&one, &h, &MatchOptions::default());
        assert_eq!(m[0].model_volume, Some(4500.0));
        // Section 2 is 497 m from the only link.
        assert_eq!(m[1].unmatched, Some(Unmatched::NoLinkNearby));
        let m = match_sections(&two, &h, &MatchOptions::default());
        assert_eq!(m[0].unmatched, Some(Unmatched::DirectionDiffers));
    }

    #[test]
    fn class_penalty_prefers_the_right_class_and_the_check_reports_misfits() {
        // A local street 4 m away and the arterial 12 m away: the arterial wins.
        let links = vec![
            link(
                1,
                LinkClass::Local,
                false,
                &[(0.0, 4.0), (300.0, 4.0)],
                100.0,
                100.0,
            ),
            link(
                2,
                LinkClass::Arterial,
                false,
                &[(0.0, -12.0), (300.0, -12.0)],
                5000.0,
                5000.0,
            ),
        ];
        let h = region(vec![sec(
            1,
            "VT15",
            3,
            2,
            12000,
            0.0,
            0.19,
            &[(0.0, 0.0), (300.0, 0.0)],
        )]);
        let m = match_sections(&links, &h, &MatchOptions::default());
        assert_eq!(m[0].main_link, Some(2));
        assert_eq!(m[0].model_volume, Some(10000.0));
        // With only the local street, it matches but the class check says it does not fit.
        let m = match_sections(&links[..1], &h, &MatchOptions::default());
        assert_eq!(m[0].model_volume, Some(200.0));
        assert_eq!(m[0].class_fits, Some(false));
    }

    #[test]
    fn partial_match_below_the_share_is_unmatched() {
        // The link covers 100 m of a 400 m section.
        let links = vec![link(
            1,
            LinkClass::Arterial,
            false,
            &[(0.0, 2.0), (100.0, 2.0)],
            1.0,
            1.0,
        )];
        let h = region(vec![sec(
            1,
            "X",
            3,
            2,
            1000,
            0.0,
            0.25,
            &[(0.0, 0.0), (400.0, 0.0)],
        )]);
        let m = match_sections(&links, &h, &MatchOptions::default());
        assert_eq!(m[0].unmatched, Some(Unmatched::TooFewPoints));
        assert_eq!(m[0].model_volume, None);
        assert!(m[0].matched_points > 0);
    }

    #[test]
    fn state_services_can_repeat_ids_and_only_direct_inputs_are_grouped() {
        let mut hpms = region(vec![
            sec(1, "A", 3, 2, 8_000, 0.0, 0.5, &[(0.0, 0.0), (5.0, 0.0)]),
            sec(2, "A", 3, 2, 8_000, 0.5, 1.0, &[(5.0, 0.0), (10.0, 0.0)]),
        ]);
        let mut other = hpms.states[0].clone();
        other.state = StateFips::new("33").unwrap();
        other.sections.truncate(1);
        other.sections[0].begin_point = 1.0;
        other.sections[0].end_point = 1.5;
        hpms.states.push(other);
        let mut matches = match_sections(&[], &hpms, &MatchOptions::default());
        for m in &mut matches {
            m.main_link = Some(if m.layer.state_fips == "50" { 502 } else { 337 });
            m.model_volume = Some(if m.layer.state_fips == "50" {
                8000.0
            } else {
                6000.0
            });
        }
        let mut groups = count_sections(&matches, &hpms);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[1].sections, vec![1, 2]);
        let mut c = Comparison::new("traffic_volumes", "Counts");
        let mut source = InputCount {
            layer: HpmsLayer::from(&hpms.states[0]),
            objectid: 1,
            route_id: "A".into(),
            aadt: 8_000,
        };
        source.layer.year = 2024;
        separate_input_counts(&mut c, &mut groups, &[source.clone()], &matches);
        assert!(c.table("by_input_use").is_none());
        assert!(c.table("route_differences").is_none());
        assert!(groups.iter().all(|g| g.direct_model_input.is_none()));
        source.layer.year = 2025;
        separate_input_counts(&mut c, &mut groups, &[source], &matches);
        let t = c.table("by_input_use").unwrap();
        assert_eq!(groups[1].direct_model_input, Some(true));
        assert_eq!(groups[0].direct_model_input, Some(false));
        assert_eq!(t.value("input", "model_vmt"), Some(8_000.0));
        assert_eq!(t.value("other", "vmt_difference"), Some(-25.0));
        let routes = c.table("route_differences").unwrap();
        assert_eq!(routes.rows.len(), 1);
        assert_eq!(routes.value("33-2025-A", "difference"), Some(-1_000.0));
        assert_eq!(routes.value("33-2025-A", "matched_miles"), Some(0.5));
        assert_eq!(routes.rows[0].cells.last(), Some(&Cell::Text("337".into())));
    }

    #[test]
    fn route_differences_use_the_same_count_sections_and_rank_signed_gaps() {
        let section = |state: &str, year, route: &str, count, model, miles, direct| CountSection {
            layer: HpmsLayer {
                state_fips: state.into(),
                year,
            },
            route_id: route.into(),
            aadt: count,
            model_volume: Some(model),
            matched_length_mi: miles,
            length_mi: 1.0,
            direct_model_input: direct,
            f_system: 3,
            facility_type: 2,
            trucks: None,
            trucks_length_mi: 0.0,
            sections: vec![],
        };
        let other = Some(false);
        let rows = [
            section("09", 2025, "A", 500., 100., 0.75, other),
            section("09", 2025, "A", 100., 200., 0.5, other),
            section("09", 2024, "A", 100., 400., 0.5, other),
            section("33", 2025, "A", 200., 50., 1., other),
            section("33", 2025, "B", 0., 100., 1., other),
            section("33", 2025, "B", 100., 10000., 0.499, other),
            section("09", 2025, "A", 1., 1e6, 1., Some(true)),
            section("09", 2025, "A", 1., 1e6, 1., None),
        ];
        let t = route_differences(&rows, &[]).unwrap();
        assert_eq!(
            t.rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            ["09-2025-A", "09-2024-A", "33-2025-A", "33-2025-B"]
        );
        assert_eq!(t.value("09-2025-A", "count_vmt"), Some(425.));
        assert_eq!(t.value("09-2025-A", "model_vmt"), Some(175.));
        assert_eq!(t.value("09-2025-A", "matched_miles"), Some(1.25));
        assert_eq!(t.value("09-2025-A", "difference"), Some(-250.));
        assert_eq!(t.value("33-2025-B", "difference"), Some(100.));
        assert_eq!(t.value("33-2025-B", "vmt_difference"), None);
        assert!(route_differences(&rows[5..], &[]).is_none());
    }

    #[test]
    fn count_sections_merge_and_measures_match_hand_values() {
        // Route A: two sections with the same AADT, end to end, then a third
        // with another AADT. Route B: one section.
        let ms = |id: i64, route: &str, aadt: i64, len: f64, vol: Option<f64>| SectionMatch {
            layer: HpmsLayer {
                state_fips: "50".into(),
                year: 2025,
            },
            objectid: id,
            route_id: route.into(),
            f_system: 3,
            facility_type: 2,
            aadt,
            trucks: Some(aadt / 10),
            length_mi: len,
            points: 10,
            matched_points: if vol.is_some() { 10 } else { 0 },
            model_volume: vol,
            unmatched: if vol.is_some() {
                None
            } else {
                Some(Unmatched::NoLinkNearby)
            },
            main_link: None,
            main_link_class: None,
            class_fits: None,
        };
        let matches = vec![
            ms(1, "A", 10000, 1.0, Some(8000.0)),
            ms(2, "A", 10000, 1.0, Some(6000.0)),
            ms(3, "A", 20000, 2.0, Some(15000.0)),
            ms(4, "B", 6000, 1.0, Some(9000.0)),
            ms(5, "C", 3000, 1.0, None),
        ];
        let h = region(vec![
            sec(1, "A", 3, 2, 10000, 0.0, 1.0, &[(0.0, 0.0), (1.0, 0.0)]),
            sec(2, "A", 3, 2, 10000, 1.0, 2.0, &[(0.0, 0.0), (1.0, 0.0)]),
            sec(3, "A", 3, 2, 20000, 2.0, 4.0, &[(0.0, 0.0), (1.0, 0.0)]),
            sec(4, "B", 3, 2, 6000, 0.0, 1.0, &[(0.0, 0.0), (1.0, 0.0)]),
            sec(5, "C", 3, 2, 3000, 0.0, 1.0, &[(0.0, 0.0), (1.0, 0.0)]),
        ]);
        let cs = count_sections(&matches, &h);
        assert_eq!(cs.len(), 4);
        assert_eq!(cs[0].sections, vec![1, 2]);
        assert_eq!(cs[0].model_volume, Some(7000.0));
        assert_eq!(cs[0].length_mi, 2.0);
        assert!(!cs[3].compared());
        let compared: Vec<&CountSection> = cs.iter().filter(|c| c.compared()).collect();
        let m = measures(&compared);
        // Counts 10,000, 20,000, 6,000; model 7,000, 15,000, 9,000.
        assert_eq!(m.n, 3);
        assert_eq!(m.count_vmt, 10000.0 * 2.0 + 20000.0 * 2.0 + 6000.0);
        assert_eq!(m.model_vmt, 7000.0 * 2.0 + 15000.0 * 2.0 + 9000.0);
        assert!((m.vmt_difference_pct - 100.0 * (53000.0 - 66000.0) / 66000.0).abs() < 1e-9);
        // RMSE = sqrt((9e6 + 25e6 + 9e6) / 3); mean count 12,000.
        let rmse = (43.0e6f64 / 3.0).sqrt();
        assert!((m.pct_rmse - 100.0 * rmse / 12000.0).abs() < 1e-9);
        // Pearson r by hand: x = model, y = count.
        let (x, y) = ([7000.0f64, 15000.0, 9000.0], [10000.0f64, 20000.0, 6000.0]);
        let (mx, my) = (x.iter().sum::<f64>() / 3.0, y.iter().sum::<f64>() / 3.0);
        let cov: f64 = x.iter().zip(&y).map(|(a, b)| (a - mx) * (b - my)).sum();
        let vx: f64 = x.iter().map(|a| (a - mx).powi(2)).sum();
        let vy: f64 = y.iter().map(|b| (b - my).powi(2)).sum();
        assert!((m.correlation - cov / (vx * vy).sqrt()).abs() < 1e-12);
        assert!((m.truck_share_pct - 10.0).abs() < 1e-9);
    }

    #[test]
    fn comparison_tables_and_words() {
        let links = vec![
            link(
                1,
                LinkClass::Arterial,
                false,
                &[(0.0, 5.0), (400.0, 5.0)],
                4000.0,
                3000.0,
            ),
            link(
                2,
                LinkClass::Arterial,
                false,
                &[(0.0, 1005.0), (400.0, 1005.0)],
                1000.0,
                1000.0,
            ),
            link(
                3,
                LinkClass::Collector,
                false,
                &[(0.0, 2005.0), (400.0, 2005.0)],
                2500.0,
                2500.0,
            ),
        ];
        let h = region(vec![
            sec(1, "A", 3, 2, 8000, 0.0, 0.25, &[(0.0, 0.0), (400.0, 0.0)]),
            sec(
                2,
                "B",
                4,
                2,
                3000,
                0.0,
                0.25,
                &[(0.0, 1000.0), (400.0, 1000.0)],
            ),
            sec(
                3,
                "C",
                5,
                2,
                6000,
                0.0,
                0.25,
                &[(0.0, 2000.0), (400.0, 2000.0)],
            ),
            sec(
                4,
                "D",
                5,
                2,
                6000,
                0.0,
                0.25,
                &[(0.0, 5000.0), (400.0, 5000.0)],
            ),
        ]);
        let tc = traffic_volumes(&links, &h, &MatchOptions::default());
        let c = &tc.comparison;
        let mr = c.table("match_rate").unwrap();
        assert_eq!(mr.value("all", "sections"), Some(4.0));
        assert_eq!(mr.value("all", "matched"), Some(3.0));
        assert_eq!(mr.value("collector", "no_link"), Some(1.0));
        let v = c.table("by_volume").unwrap();
        assert_eq!(v.value("all", "count_sections"), Some(3.0));
        assert_eq!(v.value("all", "not_compared"), Some(1.0));
        assert_eq!(v.value("group1", "count_sections"), Some(2.0));
        assert_eq!(v.value("group0", "model_mean"), Some(2000.0));
        let fcls = c.table("by_class").unwrap();
        assert_eq!(fcls.value("collector", "count_sections"), Some(1.0));
        assert_eq!(fcls.value("collector", "not_compared"), Some(1.0));
        let ck = c.table("class_check").unwrap();
        assert_eq!(ck.value("principal_arterial", "arterial"), Some(1.0));
        assert!(c.summary.iter().any(|s| {
            s.contains("will run low until trucks, visitors, and through trips are modeled")
        }));
        // Planners read this text; it must not point at developer documents.
        assert!(c.summary.iter().all(|s| !s.contains("(plan,")));
        assert!(
            c.summary
                .iter()
                .any(|s| s.starts_with("3 of 4 HPMS sections"))
        );
        assert!(
            c.notes
                .iter()
                .any(|s| s.contains("never counted as agreement"))
        );
        assert!(!c.guidelines.is_empty());
        // Deterministic: the same inputs give the same JSON.
        assert_eq!(
            c.to_json(),
            traffic_volumes(&links, &h, &MatchOptions::default())
                .comparison
                .to_json()
        );
    }

    fn ramp_beside_freeway() -> (Vec<ModelLink>, HpmsRegion) {
        // A one-way freeway carriageway 18 m from the HPMS ramp line, and a
        // model ramp link that begins 150 m along the 400 m HPMS ramp.
        let links = vec![
            link(
                1,
                LinkClass::Freeway,
                true,
                &[(-500.0, -18.0), (1000.0, -18.0)],
                30000.0,
                0.0,
            ),
            link(
                2,
                LinkClass::Ramp,
                true,
                &[(150.0, 2.0), (400.0, 2.0)],
                4000.0,
                0.0,
            ),
        ];
        let h = region(vec![sec(
            1,
            "R",
            1,
            4,
            4000,
            0.0,
            0.25,
            &[(0.0, 0.0), (400.0, 0.0)],
        )]);
        (links, h)
    }

    /// Review finding 3: the six points before the model's ramp begins used
    /// to take the freeway's 30,000, and the ramp read 11,800 against a link
    /// volume of 4,000.
    #[test]
    fn a_ramp_never_takes_volume_from_the_freeway_beside_it() {
        let (links, h) = ramp_beside_freeway();
        let m = match_sections(&links, &h, &MatchOptions::default());
        assert_eq!(m[0].points, 20);
        assert_eq!(m[0].matched_points, 14);
        assert_eq!(m[0].model_volume, Some(4000.0));
        assert_eq!(m[0].main_link, Some(2));
        assert_eq!(m[0].class_fits, Some(true));
        // With no ramp link in the model the ramp stays unmatched, with the
        // reason, and enters no measure.
        let tc = traffic_volumes(&links[..1], &h, &MatchOptions::default());
        assert_eq!(tc.matches[0].model_volume, None);
        assert_eq!(tc.matches[0].unmatched, Some(Unmatched::RampNotInModel));
        assert_eq!(tc.count_sections.iter().filter(|c| c.compared()).count(), 0);
        let mr = tc.comparison.table("match_rate").unwrap();
        assert_eq!(mr.value("ramp", "ramp_not_in_model"), Some(1.0));
        assert_eq!(mr.value("ramp", "matched"), Some(0.0));
    }

    /// A ramp that OpenStreetMap tags `primary_link` has the class arterial
    /// in the model. It fits an HPMS ramp, so it wins over a nearer one-way
    /// road that is not a ramp.
    #[test]
    fn a_one_way_link_road_fits_a_ramp() {
        let mut slip = link(
            1,
            LinkClass::Arterial,
            true,
            &[(0.0, 8.0), (300.0, 8.0)],
            2500.0,
            0.0,
        );
        slip.link_road = true;
        let frontage = link(
            2,
            LinkClass::Arterial,
            true,
            &[(0.0, -4.0), (300.0, -4.0)],
            700.0,
            0.0,
        );
        let h = region(vec![sec(
            1,
            "R",
            3,
            4,
            2600,
            0.0,
            0.19,
            &[(0.0, 0.0), (300.0, 0.0)],
        )]);
        let m = match_sections(
            &[slip.clone(), frontage.clone()],
            &h,
            &MatchOptions::default(),
        );
        assert_eq!(m[0].main_link, Some(1));
        assert_eq!(m[0].model_volume, Some(2500.0));
        assert_eq!(m[0].class_fits, Some(true));
        assert!(link_fits(3, 4, &slip));
        assert!(!link_fits(3, 4, &frontage));
        // A two-way link road is not a ramp.
        let mut two_way = slip.clone();
        two_way.one_way = false;
        assert!(!link_fits(3, 4, &two_way));
    }

    /// Review finding 12: a road HPMS counts in one direction used to take
    /// the nearest one-way link whichever way it ran (3,000 here, where the
    /// HPMS count is for the 9,000 direction).
    #[test]
    fn a_one_way_count_between_opposite_one_way_links_is_unmatched() {
        let links = vec![
            link(
                1,
                LinkClass::Arterial,
                true,
                &[(0.0, 8.0), (400.0, 8.0)],
                9000.0,
                0.0,
            ),
            link(
                2,
                LinkClass::Arterial,
                true,
                &[(400.0, -8.0), (0.0, -8.0)],
                3000.0,
                0.0,
            ),
        ];
        // The HPMS line is 6 m from one link and 10 m from the other.
        let near_both = region(vec![sec(
            1,
            "E",
            3,
            1,
            9000,
            0.0,
            0.25,
            &[(0.0, -2.0), (400.0, -2.0)],
        )]);
        let m = match_sections(&links, &near_both, &MatchOptions::default());
        assert_eq!(m[0].model_volume, None);
        assert_eq!(m[0].unmatched, Some(Unmatched::DirectionUnclear));
        // Drawn on its own carriageway (1 m against 15 m) it matches.
        let on_own = region(vec![sec(
            1,
            "E",
            3,
            1,
            9000,
            0.0,
            0.25,
            &[(0.0, 7.0), (400.0, 7.0)],
        )]);
        let m = match_sections(&links, &on_own, &MatchOptions::default());
        assert_eq!(m[0].model_volume, Some(9000.0));
        assert_eq!(m[0].main_link, Some(1));
    }

    /// Review finding 8: a link outside the connected network carries no
    /// assigned traffic by construction, so its count is left out, not
    /// compared with zero.
    #[test]
    fn counts_on_links_outside_the_connected_network_are_left_out() {
        let mut stub = link(
            1,
            LinkClass::Arterial,
            false,
            &[(0.0, 5.0), (400.0, 5.0)],
            0.0,
            0.0,
        );
        stub.assignable = false;
        let good = link(
            2,
            LinkClass::Arterial,
            false,
            &[(0.0, 1005.0), (400.0, 1005.0)],
            4000.0,
            3000.0,
        );
        let h = region(vec![
            sec(1, "A", 3, 2, 8000, 0.0, 0.25, &[(0.0, 0.0), (400.0, 0.0)]),
            sec(
                2,
                "B",
                3,
                2,
                8000,
                0.0,
                0.25,
                &[(0.0, 1000.0), (400.0, 1000.0)],
            ),
        ]);
        let tc = traffic_volumes(&[stub, good], &h, &MatchOptions::default());
        assert_eq!(
            tc.matches[0].unmatched,
            Some(Unmatched::NotInConnectedNetwork)
        );
        assert_eq!(tc.matches[0].model_volume, None);
        assert_eq!(tc.matches[1].model_volume, Some(7000.0));
        let c = &tc.comparison;
        assert_eq!(
            c.table("match_rate").unwrap().value("all", "not_connected"),
            Some(1.0)
        );
        assert_eq!(
            c.table("by_volume").unwrap().value("all", "count_sections"),
            Some(1.0)
        );
        assert!(
            c.summary.iter().any(|s| s.starts_with(
                "1 HPMS sections with a count lie on model roads outside the connected network"
            )),
            "{:?}",
            c.summary
        );
        // A divided highway with one carriageway outside the network.
        let mut north = link(
            1,
            LinkClass::Freeway,
            true,
            &[(0.0, 0.0), (0.0, 1000.0)],
            20000.0,
            0.0,
        );
        let south = link(
            2,
            LinkClass::Freeway,
            true,
            &[(30.0, 1000.0), (30.0, 0.0)],
            0.0,
            0.0,
        );
        let hw = region(vec![sec(
            1,
            "I89",
            1,
            2,
            40000,
            0.0,
            0.62,
            &[(2.0, 0.0), (2.0, 1000.0)],
        )]);
        let mut s2 = south.clone();
        s2.assignable = false;
        let m = match_sections(&[north.clone(), s2], &hw, &MatchOptions::default());
        assert_eq!(m[0].unmatched, Some(Unmatched::NotInConnectedNetwork));
        north.assignable = true;
        let m = match_sections(&[north, south], &hw, &MatchOptions::default());
        assert_eq!(m[0].model_volume, Some(20000.0));
    }

    /// Review finding 11: the summary never prints "NaN".
    #[test]
    fn the_summary_has_words_not_nan_when_little_or_nothing_is_compared() {
        let links = vec![link(
            1,
            LinkClass::Arterial,
            false,
            &[(0.0, 5.0), (400.0, 5.0)],
            4000.0,
            3000.0,
        )];
        let far = region(vec![sec(
            1,
            "A",
            3,
            2,
            8000,
            0.0,
            0.25,
            &[(0.0, 900.0), (400.0, 900.0)],
        )]);
        let one = region(vec![sec(
            1,
            "A",
            3,
            2,
            8000,
            0.0,
            0.25,
            &[(0.0, 0.0), (400.0, 0.0)],
        )]);
        for (h, want) in [
            (
                far,
                "No count section could be compared with a model volume",
            ),
            (
                region(vec![]),
                "HPMS has no section with a count in the region's counties.",
            ),
            (one, "correlation not computed"),
        ] {
            let c = traffic_volumes(&links, &h, &MatchOptions::default()).comparison;
            let text = c.summary.join(" ");
            assert!(text.contains(want), "{text}");
            assert!(!text.contains("NaN"), "{text}");
            assert!(!text.contains("not available"), "{text}");
        }
    }

    /// Review finding 12: a count section keeps one functional class, and
    /// its truck figure is weighted by length.
    #[test]
    fn count_sections_split_where_the_functional_class_changes() {
        let ms = |id: i64, fs: u8, len: f64, trucks: Option<i64>| SectionMatch {
            layer: HpmsLayer {
                state_fips: "50".into(),
                year: 2025,
            },
            objectid: id,
            route_id: "A".into(),
            f_system: fs,
            facility_type: 2,
            aadt: 8000,
            trucks,
            length_mi: len,
            points: 10,
            matched_points: 10,
            model_volume: Some(7000.0),
            unmatched: None,
            main_link: None,
            main_link_class: None,
            class_fits: None,
        };
        let h = region(vec![
            sec(1, "A", 3, 2, 8000, 0.0, 0.25, &[(0.0, 0.0), (1.0, 0.0)]),
            sec(2, "A", 3, 2, 8000, 0.25, 1.0, &[(0.0, 0.0), (1.0, 0.0)]),
            sec(3, "A", 4, 2, 8000, 1.0, 3.0, &[(0.0, 0.0), (1.0, 0.0)]),
        ]);
        let cs = count_sections(
            &[
                ms(1, 3, 0.25, Some(400)),
                ms(2, 3, 0.75, Some(800)),
                ms(3, 4, 2.0, None),
            ],
            &h,
        );
        assert_eq!(cs.len(), 2);
        assert_eq!((cs[0].f_system, cs[0].sections.clone()), (3, vec![1, 2]));
        assert_eq!((cs[1].f_system, cs[1].length_mi), (4, 2.0));
        // (400 x 0.25 + 800 x 0.75) / 1.0 = 700.
        assert_eq!(cs[0].trucks, Some(700.0));
        assert_eq!(cs[0].trucks_length_mi, 1.0);
        assert_eq!(cs[1].trucks, None);
    }

    /// Review finding 12: partial-day or unexpanded volumes are refused.
    #[test]
    fn volumes_must_be_a_whole_day_for_every_household() {
        let links = vec![link(
            1,
            LinkClass::Arterial,
            false,
            &[(0.0, 5.0), (400.0, 5.0)],
            4000.0,
            3000.0,
        )];
        let h = region(vec![sec(
            1,
            "A",
            3,
            2,
            8000,
            0.0,
            0.25,
            &[(0.0, 0.0), (400.0, 0.0)],
        )]);
        let day = VolumeBasis {
            periods: ["EA", "AM", "MD", "PM", "EV"].map(String::from).to_vec(),
            hours: 24.0,
            all_households: true,
        };
        let tc = traffic_volumes_checked(&links, &day, &h, &MatchOptions::default()).unwrap();
        assert!(tc.comparison.notes[0].contains("EA, AM, MD, PM, EV, 24 hours"));
        let am = VolumeBasis {
            periods: vec!["AM".into()],
            hours: 4.0,
            ..day.clone()
        };
        let e = traffic_volumes_checked(&links, &am, &h, &MatchOptions::default()).unwrap_err();
        assert!(
            e.to_string()
                .contains("cover 4 hours (AM), not a whole day"),
            "{e}"
        );
        let sample = VolumeBasis {
            all_households: false,
            ..day.clone()
        };
        let e = traffic_volumes_checked(&links, &sample, &h, &MatchOptions::default()).unwrap_err();
        assert!(e.to_string().contains("sample of households"), "{e}");
        let twice = VolumeBasis {
            periods: ["AM", "AM"].map(String::from).to_vec(),
            ..day
        };
        assert!(twice.problem().unwrap().contains("listed twice"));
    }
}
