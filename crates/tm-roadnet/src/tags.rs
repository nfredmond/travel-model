//! Reading OpenStreetMap tags: speed limits, lane counts, one-way rules, and
//! which modes may use a way or pass a node.
//!
//! The access rules, the lists of highway values each mode may use, the
//! barrier lists, and the one-way rules follow the Project OSRM routing
//! profiles at release v26.11.0 (commit 00338a142ace7c0b92d74c630e230f074296ab30):
//! `profiles/car.lua`, `profiles/foot.lua`, `profiles/bicycle.lua`, and
//! `profiles/lib/way_handlers.lua`, `profiles/lib/tags.lua`, and
//! `profiles/lib/obstacles.lua`. The lists are copied from those files; the
//! logic is rewritten in Rust.
//!
//! Where this file departs from OSRM:
//!
//! - **Service roads** are not in the car network (see [`CAR_HIGHWAYS`]).
//! - **Private and permit-only roads** are closed to cars; OSRM opens them at
//!   the start or end of a trip (see [`CAR_BLOCKED_ACCESS`]).
//! - **Other highway values with an allowing access tag.** OSRM routes cars
//!   over any highway value whose access tag allows them, at 10 km/h. Here
//!   only tracks are opened that way (see [`car_passable`]).
//! - **Access lists.** OSRM picks the most permissive value of a semicolon
//!   list (`lib/access.lua`); here a list value is read as written, so it
//!   matches no list and the way stays open.
//! - **Reversible lanes** are left out, as in OSRM. **Alternating one-lane
//!   sections** are open both ways, as in OSRM; the builder slows them by
//!   the factor OSRM uses ([`ALTERNATING_SPEED_FACTOR`]).
//! - **High-occupancy lanes**, vehicle height, width, and weight limits, and
//!   gate delays are not modeled.
//! - **Separately mapped sidewalks and cycle tracks.** OSRM closes a road to
//!   walkers tagged `sidewalk=separate` and to riders tagged
//!   `cycleway=separate`; here the road stays open.
//! - **Trunk roads** are open to walking and cycling unless tagged
//!   `expressway=yes` (see [`WALK_HIGHWAYS`]).
//! - **Pushing a bicycle** the wrong way on a one-way street is not allowed
//!   (see [`bike_passable`]).
//!
//! OSRM's notice, which applies to the lists copied here:
//!
//! > Copyright (c) 2017, Project OSRM contributors
//! > All rights reserved.
//! >
//! > Redistribution and use in source and binary forms, with or without
//! > modification, are permitted provided that the following conditions are
//! > met:
//! >
//! > Redistributions of source code must retain the above copyright notice,
//! > this list of conditions and the following disclaimer.
//! > Redistributions in binary form must reproduce the above copyright
//! > notice, this list of conditions and the following disclaimer in the
//! > documentation and/or other materials provided with the distribution.
//! >
//! > THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
//! > IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO,
//! > THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
//! > PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR
//! > CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
//! > EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
//! > PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
//! > PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
//! > LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
//! > NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
//! > SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

use serde::{Deserialize, Serialize};

use crate::defaults::KMH_PER_MPH;

/// A tag list as `tm-data` stores it.
pub type Tags = [(String, String)];

/// The value of a tag.
pub fn tag<'a>(tags: &'a Tags, key: &str) -> Option<&'a str> {
    tags.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// A travel mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Mode {
    Car,
    Walk,
    Bike,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Car, Mode::Walk, Mode::Bike];

    pub fn label(self) -> &'static str {
        match self {
            Mode::Car => "car",
            Mode::Walk => "walk",
            Mode::Bike => "bicycle",
        }
    }
}

// ------------------------------------------------------------------ speeds

/// Result of reading a `maxspeed` value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MaxSpeed {
    /// A speed limit in miles per hour.
    Mph(f64),
    /// A value with no number this parser accepts (`none`, `signals`,
    /// `walk`, a zone code such as `US:urban`, or a malformed number).
    Unreadable,
}

/// Lowest and highest speed limits accepted, mph. Values outside are
/// treated as mapping errors.
pub const MAXSPEED_RANGE_MPH: (f64, f64) = (5.0, 100.0);

/// Reads an OpenStreetMap `maxspeed` value. Following the OSM wiki
/// `Key:maxspeed`, a bare number is km/h; `mph` (or `mp/h`) marks miles per
/// hour, `km/h`, `kmh`, and `kph` kilometers per hour, and `knots` nautical
/// miles per hour. A semicolon list (`35 mph;25 mph`) takes its first value,
/// and the caller counts how often that happened.
pub fn parse_maxspeed(raw: &str) -> MaxSpeed {
    let first = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let num_end = first
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(first.len());
    let (num, unit) = first.split_at(num_end);
    let Ok(v) = num.parse::<f64>() else {
        return MaxSpeed::Unreadable;
    };
    let unit = unit.trim();
    let mph = match unit {
        "mph" | "mp/h" => v,
        "" | "km/h" | "kmh" | "kph" => v / KMH_PER_MPH,
        "knots" => v * 1.852 / KMH_PER_MPH,
        _ => return MaxSpeed::Unreadable,
    };
    if !(MAXSPEED_RANGE_MPH.0..=MAXSPEED_RANGE_MPH.1).contains(&mph) {
        return MaxSpeed::Unreadable;
    }
    MaxSpeed::Mph(mph)
}

