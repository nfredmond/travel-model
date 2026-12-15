//! Notices: every default, assumption, and gap the planner should see.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// A stated default or method.
    Info,
    /// Something that may make results less reliable.
    Warning,
}

/// One statement for the app to show.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitNotice {
    /// Short stable key, for example `service-day` or `fares`.
    pub topic: String,
    pub severity: Severity,
    /// Plain-language statement with the number and its source.
    pub message: String,
    /// Where a published value comes from, with the date it was read.
    pub source: Option<String>,
}

impl TransitNotice {
    pub fn info(topic: &str, message: impl Into<String>) -> Self {
        Self {
            topic: topic.into(),
            severity: Severity::Info,
            message: message.into(),
            source: None,
        }
    }

    pub fn warning(topic: &str, message: impl Into<String>) -> Self {
        Self {
            topic: topic.into(),
            severity: Severity::Warning,
            message: message.into(),
            source: None,
        }
    }

    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }
}

/// Sources cited by more than one notice.
pub mod sources {
    /// MTC Travel Model One transit skim script.
    pub const TM1_TRANSIT_SKIMS: &str = "MTC Travel Model One, model-files/scripts/skims/TransitSkims.job, \
         github.com/BayAreaMetro/travel-model-one (master branch), read 2026-11-15";
    /// MTC Travel Model One network coding page.
    pub const TM1_NETWORK_CODING: &str = "MTC Travel Model One wiki, TransitNetworkCoding page \
         (edited 2021-07-01), github.com/BayAreaMetro/modeling-website/wiki/TransitNetworkCoding, read 2026-11-15";
    /// Conveyal R5 routing worker.
    pub const R5_RAPTOR: &str = "Conveyal R5, src/main/java/com/conveyal/r5/profile/FastRaptorWorker.java \
         and ProfileRequest.java (dev branch, MIT license), github.com/conveyal/r5, read 2026-11-15";
    /// Walk circuity study.
    pub const BOEING_CIRCUITY: &str = "Boeing, G. (2019), \"The Morphology and Circuity of Walkable and \
         Drivable Street Networks,\" in The Mathematics of Urban Morphology (Birkhauser), Table 1, \
         https://doi.org/10.31235/osf.io/edj2s, read 2026-11-15";
    /// The donor model pack.
    pub const PACK_TOUR_MODE_CHOICE: &str = "packs/mtc-tm1/configs/tour_mode_choice.yaml and \
         tour_mode_choice.csv (ActivitySim 1.6.0 prototype_mtc)";
    /// The hours the donor model can schedule a trip.
    pub const PACK_TOUR_HOURS: &str = "packs/mtc-tm1/configs/tour_departure_and_duration_alternatives.csv \
         (start and end hours 5 to 23) and network_los.yaml skim_time_periods";
    /// The donor's availability rules for the premium classes.
    pub const PACK_AVAILABILITY: &str = "packs/mtc-tm1/configs/tour_mode_choice_annotate_choosers_preprocessor.csv \
         (walk_commuter_available and the like) and trip_mode_choice_annotate_trips_preprocessor.csv";
    /// How Cube's TRNBUILD, which built TM1's skims, sets wait time.
    pub const BENTLEY_TRNBUILD: &str = "Bentley CUBE CONNECT Edition Help, \"Introduction to TRNBUILD\" \
         (\"Traditionally, a line's wait time is calculated as one-half of its headway\"; IWAITMAX caps \
         the wait for the first boarding), docs.bentley.com, read 2026-11-15";
    /// TM1's initial wait caps.
    pub const TM1_COMBINED_HEADWAYS: &str = "MTC Travel Model One, \
         model-files/scripts/block/transit_combined_headways.block (factor IWAITMAX = 25 for mode 130, \
         Caltrain, and modes 100 to 104, ferries), github.com/BayAreaMetro/travel-model-one (master \
         branch), read 2026-11-15";
    /// TM1's walk-to-transit sub-zones.
    pub const TM1_WALK_BUFFERS: &str = "MTC Travel Model One wiki, WalkAccessBuffers page (2012-01-27; \
         short walk one-third of a mile, long walk two-thirds, the rest \"cannot be accessed on foot \
         from transit\", as shares of each zone's activity), \
         github.com/BayAreaMetro/modeling-website/wiki/WalkAccessBuffers, read 2026-11-15";
    /// The GTFS Schedule reference.
    pub const GTFS_REFERENCE: &str = "GTFS Schedule reference (github.com/google/transit, \
         gtfs/spec/en/reference.md), read 2026-11-15";
}
