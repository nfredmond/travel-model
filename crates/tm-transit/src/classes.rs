//! The five transit path classes of MTC Travel Model One and how GTFS route
//! types map to them.
//!
//! Source: MTC Travel Model One, `model-files/scripts/skims/TransitSkims.job`
//! (github.com/BayAreaMetro/travel-model-one, master branch, read
//! 2026-11-15). Its header defines the hierarchy: "(1) commuter rail; (2)
//! heavy rail; (3) express bus; (4) light rail/ferry; (5) local bus. All modes
//! lower than the line-haul mode are made available when skimming the
//! line-haul mode path." Each class's key in-vehicle time is the time on that
//! class's own modes (`token_ivt = 'ivtCOM'`, `'ivtHVY'`, `'ivtEXP'`,
//! `'ivtLRF'`, `'ivtLOC'`), and ferry time is kept apart inside the light
//! rail and ferry class (`ivtFerry`, modes 100 to 109).
//!
//! GTFS route types have no MTC equivalent, so the mapping in
//! [`classify_route_type`] is this crate's own decision, stated in each
//! [`RouteTypeRule`].

use serde::{Deserialize, Serialize};

/// An MTC Travel Model One transit path class, ordered from the bottom of
/// the hierarchy (local bus) to the top (commuter rail).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PathClass {
    /// Local bus ("short-haul basic").
    Loc,
    /// Light rail and ferry ("short-haul premium").
    Lrf,
    /// Express bus ("medium-haul basic").
    Exp,
    /// Heavy rail, BART in the Bay Area ("medium-haul premium").
    Hvy,
    /// Commuter rail ("long-haul premium").
    Com,
}

impl PathClass {
    /// Bottom of the hierarchy first.
    pub const ALL: [PathClass; 5] = [
        PathClass::Loc,
        PathClass::Lrf,
        PathClass::Exp,
        PathClass::Hvy,
        PathClass::Com,
    ];

    /// The code in skim names, for example `LOC` in `WLK_LOC_WLK_TOTIVT`.
    pub fn code(self) -> &'static str {
        match self {
            PathClass::Loc => "LOC",
            PathClass::Lrf => "LRF",
            PathClass::Exp => "EXP",
            PathClass::Hvy => "HVY",
            PathClass::Com => "COM",
        }
    }

    /// Plain-language name.
    pub fn label(self) -> &'static str {
        match self {
            PathClass::Loc => "local bus",
            PathClass::Lrf => "light rail or ferry",
            PathClass::Exp => "express bus",
            PathClass::Hvy => "heavy rail",
            PathClass::Com => "commuter rail",
        }
    }

    /// Whether a path of class `self` may ride a route of class `route`:
    /// its own class and every class below it.
    pub fn may_use(self, route: PathClass) -> bool {
        route <= self
    }
}

/// What a GTFS route type becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteTypeRule {
    /// `None`: the route is left out of the skims.
    pub class: Option<PathClass>,
    /// Counts toward `FERRYIVT`.
    pub ferry: bool,
    /// Why, in plain language.
    pub reason: &'static str,
}

/// Maps a GTFS route type, basic (0 to 12) or extended (100 to 1702, from
/// the GTFS extended route types table,
/// developers.google.com/transit/gtfs/reference/extended-route-types, read
/// 2026-11-15), to an MTC path class.
pub fn classify_route_type(t: u16) -> RouteTypeRule {
    use PathClass::*;
    let r = |class, ferry, reason| RouteTypeRule {
        class: Some(class),
        ferry,
        reason,
    };
    match t {
        2 | 100..=117 => r(
            Com,
            false,
            "rail and railway services (GTFS 2, 100 to 117) are commuter rail, MTC's long-haul premium class",
        ),
        1 | 400..=404 => r(
            Hvy,
            false,
            "subway, metro, and urban railway (GTFS 1, 400 to 404) are heavy rail, MTC's medium-haul premium class",
        ),
        12 | 405 => r(
            Hvy,
            false,
            "monorail (GTFS 12, 405) runs on its own grade-separated guideway, so it is treated as heavy rail",
        ),
        702 | 200..=209 => r(
            Exp,
            false,
            "express bus and coach services (GTFS 702, 200 to 209) are express bus, MTC's medium-haul basic class",
        ),
        4 | 1000 | 1200 | 1502 => r(
            Lrf,
            true,
            "ferry and water transport (GTFS 4, 1000, 1200, 1502) are in MTC's light rail and ferry class and count as ferry time",
        ),
        0 | 5 | 900..=906 => r(
            Lrf,
            false,
            "tram, streetcar, light rail, and cable tram (GTFS 0, 5, 900 to 906) are in MTC's light rail and ferry class",
        ),
        6 | 7 | 1300..=1307 | 1400 => r(
            Lrf,
            false,
            "aerial lifts and funiculars (GTFS 6, 7, 1300 to 1307, 1400) are short fixed-guideway services, placed with light rail",
        ),
        3 | 11 | 700 | 701 | 703..=716 | 800 => r(
            Loc,
            false,
            "bus and trolleybus services (GTFS 3, 11, 700 to 716 except 702, 800) are local bus, MTC's short-haul basic class",
        ),
        1100 => RouteTypeRule {
            class: None,
            ferry: false,
            reason: "air service (GTFS 1100) is not urban transit and is left out",
        },
        _ => r(
            Loc,
            false,
            "this route type (taxi, miscellaneous, or not in the GTFS tables) is treated as local bus",
        ),
    }
}

/// True when a bus route's name suggests express or commuter service that the
/// planner may want to reclassify as express bus.
pub fn looks_like_express(short_name: &str, long_name: &str) -> bool {
    let s = format!("{short_name} {long_name}").to_ascii_lowercase();
    ["express", "commuter", "link"].iter().any(|w| {
        s.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|t| t == *w)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hierarchy_lets_a_class_use_lower_classes_only() {
        use PathClass::*;
        assert!(Com.may_use(Loc) && Com.may_use(Hvy) && Com.may_use(Com));
        assert!(Exp.may_use(Lrf) && Exp.may_use(Loc));
        assert!(!Exp.may_use(Hvy) && !Lrf.may_use(Exp) && !Loc.may_use(Lrf));
        assert_eq!(
            PathClass::ALL.map(|c| c.code()),
            ["LOC", "LRF", "EXP", "HVY", "COM"]
        );
    }

    #[test]
    fn route_types_map_to_classes() {
        use PathClass::*;
        let c = |t| classify_route_type(t).class;
        assert_eq!(c(3), Some(Loc));
        assert_eq!(c(700), Some(Loc));
        assert_eq!(c(702), Some(Exp));
        assert_eq!(c(202), Some(Exp));
        assert_eq!(c(0), Some(Lrf));
        assert_eq!(c(900), Some(Lrf));
        assert_eq!(c(1), Some(Hvy));
        assert_eq!(c(401), Some(Hvy));
        assert_eq!(c(2), Some(Com));
        assert_eq!(c(106), Some(Com));
        assert_eq!(c(1100), None);
        assert_eq!(c(1700), Some(Loc));
        assert!(classify_route_type(4).ferry && classify_route_type(1200).ferry);
        assert!(!classify_route_type(0).ferry);
        assert_eq!(c(4), Some(Lrf));
    }

    #[test]
    fn express_names() {
        assert!(looks_like_express("86", "Montpelier LINK Express"));
        assert!(looks_like_express("96", "Franklin County Commuter"));
        assert!(!looks_like_express("1", "Williston"));
        assert!(
            !looks_like_express("2", "Linkletter Ave"),
            "whole words only"
        );
    }
}