/// Posted speed for each direction of a way, in mph, from `maxspeed`,
/// `maxspeed:forward`, and `maxspeed:backward` (the directional tags win).
/// Returns (forward, backward, whether any maxspeed tag was present but
/// unreadable, whether a semicolon list was seen).
pub fn posted_speeds(tags: &Tags) -> (Option<f64>, Option<f64>, bool, bool) {
    let mut unreadable = false;
    let mut list = false;
    let mut read = |key: &str| -> Option<f64> {
        let raw = tag(tags, key)?;
        list |= raw.contains(';');
        match parse_maxspeed(raw) {
            MaxSpeed::Mph(v) => Some(v),
            MaxSpeed::Unreadable => {
                unreadable = true;
                None
            }
        }
    };
    let both = read("maxspeed");
    let fwd = read("maxspeed:forward").or(both);
    let bwd = read("maxspeed:backward").or(both);
    (fwd, bwd, unreadable, list)
}

// ------------------------------------------------------------------ lanes

fn parse_lane_count(raw: &str) -> Option<u32> {
    let first = raw.split(';').next()?.trim();
    match first.parse::<u32>() {
        Ok(n) if (1..=12).contains(&n) => Some(n),
        _ => None,
    }
}

/// Tagged lanes for each direction of travel on a way, or `None` where the
/// tags do not say. `forward` is the way's drawing direction.
///
/// - `lanes:forward` and `lanes:backward` give each direction directly.
/// - On a one-way way, `lanes` is the count in the direction of travel.
/// - On a two-way way, `lanes` minus `lanes:both_ways` (a center turn lane)
///   and minus any direction already given is split between the
///   directions. An even count splits evenly (OSM wiki `Key:lanes`,
///   "Assumptions"); an odd count without directional tags is taken as a
///   center two-way turn lane plus an even split, so `lanes=3` is one through
///   lane each way and `lanes=5` two each way, following the FHWA capacity
///   equations, which count through lanes only.
pub fn tagged_lanes(
    tags: &Tags,
    oneway_forward: bool,
    oneway_backward: bool,
) -> (Option<f64>, Option<f64>) {
    let total = tag(tags, "lanes").and_then(parse_lane_count);
    let fwd = tag(tags, "lanes:forward").and_then(parse_lane_count);
    let bwd = tag(tags, "lanes:backward").and_then(parse_lane_count);
    if oneway_forward {
        return (fwd.or(total).map(f64::from), None);
    }
    if oneway_backward {
        return (None, bwd.or(total).map(f64::from));
    }
    let center = tag(tags, "lanes:both_ways")
        .and_then(parse_lane_count)
        .unwrap_or(0);
    match (fwd, bwd, total) {
        (Some(f), Some(b), _) => (Some(f64::from(f)), Some(f64::from(b))),
        (Some(f), None, Some(t)) if t > f + center => {
            (Some(f64::from(f)), Some(f64::from(t - f - center)))
        }
        (None, Some(b), Some(t)) if t > b + center => {
            (Some(f64::from(t - b - center)), Some(f64::from(b)))
        }
        (Some(f), None, _) => (Some(f64::from(f)), None),
        (None, Some(b), _) => (None, Some(f64::from(b))),
        (None, None, Some(t)) => {
            let through = t.saturating_sub(center);
            let each = (through / 2).max(1);
            (Some(f64::from(each)), Some(f64::from(each)))
        }
        (None, None, None) => (None, None),
    }
}

// ------------------------------------------------------------------ access

/// Highway values the car network uses. These are the keys of OSRM's car
/// `speeds.highway` table except three left out on purpose:
/// `service` (driveways, parking aisles, and alleys; zone connectors stand
/// in for local access, and a zone model does not route through parking
/// lots), and `winter_road` and `ice_road` (seasonal).
pub const CAR_HIGHWAYS: [&str; 13] = [
    "motorway",
    "motorway_link",
    "trunk",
    "trunk_link",
    "primary",
    "primary_link",
    "secondary",
    "secondary_link",
    "tertiary",
    "tertiary_link",
    "unclassified",
    "residential",
    "living_street",
];

