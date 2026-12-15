//! Road network kernels, ported from AequilibraE 1.7.2 and proven against it
//! on the Sioux Falls example. See `docs/plan.md` for the tolerances and
//! `docs/research-notes.md` for the source facts this port depends on.
//!
//! The public API follows the order a model run uses it:
//!
//! 1. Build a [`Network`] from link records ([`Network::from_columns`]), take
//!    the per-mode copy with [`Network::for_mode`], and prepare a [`Graph`]
//!    for a centroid list with [`Graph::build`].
//! 2. Compute a shortest-path tree with [`Graph::shortest_path_tree`], or
//!    centroid-to-centroid skims with [`Graph::skim`].
//! 3. Run a traffic assignment for one or more [`TrafficClass`]es with
//!    [`assign`], which returns link flows, the convergence report, the
//!    final skims, and select-link results when sets are given.
//! 4. List centroid pairs with no path with [`disconnected_pairs`].
//! 5. Generate route choice sets, path-size logit probabilities, and link
//!    loads with [`route_choice`], with select-link sets through
//!    [`route_choice_select_links`].
//! 6. Build the demand matrix of a sub-area, with its boundary links as
//!    gateways, with [`SubArea`].
//! 7. Build a frequency-based transit graph from a timetable and assign
//!    transit demand by optimal strategies with [`transit`].
//!
//! Everything runs on one thread in a fixed order, so results do not depend
//! on the machine's core count. Powers and square roots go through the
//! software math library in `tm_core::math`; see [`vdf::pow`].

mod heap;

pub mod assignment;
pub mod assignment_paths;
pub mod connectivity;
pub mod distribution;
pub mod geometry;
pub mod graph;
pub mod numsum;
pub mod optimize;
pub mod paths;
pub mod route_choice;
pub mod sub_area;
pub mod transit;
pub mod vdf;

pub use assignment::{
    Algorithm, AssignmentError, AssignmentResults, AssignmentSpec, ClassResults, ClassSelectLinks,
    CoreFlows, FixedCost, LinkResults, MultiCoreClass, Preload, ReportRow, SelectLinkResult,
    SelectLinkSet, TrafficClass, VdfParameter, assign, assign_cores, assign_cores_with_paths,
    assign_with_paths,
};
pub use assignment_paths::{AssignmentPaths, ClassPaths, OriginPathTable, PathEdge, PathIteration};
pub use connectivity::disconnected_pairs;
pub use graph::{
    CompactGraph, Contraction, EdgeTable, Graph, GraphError, GraphOptions, LinkRecord, Network,
};
pub use paths::{PathTree, SinglePath, SkimMatrix};
pub use route_choice::{
    ChoiceSetMethod, OdRoutes, Route, RouteChoiceError, RouteChoiceResults, RouteChoiceSpec,
    RouteLoads, RouteSelectLinkResult, RouteSelectLinkSet, StlShuffle, route_choice,
    route_choice_select_links,
};
pub use sub_area::{
    GatewayEdge, SubArea, SubAreaDemand, SubAreaError, SubAreaFlow, SubAreaRun, polygon_selection,
};
pub use vdf::{LinkVdf, VdfFunction};
