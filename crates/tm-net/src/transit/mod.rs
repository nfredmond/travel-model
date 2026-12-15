//! Frequency-based transit assignment: Spiess and Florian's optimal
//! strategies, ported from AequilibraE 1.7.2 and proven against it on
//! AequilibraE's Coquimbo example and the networks of its own tests.
//!
//! The pieces, in the order a run uses them:
//!
//! 1. [`builder::TransitGraphBuilder`] turns a public transport timetable
//!    (stops, patterns, trips, stop times) and zone polygons into the graph
//!    of stop, boarding, alighting, and zone vertices that upstream's
//!    `transit/transit_graph_builder.py` builds. Line frequencies come from
//!    mean headways over a time window.
//! 2. [`assignment::TransitGraph::prepare`] numbers the graph's vertices the
//!    way upstream's `to_transit_graph` and `prepare_graph` do.
//! 3. [`assignment::optimal_strategies`] loads a zone-to-zone demand matrix
//!    and returns edge volumes and skims (`paths/optimal_strategies.py`).
//! 4. [`hyperpath::HyperpathGenerating`] is the kernel underneath
//!    (`paths/cython/public_transport.pyx`, `paths/cython/hyperpath.pyx`).
//!
//! AequilibraE is distributed under the MIT license with an added clause
//! asking that its documentation be referenced (`LICENSE.TXT` in the
//! AequilibraE repository; see `licenses/` and `THIRD-PARTY-NOTICES.md`).
//! The hyperpath kernel and its 4-ary heap derive from code by François
//! Pacull (Architecture & Performance, MIT, 2022); the notice is in
//! `crate::heap`.
//!
//! Results use the borrowed parameters upstream sets (30 s dwell, 480 s
//! alighting penalty, 1 m/s walking) and are uncalibrated.

pub mod assignment;
pub mod builder;
pub mod geo;
pub mod hyperpath;

use std::fmt;

/// Edge types of the transit graph (`transit_graph_builder.py:1371-1392`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LinkType {
    /// Boarding vertex to alighting vertex of the same line segment.
    OnBoard,
    /// Stop vertex to boarding vertex.
    Boarding,
    /// Alighting vertex to stop vertex.
    Alighting,
    /// Alighting vertex to the next segment's boarding vertex (staying on).
    Dwell,
    /// Zone vertex to stop vertex.
    AccessConnector,
    /// Stop vertex to zone vertex.
    EgressConnector,
    /// Alighting vertex to another line's boarding vertex at the same stop.
    InnerTransfer,
    /// Alighting vertex to another line's boarding vertex at another stop of
    /// the same station.
    OuterTransfer,
    /// Stop vertex to another stop vertex of the same station.
    Walking,
}

impl LinkType {
    /// Upstream's text for the type.
    pub fn as_str(self) -> &'static str {
        match self {
            LinkType::OnBoard => "on-board",
            LinkType::Boarding => "boarding",
            LinkType::Alighting => "alighting",
            LinkType::Dwell => "dwell",
            LinkType::AccessConnector => "access_connector",
            LinkType::EgressConnector => "egress_connector",
            LinkType::InnerTransfer => "inner_transfer",
            LinkType::OuterTransfer => "outer_transfer",
            LinkType::Walking => "walking",
        }
    }

    pub fn parse(text: &str) -> Option<LinkType> {
        Some(match text {
            "on-board" => LinkType::OnBoard,
            "boarding" => LinkType::Boarding,
            "alighting" => LinkType::Alighting,
            "dwell" => LinkType::Dwell,
            "access_connector" => LinkType::AccessConnector,
            "egress_connector" => LinkType::EgressConnector,
            "inner_transfer" => LinkType::InnerTransfer,
            "outer_transfer" => LinkType::OuterTransfer,
            "walking" => LinkType::Walking,
            _ => return None,
        })
    }
}

impl fmt::Display for LinkType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