/// Access values that close a way to cars: OSRM car.lua
/// `access_tag_blacklist` minus the values OSRM treats as "restricted"
/// (open at the start or end of a trip). Of those restricted values,
/// `private` and `permit` stay closed here, because a zone model has no trip
/// ends on private roads; `destination`, `delivery`, `customers`,
/// `residents`, and `unknown` stay open, and their through-traffic limits are
/// not modeled.
pub const CAR_BLOCKED_ACCESS: [&str; 16] = [
    "no",
    "agricultural",
    "forestry",
    "emergency",
    "psv",
    "taxi",
    "share_taxi",
    "minibus",
    "bus",
    "foot",
    "emergency_vehicle",
    "restricted",
    "military",
    "official",
    "private",
    "permit",
];

/// Access values that open a way to cars: OSRM car.lua
/// `access_tag_whitelist` (lines 88-96).
pub const CAR_ACCESS_ALLOWED: [&str; 7] = [
    "yes",
    "motorcar",
    "motor_vehicle",
    "vehicle",
    "permissive",
    "designated",
    "hov",
];

/// Speed factor on a one-lane section where traffic alternates under signal
/// control (`oneway=alternating`): OSRM `WayHandlers.penalties`,
/// `lib/way_handlers.lua:439-444`, "scaling speed to take average waiting
/// time into account plus some more for start / stop".
pub const ALTERNATING_SPEED_FACTOR: f64 = 0.4;

/// True for a one-lane section with alternating traffic.
pub fn is_alternating(tags: &Tags) -> bool {
    tag(tags, "oneway") == Some("alternating")
}

/// OSRM car.lua `access_tags_hierarchy`.
pub const CAR_ACCESS_KEYS: [&str; 4] = ["motorcar", "motor_vehicle", "vehicle", "access"];
/// OSRM car.lua `restrictions`, used for `oneway:<mode>` keys.
pub const CAR_ONEWAY_KEYS: [&str; 3] = ["motorcar", "motor_vehicle", "vehicle"];
/// OSRM car.lua `construction_whitelist`.
pub const CONSTRUCTION_OK: [&str; 3] = ["no", "widening", "minor"];

/// Highway values the walk network uses: the keys of OSRM foot.lua
/// `speeds.highway`, plus `trunk`. OSRM leaves trunk roads out unless they
/// carry a foot tag; the OpenStreetMap wiki's 2021 US highway guidance uses
/// `trunk` for ordinary two-lane highways and warns that routers wrongly
/// assume walking is barred there, so a trunk way without `expressway=yes`
/// is walkable here.
pub const WALK_HIGHWAYS: [&str; 18] = [
    "primary",
    "primary_link",
    "secondary",
    "secondary_link",
    "tertiary",
    "tertiary_link",
    "unclassified",
    "residential",
    "living_street",
    "service",
    "track",
    "path",
    "steps",
    "pedestrian",
    "platform",
    "footway",
    "pier",
    "trunk",
];
/// OSRM foot.lua `access_tag_blacklist`.
pub const WALK_BLOCKED_ACCESS: [&str; 6] = [
    "no",
    "agricultural",
    "forestry",
    "private",
    "delivery",
    "use_sidepath",
];
/// OSRM foot.lua `access_tags_hierarchy`.
pub const WALK_ACCESS_KEYS: [&str; 2] = ["foot", "access"];

/// Highway values the bicycle network uses: the keys of OSRM bicycle.lua
/// `bicycle_speeds` and `pedestrian_speeds` (OSRM lets a rider push a bike
/// on footways, pedestrian streets, and steps), plus `trunk` for the reason
/// given at [`WALK_HIGHWAYS`].
pub const BIKE_HIGHWAYS: [&str; 17] = [
    "cycleway",
    "primary",
    "primary_link",
    "secondary",
    "secondary_link",
    "tertiary",
    "tertiary_link",
    "residential",
    "unclassified",
    "living_street",
    "service",
    "track",
    "path",
    "footway",
    "pedestrian",
    "steps",
    "trunk",
];
/// OSRM bicycle.lua `access_tag_blacklist`.
pub const BIKE_BLOCKED_ACCESS: [&str; 6] = [
    "no",
    "private",
    "agricultural",
    "forestry",
    "delivery",
    "use_sidepath",
];
/// OSRM bicycle.lua `access_tags_hierarchy`.
pub const BIKE_ACCESS_KEYS: [&str; 3] = ["bicycle", "vehicle", "access"];
/// OSRM bicycle.lua `opposite_cycleway_tags`.
pub const OPPOSITE_CYCLEWAY: [&str; 3] = ["opposite", "opposite_lane", "opposite_track"];

/// Why a way is not in a mode's network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Excluded {
    /// The highway value is not one the mode uses.
    HighwayValue,
    /// An access tag closes it to the mode.
    Access,
    /// Under construction, proposed, impassable, or an area outline.
    NotOpen,
    /// `oneway=reversible`: the direction changes by time of day.
    Reversible,
}

