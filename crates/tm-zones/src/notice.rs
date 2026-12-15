//! Notices: every default, estimate, assumption, and data gap the zone
//! system and land-use table introduce, in a form the app can show beside
//! the results and write into exports.

use serde::{Deserialize, Serialize};
use tm_data::provenance::{Notice, Severity};

/// What kind of statement a notice makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    /// A value set to a fixed default because no public source exists.
    Default,
    /// A value estimated by a stated method from public data.
    Estimate,
    /// A choice about how to build the zones or the table.
    Decision,
    /// Something the source data leave out or get wrong.
    DataGap,
    /// A count or summary the planner should know about.
    Info,
}

/// One notice.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ZoneNotice {
    /// Stable identifier, for example `landuse-parking-cost`.
    pub id: String,
    pub kind: NoticeKind,
    pub severity: Severity,
    /// Land-use columns the notice affects (empty for zone-system notices).
    pub columns: Vec<String>,
    /// Plain-language statement with the numbers.
    pub message: String,
    /// Published sources with their year, or the data used.
    pub sources: Vec<String>,
}

impl ZoneNotice {
    pub fn new(id: &str, kind: NoticeKind, severity: Severity, message: impl Into<String>) -> Self {
        Self {
            id: id.to_string(),
            kind,
            severity,
            columns: Vec::new(),
            message: message.into(),
            sources: Vec::new(),
        }
    }

    pub fn columns(mut self, cols: &[&str]) -> Self {
        self.columns = cols.iter().map(|c| c.to_string()).collect();
        self
    }

    pub fn source(mut self, s: impl Into<String>) -> Self {
        self.sources.push(s.into());
        self
    }

    /// The notice in the data layer's ledger form.
    pub fn to_ledger_notice(&self) -> Notice {
        let mut message = self.message.clone();
        if !self.columns.is_empty() {
            message.push_str(&format!(" Columns: {}.", self.columns.join(", ")));
        }
        if !self.sources.is_empty() {
            message.push_str(&format!(" Sources: {}.", self.sources.join("; ")));
        }
        Notice {
            dataset_id: self.id.clone(),
            severity: self.severity,
            message,
        }
    }
}

/// Adds a notice once, keeping the list sorted so output is repeatable.
pub(crate) fn push_notice(list: &mut Vec<ZoneNotice>, n: ZoneNotice) {
    if let Err(i) = list.binary_search(&n) {
        list.insert(i, n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_form_carries_columns_and_sources() {
        let n = ZoneNotice::new(
            "landuse-test",
            NoticeKind::Default,
            Severity::Warning,
            "Set to zero.",
        )
        .columns(&["PRKCST", "OPRKCST"])
        .source("None found");
        let l = n.to_ledger_notice();
        assert_eq!(l.dataset_id, "landuse-test");
        assert_eq!(
            l.message,
            "Set to zero. Columns: PRKCST, OPRKCST. Sources: None found."
        );
        let mut list = Vec::new();
        push_notice(&mut list, n.clone());
        push_notice(&mut list, n);
        assert_eq!(list.len(), 1);
    }
}
