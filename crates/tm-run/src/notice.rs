//! Notices from every stage of a run, in one form.
//!
//! Each builder crate states its defaults, estimates, and data gaps in its
//! own notice type. A run gathers them all, with the stage that raised them,
//! so the planner reads one list (`notices.json` in the run folder).

use serde::{Deserialize, Serialize};

/// How serious a notice is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// A fact, a source, or a choice the planner should know about.
    Info,
    /// A gap, a default, or an estimate that can move results.
    Warning,
}

/// One notice.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RunNotice {
    /// The stage that raised it (see [`crate::Stage::id`]).
    pub stage: String,
    /// A short topic, for example `landuse-parking-cost` or `skims`.
    pub topic: String,
    pub severity: Severity,
    pub message: String,
    /// Where a value or method comes from, when the notice cites one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl RunNotice {
    pub fn info(stage: &str, topic: &str, message: impl Into<String>) -> Self {
        RunNotice {
            stage: stage.into(),
            topic: topic.into(),
            severity: Severity::Info,
            message: message.into(),
            source: None,
        }
    }

    pub fn warning(stage: &str, topic: &str, message: impl Into<String>) -> Self {
        RunNotice {
            severity: Severity::Warning,
            ..RunNotice::info(stage, topic, message)
        }
    }

    pub fn with_source(mut self, s: impl Into<String>) -> Self {
        self.source = Some(s.into());
        self
    }

    /// Whether the text carries a `[VERIFY: ...]` placeholder.
    pub fn needs_verification(&self) -> bool {
        self.message.contains("[VERIFY")
            || self
                .source
                .as_deref()
                .is_some_and(|s| s.contains("[VERIFY"))
    }
}

fn data_severity(s: tm_data::provenance::Severity) -> Severity {
    match s {
        tm_data::provenance::Severity::Info => Severity::Info,
        tm_data::provenance::Severity::Warning => Severity::Warning,
    }
}

/// From the provenance ledger and the population builder.
pub fn from_data(stage: &str, n: &tm_data::Notice) -> RunNotice {
    RunNotice {
        stage: stage.into(),
        topic: n.dataset_id.clone(),
        severity: data_severity(n.severity),
        message: n.message.clone(),
        source: None,
    }
}

/// From the zone and land-use builder.
pub fn from_zone(stage: &str, n: &tm_zones::ZoneNotice) -> RunNotice {
    let mut message = n.message.clone();
    if !n.columns.is_empty() {
        message = format!("{message} (columns: {})", n.columns.join(", "));
    }
    RunNotice {
        stage: stage.into(),
        topic: n.id.clone(),
        severity: data_severity(n.severity),
        message,
        source: (!n.sources.is_empty()).then(|| n.sources.join("; ")),
    }
}

/// From the network builder.
pub fn from_road(stage: &str, n: &tm_roadnet::Notice) -> RunNotice {
    let source = n.source.map(|id| {
        let s = tm_roadnet::sources::source(id);
        format!("{}, {} ({}), {}", s.publisher, s.title, s.year, s.url)
    });
    RunNotice {
        stage: stage.into(),
        topic: n.topic.clone(),
        severity: match n.severity {
            tm_roadnet::Severity::Info => Severity::Info,
            _ => Severity::Warning,
        },
        message: n.message.clone(),
        source,
    }
}

/// From the transit skim builder.
pub fn from_transit(stage: &str, n: &tm_transit::TransitNotice) -> RunNotice {
    RunNotice {
        stage: stage.into(),
        topic: n.topic.clone(),
        severity: match n.severity {
            tm_transit::Severity::Info => Severity::Info,
            _ => Severity::Warning,
        },
        message: n.message.clone(),
        source: n.source.clone(),
    }
}

/// An ordered list of notices with exact duplicates dropped.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notices {
    pub items: Vec<RunNotice>,
}

impl Notices {
    pub fn push(&mut self, n: RunNotice) {
        if !self.items.contains(&n) {
            self.items.push(n);
        }
    }

    pub fn extend(&mut self, ns: impl IntoIterator<Item = RunNotice>) {
        for n in ns {
            self.push(n);
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}