impl Excluded {
    pub fn label(self) -> &'static str {
        match self {
            Excluded::HighwayValue => "highway value not used by this mode",
            Excluded::Access => "closed by an access tag",
            Excluded::NotOpen => "under construction, proposed, impassable, or an area outline",
            Excluded::Reversible => "reversible direction (changes by time of day)",
        }
    }
}

/// Whether a mode may travel a way forward (in its drawing direction) and
/// backward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Passable {
    pub forward: bool,
    pub backward: bool,
}

/// `Tags.get_forward_backward_by_set` (OSRM `lib/tags.lua:46-66`): for each
/// key in order, `key:forward` and `key:backward`, falling back to `key`.
fn forward_backward<'a>(tags: &'a Tags, keys: &[&str]) -> (Option<&'a str>, Option<&'a str>) {
    let (mut fwd, mut bwd) = (None, None);
    for key in keys {
        if fwd.is_none() {
            fwd = tag(tags, &format!("{key}:forward"));
        }
        if bwd.is_none() {
            bwd = tag(tags, &format!("{key}:backward"));
        }
        if fwd.is_none() || bwd.is_none() {
            let common = tag(tags, key);
            fwd = fwd.or(common);
            bwd = bwd.or(common);
        }
        if fwd.is_some() && bwd.is_some() {
            break;
        }
    }
    (fwd, bwd)
}

fn first_of<'a>(tags: &'a Tags, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| tag(tags, k))
}

fn is_yes(v: Option<&str>) -> bool {
    matches!(v, Some("yes" | "1" | "true"))
}

fn is_no(v: Option<&str>) -> bool {
    matches!(v, Some("no" | "0" | "false"))
}

/// Shared closures: area outlines, construction, proposed, impassable
/// (OSRM `WayHandlers.blocked_ways`, `lib/way_handlers.lua:668-737`).
fn not_open(tags: &Tags, mode: Mode) -> bool {
    let hw = tag(tags, "highway").unwrap_or("");
    if mode == Mode::Car && tag(tags, "area") == Some("yes") {
        return true;
    }
    if hw == "construction" || hw == "proposed" {
        return true;
    }
    if mode != Mode::Walk
        && let Some(c) = tag(tags, "construction")
        && !CONSTRUCTION_OK.contains(&c)
    {
        return true;
    }
    if tag(tags, "impassable") == Some("yes") || tag(tags, "status") == Some("impassable") {
        return true;
    }
    mode != Mode::Car && tag(tags, "motorroad") == Some("yes")
}

/// Which directions cars may use a way, or why they may not.
/// Follows OSRM car.lua and `WayHandlers.access`, `WayHandlers.speed`, and
/// `WayHandlers.oneway` (`lib/way_handlers.lua:260-290`, `:293-326`,
/// `:598-643`).
///
/// - `oneway=reversible` closes the way (`lib/way_handlers.lua:720-725`);
///   `oneway=alternating` does not: traffic passes both ways in turn.
/// - A `highway=track` way is in the car network only when its car access
///   tag is in [`CAR_ACCESS_ALLOWED`] (for example `motor_vehicle=yes`), as
///   OSRM opens any highway value outside its speed table; a direction with
///   no access value of its own is closed. Forest and ranch roads signed
///   open to motor vehicles are the case that matters. Other values outside
///   [`CAR_HIGHWAYS`] stay closed whatever their tags.
pub fn car_passable(tags: &Tags) -> Result<Passable, Excluded> {
    let hw = tag(tags, "highway").unwrap_or("");
    if not_open(tags, Mode::Car) {
        return Err(Excluded::NotOpen);
    }
    let (fa, ba) = forward_backward(tags, &CAR_ACCESS_KEYS);
    let listed = CAR_HIGHWAYS.contains(&hw);
    if !listed {
        let allowed = |v: Option<&str>| v.is_some_and(|v| CAR_ACCESS_ALLOWED.contains(&v));
        if !(hw == "track" && (allowed(fa) || allowed(ba))) {
            return Err(Excluded::HighwayValue);
        }
    }
    let oneway_raw = tag(tags, "oneway");
    if oneway_raw == Some("reversible") {
        return Err(Excluded::Reversible);
    }
    let mut p = Passable {
        forward: !fa.is_some_and(|v| CAR_BLOCKED_ACCESS.contains(&v)),
        backward: !ba.is_some_and(|v| CAR_BLOCKED_ACCESS.contains(&v)),
    };
    if !listed {
        // OSRM `WayHandlers.speed`, `lib/way_handlers.lua:306-320`.
        p.forward &= fa.is_some();
        p.backward &= ba.is_some();
    }
    // oneway:motorcar, oneway:motor_vehicle, oneway:vehicle, then oneway.
    let oneway = CAR_ONEWAY_KEYS
        .iter()
        .find_map(|k| tag(tags, &format!("oneway:{k}")))
        .or(oneway_raw);
    match oneway {
        Some("-1") => p.forward = false,
        Some("yes" | "1" | "true") => p.backward = false,
        _ => {
            let junction = tag(tags, "junction");
            if (hw == "motorway" || matches!(junction, Some("roundabout" | "circular")))
                && oneway != Some("no")
            {
                p.backward = false;
            }
        }
    }
    if !p.forward && !p.backward {
        return Err(Excluded::Access);
    }
    Ok(p)
}

