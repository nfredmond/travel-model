//! Where every default value comes from, and the notices that carry
//! defaults, assumptions, and gaps to the planner.
//!
//! Each published table the builder uses has one [`Source`] entry. Every
//! default value in [`crate::defaults`] names its source by [`SourceId`], and
//! every network the builder returns lists the sources it used and the
//! notices it raised. A value that could not be checked against a primary
//! source carries the text `[VERIFY: ...]` in its notice.

use serde::{Deserialize, Serialize};

/// A published document the builder takes default values from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SourceId {
    /// FHWA, *Sample Methodologies for Regional Emissions Analysis in Small
    /// Urban and Rural Areas*, Appendix (free-flow speed and capacity tables
    /// taken from NCHRP Report 387, 1997).
    FhwaSampleMethodologies,
    /// Metropolitan Transportation Commission, Travel Model One (the donor
    /// model): speed and capacity table and speed-flow curves.
    MtcTravelModelOne,
    /// Project OSRM routing profiles (`car.lua`, `foot.lua`, `bicycle.lua`).
    OsrmProfiles,
    /// OpenStreetMap wiki, `Key:lanes`, section "Assumptions".
    OsmWikiLanes,
    /// OpenStreetMap wiki, "United States/2021 Highway Classification Guidance".
    OsmWikiUsHighways,
    /// A judgment made for this builder, stated in the notice that uses it.
    BuilderJudgment,
}

/// Citation details for a [`SourceId`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub id: SourceId,
    /// Author or publisher.
    pub publisher: String,
    pub title: String,
    /// Year of the document or of the version used.
    pub year: String,
    pub url: String,
    /// The tables or lines taken from it.
    pub used_for: String,
    /// When the values were checked against the document.
    pub checked: String,
    pub license: String,
}

/// The date every table below was checked against its source.
pub const CHECKED_ON: &str = "2026-11-15";