/// Which directions people may walk a way, or why they may not. Follows
/// OSRM foot.lua: one-way tags apply only through `oneway:foot`. A highway
/// value outside [`WALK_HIGHWAYS`] is still walkable when a foot access tag
/// allows it (OSRM `WayHandlers.speed`, `lib/way_handlers.lua:293-326`), for
/// example a cycleway tagged `foot=designated`.
pub fn walk_passable(tags: &Tags) -> Result<Passable, Excluded> {
    let hw = tag(tags, "highway").unwrap_or("");
    if not_open(tags, Mode::Walk) {
        return Err(Excluded::NotOpen);
    }
    let (fa, ba) = forward_backward(tags, &WALK_ACCESS_KEYS);
    let blocked = |v: Option<&str>| v.is_some_and(|v| WALK_BLOCKED_ACCESS.contains(&v));
    let listed =
        WALK_HIGHWAYS.contains(&hw) && !(hw == "trunk" && tag(tags, "expressway") == Some("yes"));
    if !listed {
        let opened = |v: Option<&str>| v.is_some_and(|v| !WALK_BLOCKED_ACCESS.contains(&v));
        if !(opened(fa) || opened(ba)) {
            return Err(Excluded::HighwayValue);
        }
    }
    let mut p = Passable {
        forward: !blocked(fa),
        backward: !blocked(ba),
    };
    match tag(tags, "oneway:foot") {
        Some("-1") => p.forward = false,
        Some("yes" | "1" | "true") => p.backward = false,
        _ => {}
    }
    if !p.forward && !p.backward {
        return Err(Excluded::Access);
    }
    Ok(p)
}

/// Which directions people may ride a bicycle on a way, or why they may
/// not. Follows OSRM bicycle.lua: the first access tag in the hierarchy
/// closes the whole way; one-way rules from `oneway:bicycle`, then `oneway`,
/// then roundabouts and motorways; an opposite cycleway (`cycleway=opposite`
/// and the like) opens the other direction. OSRM also lets a rider push a
/// bicycle the wrong way on a one-way street; this network does not, so
/// bicycle distances follow riding rules.
pub fn bike_passable(tags: &Tags) -> Result<Passable, Excluded> {
    let hw = tag(tags, "highway").unwrap_or("");
    if not_open(tags, Mode::Bike) {
        return Err(Excluded::NotOpen);
    }
    let access = first_of(tags, &BIKE_ACCESS_KEYS);
    if access.is_some_and(|v| BIKE_BLOCKED_ACCESS.contains(&v)) {
        return Err(Excluded::Access);
    }
    let (fa, ba) = forward_backward(tags, &BIKE_ACCESS_KEYS);
    let listed =
        BIKE_HIGHWAYS.contains(&hw) && !(hw == "trunk" && tag(tags, "expressway") == Some("yes"));
    if !listed {
        let opened = |v: Option<&str>| v.is_some_and(|v| !BIKE_BLOCKED_ACCESS.contains(&v));
        if !(opened(fa) || opened(ba)) {
            return Err(Excluded::HighwayValue);
        }
    }
    let blocked = |v: Option<&str>| v.is_some_and(|v| BIKE_BLOCKED_ACCESS.contains(&v));
    let mut p = Passable {
        forward: !blocked(fa),
        backward: !blocked(ba),
    };
    let implied =
        matches!(tag(tags, "junction"), Some("roundabout" | "circular")) || hw == "motorway";
    let ob = tag(tags, "oneway:bicycle");
    let ow = tag(tags, "oneway");
    let mut reverse = false;
    let mut oneway = false;
    if is_yes(ob) {
        p.backward = false;
        oneway = true;
    } else if is_no(ob) {
    } else if ob == Some("-1") {
        p.forward = false;
        reverse = true;
        oneway = true;
    } else if is_yes(ow) {
        p.backward = false;
        oneway = true;
    } else if is_no(ow) {
    } else if ow == Some("-1") {
        p.forward = false;
        reverse = true;
        oneway = true;
    } else if implied {
        p.backward = false;
        oneway = true;
    }
    if oneway && !implied {
        let opp = |k: &str| tag(tags, k).is_some_and(|v| OPPOSITE_CYCLEWAY.contains(&v));
        if opp("cycleway") || opp("cycleway:both") || opp("cycleway:left") || opp("cycleway:right")
        {
            if reverse {
                p.forward = !blocked(fa);
            } else {
                p.backward = !blocked(ba);
            }
        }
    }
    if !p.forward && !p.backward {
        return Err(Excluded::Access);
    }
    Ok(p)
}

/// Which directions a mode may use a way.
pub fn passable(tags: &Tags, mode: Mode) -> Result<Passable, Excluded> {
    match mode {
        Mode::Car => car_passable(tags),
        Mode::Walk => walk_passable(tags),
        Mode::Bike => bike_passable(tags),
    }
}

// ------------------------------------------------------------------ nodes

/// OSRM car.lua `barrier_whitelist`.
pub const CAR_BARRIER_OK: [&str; 8] = [
    "cattle_grid",
    "border_control",
    "toll_booth",
    "sally_port",
    "no",
    "entrance",
    "height_restrictor",
    "arch",
];
/// OSRM car.lua `barrier_penalties`: passable after a wait. The 60-second
/// wait is not modeled.
pub const CAR_BARRIER_PENALTY: [&str; 2] = ["gate", "lift_gate"];
/// OSRM car.lua `restricted_access_tag_list`: access values that do not
/// make a node a barrier.
pub const CAR_RESTRICTED_ACCESS: [&str; 7] = [
    "private",
    "delivery",
    "destination",
    "customers",
    "permit",
    "residents",
    "unknown",
];
/// OSRM car.lua `access_tag_blacklist` (the full list, for nodes).
pub const CAR_NODE_BLACKLIST: [&str; 20] = [
    "no",
    "agricultural",
    "forestry",
    "emergency",
    "psv",
    "taxi",
    "share_taxi",
    "minibus",
    "bus",
    "foot",
    "emergency_vehicle",
    "restricted",
    "military",
    "official",
    "customers",
    "private",
    "delivery",
    "destination",
    "permit",
    "residents",
];
/// OSRM foot.lua and bicycle.lua `barrier_blacklist`.
pub const NONMOTOR_BARRIER_BLOCKED: [&str; 3] = ["yes", "wall", "fence"];

/// True when a node stops a mode from passing. Follows OSRM `process_node`
/// in car.lua, foot.lua, and bicycle.lua: a node access tag decides when
/// present; otherwise the `barrier` value does, with OSRM's exceptions for
/// rising bollards, flush or lowered kerbs, kerbs at crossings, and audible
/// livestock fences. Height restrictors pass (vehicle height checks are not
/// modeled).
pub fn node_blocks(tags: &Tags, mode: Mode) -> bool {
    if tags.is_empty() {
        return false;
    }
    let (keys, blacklist): (&[&str], &[&str]) = match mode {
        Mode::Car => (&CAR_ACCESS_KEYS, &CAR_NODE_BLACKLIST),
        Mode::Walk => (&WALK_ACCESS_KEYS, &WALK_BLOCKED_ACCESS),
        Mode::Bike => (&BIKE_ACCESS_KEYS, &BIKE_BLOCKED_ACCESS),
    };
    if let Some(a) = first_of(tags, keys) {
        return match mode {
            Mode::Car => blacklist.contains(&a) && !CAR_RESTRICTED_ACCESS.contains(&a),
            _ => blacklist.contains(&a),
        };
    }
    let Some(barrier) = tag(tags, "barrier") else {
        return false;
    };
    let audible_fence =
        barrier == "fence" && matches!(tag(tags, "sensory"), Some("audible" | "audio"));
    let rising = tag(tags, "bollard") == Some("rising");
    match mode {
        Mode::Car => {
            let flat_kerb = matches!(tag(tags, "kerb"), Some("lowered" | "flush"));
            let crossing_kerb = barrier == "kerb" && tag(tags, "highway") == Some("crossing");
            !(CAR_BARRIER_OK.contains(&barrier)
                || CAR_BARRIER_PENALTY.contains(&barrier)
                || rising
                || flat_kerb
                || crossing_kerb
                || audible_fence)
        }
        _ => NONMOTOR_BARRIER_BLOCKED.contains(&barrier) && !rising && !audible_fence,
    }
}

/// Signal direction on a node: `traffic_signals:direction=forward` or
/// `backward` limits it to travel in or against the way's drawing direction.
/// When that key is absent, `direction` is read the same way (OSRM
/// `lib/obstacles.lua:19-23`: "traffic_signals:direction trumps direction").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalDir {
    Both,
    Forward,
    Backward,
}