/// Citation details for a source.
pub fn source(id: SourceId) -> Source {
    match id {
        SourceId::FhwaSampleMethodologies => Source {
            id,
            publisher: "Federal Highway Administration, Office of Planning, Environment, and Realty"
                .into(),
            title: "Sample Methodologies for Regional Emissions Analysis in Small Urban and Rural \
                    Areas, Appendix: Parameters and Defaults Values for Use with the BPR Formula \
                    for Estimating Speed (tables cite NCHRP Report 387, Planning Techniques to \
                    Estimate Speeds and Service Volumes for Planning Applications, Transportation \
                    Research Board, 1997)"
                .into(),
            year: "page updated 2017-06-28; tables from NCHRP Report 387 (1997)".into(),
            url: "https://www.fhwa.dot.gov/environMent/air_quality/conformity/research/sample_methodologies/emismeth07.cfm".into(),
            used_for: "Free-flow speed equations from posted speed; signal delay defaults; \
                       example default capacities per lane by functional class, area type, and \
                       terrain; the statement that the original BPR formula uses a = 0.15 and \
                       b = 4. Its example free-flow speed table and its updated BPR parameters \
                       (b = 10) are no longer used."
                .into(),
            checked: CHECKED_ON.into(),
            license: "United States government work".into(),
        },
        SourceId::MtcTravelModelOne => Source {
            id,
            publisher: "Metropolitan Transportation Commission (Bay Area Metro)".into(),
            title: "Travel Model One, model-files/scripts/block/SpeedCapacity_1hour.block and \
                    SpeedFlowCurve.block; facility and area type codes from the Master Network \
                    Look-up Tables page"
                .into(),
            year: "repository at commit 69217ac37f4d59f2a70a699da2c1800daac249f6 (2026-10-23); \
                   SpeedCapacity_1hour.block last changed 2020-02-17, SpeedFlowCurve.block \
                   2019-10-17"
                .into(),
            url: "https://github.com/BayAreaMetro/travel-model-one/tree/69217ac37f4d59f2a70a699da2c1800daac249f6/model-files/scripts/block".into(),
            used_for: "Freeway ramp speed and capacity by area type; free-flow speeds where the \
                       region has too few posted speeds; the collector capacity checked against \
                       local streets; the freeway volume-delay curve"
                .into(),
            checked: CHECKED_ON.into(),
            license: "Values cited; the repository states no license and no file is copied"
                .into(),
        },
        SourceId::OsrmProfiles => Source {
            id,
            publisher: "Project OSRM contributors".into(),
            title: "OSRM routing profiles profiles/car.lua, profiles/foot.lua, profiles/bicycle.lua"
                .into(),
            year: "release v26.11.0, 2026-11-01 (commit 00338a142ace7c0b92d74c630e230f074296ab30)"
                .into(),
            url: "https://github.com/Project-OSRM/osrm-backend/tree/v26.11.0/profiles".into(),
            used_for: "Highway values each mode may use; access tag lists; barrier lists; \
                       oneway rules; the speed factor for alternating one-lane sections; the \
                       default speed for tracks open to motor vehicles; reading the direction \
                       key on signal nodes"
                .into(),
            checked: CHECKED_ON.into(),
            license: "BSD 2-Clause, Copyright (c) 2017, Project OSRM contributors".into(),
        },
        SourceId::OsmWikiLanes => Source {
            id,
            publisher: "OpenStreetMap wiki contributors".into(),
            title: "Key:lanes, section \"Assumptions\"".into(),
            year: "revision 2971941, 2026-03-29".into(),
            url: "https://wiki.openstreetmap.org/w/index.php?title=Key:lanes&oldid=2971941".into(),
            used_for: "Assumed lane counts when a way has no lanes tag (the builder departs \
                       from the table for two-way unclassified roads and tracks, and says so)"
                .into(),
            checked: CHECKED_ON.into(),
            license: "Facts cited; wiki text is CC BY-SA 2.0 and is not copied".into(),
        },
        SourceId::OsmWikiUsHighways => Source {
            id,
            publisher: "OpenStreetMap wiki contributors".into(),
            title: "United States/2021 Highway Classification Guidance".into(),
            year: "revision 3078374, 2026-09-12".into(),
            url: "https://wiki.openstreetmap.org/w/index.php?title=United_States/2021_Highway_Classification_Guidance&oldid=3078374".into(),
            used_for: "highway=trunk marks the most important non-motorway roads, including \
                       ordinary two-lane rural highways (its example photo is US 7 in Charlotte, \
                       Vermont); expressways carry expressway=yes; the page notes that some \
                       routers assume walking and cycling are barred on trunk roads and asks \
                       mappers to add explicit foot and bicycle tags. It does not map highway \
                       values to arterial, collector, or local; that mapping is this builder's \
                       judgment."
                .into(),
            checked: CHECKED_ON.into(),
            license: "Facts cited; wiki text is CC BY-SA 2.0 and is not copied".into(),
        },
        SourceId::BuilderJudgment => Source {
            id,
            publisher: "This network builder".into(),
            title: "Judgments stated in the notices".into(),
            year: "2026".into(),
            url: String::new(),
            used_for: "Choices no published table covers; each is named in a notice".into(),
            checked: CHECKED_ON.into(),
            license: String::new(),
        },
    }
}

/// How much a notice matters to the planner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Severity {
    /// A fact about the data or a default that was applied.
    Info,
    /// A default or gap that changes results and deserves review.
    Warning,
}

/// One message for the planner: a default applied, an assumption made, or a
/// gap in the data.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Notice {
    pub severity: Severity,
    /// Short topic, for grouping in the app (for example "speed", "capacity").
    pub topic: String,
    pub message: String,
    /// The source of any published value the message uses.
    pub source: Option<SourceId>,
}

impl Notice {
    pub fn info(topic: &str, message: impl Into<String>, source: Option<SourceId>) -> Self {
        Notice {
            severity: Severity::Info,
            topic: topic.into(),
            message: message.into(),
            source,
        }
    }

    pub fn warning(topic: &str, message: impl Into<String>, source: Option<SourceId>) -> Self {
        Notice {
            severity: Severity::Warning,
            topic: topic.into(),
            message: message.into(),
            source,
        }
    }

    /// True when the message holds a value still to be checked.
    pub fn needs_verification(&self) -> bool {
        self.message.contains("[VERIFY")
    }
}