/// The node's traffic signal, if it has one (`highway=traffic_signals`).
pub fn signal(tags: &Tags) -> Option<SignalDir> {
    if tag(tags, "highway") != Some("traffic_signals") {
        return None;
    }
    let dir = tag(tags, "traffic_signals:direction").or_else(|| tag(tags, "direction"));
    Some(match dir {
        Some("forward") => SignalDir::Forward,
        Some("backward") => SignalDir::Backward,
        _ => SignalDir::Both,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn maxspeed_units() {
        assert_eq!(parse_maxspeed("35 mph"), MaxSpeed::Mph(35.0));
        assert_eq!(parse_maxspeed("35mph"), MaxSpeed::Mph(35.0));
        assert_eq!(parse_maxspeed("35 MPH"), MaxSpeed::Mph(35.0));
        let MaxSpeed::Mph(v) = parse_maxspeed("50") else {
            panic!()
        };
        assert!((v - 50.0 / 1.609344).abs() < 1e-12);
        let MaxSpeed::Mph(v) = parse_maxspeed("80 km/h") else {
            panic!()
        };
        assert!((v - 80.0 / 1.609344).abs() < 1e-12);
        let MaxSpeed::Mph(v) = parse_maxspeed("10 knots") else {
            panic!()
        };
        assert!((v - 18.52 / 1.609344).abs() < 1e-12);
        assert_eq!(parse_maxspeed("35 mph;25 mph"), MaxSpeed::Mph(35.0));
        for bad in [
            "none", "signals", "US:urban", "walk", "", "mph", "250", "2 mph", "35 mpg",
        ] {
            assert_eq!(parse_maxspeed(bad), MaxSpeed::Unreadable, "{bad}");
        }
    }

    #[test]
    fn directional_speeds() {
        let tags = t(&[("maxspeed", "40 mph"), ("maxspeed:backward", "30 mph")]);
        let (f, b, bad, list) = posted_speeds(&tags);
        assert_eq!((f, b, bad, list), (Some(40.0), Some(30.0), false, false));
        let tags = t(&[("maxspeed", "none")]);
        assert_eq!(posted_speeds(&tags), (None, None, true, false));
    }

    #[test]
    fn lanes_split() {
        assert_eq!(
            tagged_lanes(&t(&[("lanes", "4")]), false, false),
            (Some(2.0), Some(2.0))
        );
        assert_eq!(
            tagged_lanes(&t(&[("lanes", "3")]), false, false),
            (Some(1.0), Some(1.0))
        );
        assert_eq!(
            tagged_lanes(&t(&[("lanes", "5")]), false, false),
            (Some(2.0), Some(2.0))
        );
        assert_eq!(
            tagged_lanes(&t(&[("lanes", "1")]), false, false),
            (Some(1.0), Some(1.0))
        );
        assert_eq!(
            tagged_lanes(&t(&[("lanes", "3")]), true, false),
            (Some(3.0), None)
        );
        assert_eq!(
            tagged_lanes(&t(&[("lanes", "2")]), false, true),
            (None, Some(2.0))
        );
        assert_eq!(
            tagged_lanes(&t(&[("lanes", "3"), ("lanes:forward", "2")]), false, false),
            (Some(2.0), Some(1.0))
        );
        assert_eq!(
            tagged_lanes(
                &t(&[
                    ("lanes", "5"),
                    ("lanes:forward", "2"),
                    ("lanes:both_ways", "1")
                ]),
                false,
                false
            ),
            (Some(2.0), Some(2.0))
        );
        assert_eq!(
            tagged_lanes(&t(&[("lanes", "x")]), false, false),
            (None, None)
        );
        assert_eq!(tagged_lanes(&t(&[]), false, false), (None, None));
    }

    #[test]
    fn car_oneway_rules() {
        let p = car_passable(&t(&[("highway", "residential")])).unwrap();
        assert!(p.forward && p.backward);
        let p = car_passable(&t(&[("highway", "residential"), ("oneway", "yes")])).unwrap();
        assert!(p.forward && !p.backward);
        let p = car_passable(&t(&[("highway", "residential"), ("oneway", "-1")])).unwrap();
        assert!(!p.forward && p.backward);
        let p = car_passable(&t(&[("highway", "motorway")])).unwrap();
        assert!(p.forward && !p.backward);
        let p = car_passable(&t(&[("highway", "motorway"), ("oneway", "no")])).unwrap();
        assert!(p.forward && p.backward);
        let p = car_passable(&t(&[("highway", "primary"), ("junction", "roundabout")])).unwrap();
        assert!(p.forward && !p.backward);
        // OSRM implies no one-way rule for motorway_link.
        let p = car_passable(&t(&[("highway", "motorway_link")])).unwrap();
        assert!(p.forward && p.backward);
        let p = car_passable(&t(&[
            ("highway", "residential"),
            ("oneway", "yes"),
            ("oneway:vehicle", "no"),
        ]))
        .unwrap();
        assert!(p.forward && p.backward);
        assert_eq!(
            car_passable(&t(&[("highway", "primary"), ("oneway", "reversible")])),
            Err(Excluded::Reversible)
        );
        let p = car_passable(&t(&[("highway", "primary"), ("oneway", "alternating")])).unwrap();
        assert!(p.forward && p.backward);
    }

    #[test]
    fn car_access_rules() {
        assert_eq!(
            car_passable(&t(&[("highway", "service")])),
            Err(Excluded::HighwayValue)
        );
        assert_eq!(
            car_passable(&t(&[("highway", "footway")])),
            Err(Excluded::HighwayValue)
        );
        assert_eq!(
            car_passable(&t(&[("highway", "residential"), ("access", "private")])),
            Err(Excluded::Access)
        );
        assert!(car_passable(&t(&[("highway", "residential"), ("access", "destination")])).is_ok());
        // motor_vehicle outranks access.
        assert!(
            car_passable(&t(&[
                ("highway", "residential"),
                ("access", "no"),
                ("motor_vehicle", "yes")
            ]))
            .is_ok()
        );
        let p = car_passable(&t(&[
            ("highway", "residential"),
            ("vehicle:backward", "no"),
        ]))
        .unwrap();
        assert!(p.forward && !p.backward);
        assert_eq!(
            car_passable(&t(&[("highway", "primary"), ("construction", "major")])),
            Err(Excluded::NotOpen)
        );
        assert!(car_passable(&t(&[("highway", "primary"), ("construction", "minor")])).is_ok());
        assert_eq!(
            car_passable(&t(&[("highway", "construction")])),
            Err(Excluded::NotOpen)
        );
    }

    #[test]
    fn walk_rules() {
        let p = walk_passable(&t(&[("highway", "footway")])).unwrap();
        assert!(p.forward && p.backward);
        // oneway applies to walking only through oneway:foot.
        let p = walk_passable(&t(&[("highway", "residential"), ("oneway", "yes")])).unwrap();
        assert!(p.forward && p.backward);
        assert_eq!(
            walk_passable(&t(&[("highway", "motorway")])),
            Err(Excluded::HighwayValue)
        );
        assert!(walk_passable(&t(&[("highway", "trunk")])).is_ok());
        assert_eq!(
            walk_passable(&t(&[("highway", "trunk"), ("expressway", "yes")])),
            Err(Excluded::HighwayValue)
        );
        assert!(walk_passable(&t(&[("highway", "cycleway"), ("foot", "designated")])).is_ok());
        assert_eq!(
            walk_passable(&t(&[("highway", "cycleway")])),
            Err(Excluded::HighwayValue)
        );
        assert_eq!(
            walk_passable(&t(&[("highway", "footway"), ("access", "private")])),
            Err(Excluded::Access)
        );
    }

    #[test]
    fn bike_rules() {
        let p = bike_passable(&t(&[("highway", "residential"), ("oneway", "yes")])).unwrap();
        assert!(p.forward && !p.backward);
        let p = bike_passable(&t(&[
            ("highway", "residential"),
            ("oneway", "yes"),
            ("oneway:bicycle", "no"),
        ]))
        .unwrap();
        assert!(p.forward && p.backward);
        let p = bike_passable(&t(&[
            ("highway", "residential"),
            ("oneway", "yes"),
            ("cycleway", "opposite"),
        ]))
        .unwrap();
        assert!(p.forward && p.backward);
        assert_eq!(
            bike_passable(&t(&[("highway", "motorway")])),
            Err(Excluded::HighwayValue)
        );
        assert_eq!(
            bike_passable(&t(&[("highway", "residential"), ("bicycle", "no")])),
            Err(Excluded::Access)
        );
        assert!(bike_passable(&t(&[("highway", "footway")])).is_ok());
    }

    #[test]
    fn barriers() {
        assert!(node_blocks(&t(&[("barrier", "bollard")]), Mode::Car));
        assert!(!node_blocks(&t(&[("barrier", "bollard")]), Mode::Walk));
        assert!(!node_blocks(&t(&[("barrier", "bollard")]), Mode::Bike));
        assert!(!node_blocks(&t(&[("barrier", "gate")]), Mode::Car));
        assert!(!node_blocks(
            &t(&[("barrier", "bollard"), ("bollard", "rising")]),
            Mode::Car
        ));
        assert!(!node_blocks(
            &t(&[("barrier", "bollard"), ("motor_vehicle", "yes")]),
            Mode::Car
        ));
        assert!(!node_blocks(
            &t(&[("barrier", "gate"), ("access", "private")]),
            Mode::Car
        ));
        assert!(node_blocks(
            &t(&[("barrier", "gate"), ("access", "no")]),
            Mode::Car
        ));
        assert!(node_blocks(&t(&[("barrier", "fence")]), Mode::Walk));
        assert!(!node_blocks(
            &t(&[("highway", "traffic_signals")]),
            Mode::Car
        ));
        assert!(!node_blocks(&t(&[]), Mode::Car));
    }

    #[test]
    fn signals() {
        assert_eq!(
            signal(&t(&[("highway", "traffic_signals")])),
            Some(SignalDir::Both)
        );
        assert_eq!(
            signal(&t(&[
                ("highway", "traffic_signals"),
                ("traffic_signals:direction", "forward")
            ])),
            Some(SignalDir::Forward)
        );
        assert_eq!(signal(&t(&[("highway", "crossing")])), None);
    }
}
