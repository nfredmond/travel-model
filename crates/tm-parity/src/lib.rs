//! Helpers for parity tests.
//!
//! A parity test loads a reference fixture produced by a source tool
//! (ActivitySim or AequilibraE) at a pinned version, runs the Rust engine on
//! the same inputs, compares the two under a tolerance that was stated before
//! the port was written, and records the outcome in the parity ledger.
//!
//! Fixtures are never committed. Build them with the scripts in `reference/`.

pub mod compare;
pub mod fixtures;
pub mod ledger;
pub mod parquet;

pub use compare::{
    Comparison, Tolerance, compare_exact, compare_f64, compare_f64_bitwise, compare_f64_scaled,
};

/// Tolerances from `docs/plan.md`, "Tolerances, stated before any port".
/// Change one only with a dated entry in `docs/decisions.md`.
pub mod tolerances {
    use crate::Tolerance;

    /// Skims: within 1e-12 relative.
    pub const SKIMS: Tolerance = Tolerance::rel(1e-12);
    /// Gravity distribution and calibration. IPF alone uses bitwise comparisons.
    pub const GRAVITY: Tolerance = Tolerance::new(1e-12, 1e-9);
    /// BPR values and derivatives: within 1e-12 relative.
    pub const VDF: Tolerance = Tolerance::rel(1e-12);
    /// All-or-nothing link loads: within 1e-9 relative.
    pub const AON: Tolerance = Tolerance::rel(1e-9);
    /// MSA flows and gap, each iteration: within 1e-9 relative.
    pub const MSA: Tolerance = Tolerance::rel(1e-9);
    /// Frank-Wolfe family, Level A: step size, gap, and flows each iteration within 1e-6 relative.
    pub const LINE_SEARCH_LEVEL_A: Tolerance = Tolerance::rel(1e-6);
    /// Normal and lognormal draws. Uniform and integer draws are bit-exact (use
    /// `Tolerance::EXACT`); normal draws pass through `ln` and `sqrt`, where math
    /// libraries differ in the last bit.
    pub const NORMAL_DRAWS: Tolerance = Tolerance::rel(NORMAL_DRAWS_REL);
    /// The same 1e-14, for use with `compare_f64_scaled` on `loc + scale * z`,
    /// measured against the size of the terms, `|loc| + |scale * z|`. With
    /// `loc == 0`, which is the only form ActivitySim itself calls, this is
    /// exactly `NORMAL_DRAWS`.
    pub const NORMAL_DRAWS_REL: f64 = 1e-14;
    /// ActivitySim floats (expression values, utilities, probabilities, logsums).
    pub const ACTIVITYSIM_FLOAT: Tolerance = Tolerance::new(1e-8, 1e-6);
    /// BPR2, conical, INRETS, and Akcelik values and derivatives: within 1e-12
    /// relative, the BPR criterion. Equilibrium runs with these functions use
    /// `MSA` and `LINE_SEARCH_LEVEL_A` as BPR runs do.
    pub const VDF_OTHER: Tolerance = Tolerance::rel(1e-12);
    /// Select-link OD matrices and link loads from an all-or-nothing run:
    /// within 1e-9 relative, the all-or-nothing criterion.
    pub const SELECT_LINK_AON: Tolerance = Tolerance::rel(1e-9);
    /// Select-link OD matrices and link loads after MSA iterations: within
    /// 1e-9 relative, the MSA criterion.
    pub const SELECT_LINK_MSA: Tolerance = Tolerance::rel(1e-9);
    /// Select-link OD matrices and link loads after Frank-Wolfe family
    /// iterations: Level A, within 1e-6 relative, the line-search criterion.
    pub const SELECT_LINK_LEVEL_A: Tolerance = Tolerance::rel(1e-6);
    /// A per-link choice of volume-delay function with every link on one
    /// function: flows, times, report, and skims equal the single-function
    /// path bit for bit (the kernels share no term between links).
    pub const VDF_PER_LINK_UNIFORM: Tolerance = Tolerance::EXACT;
    /// A network mixing functions, which has no AequilibraE reference: each
    /// link's time and derivative equal its own function's kernel on that
    /// link alone, bit for bit.
    pub const VDF_PER_LINK_KERNEL: Tolerance = Tolerance::EXACT;
    /// A network mixing functions: relative gap target the biconjugate
    /// Frank-Wolfe run must reach on Sioux Falls (the fixture builder's
    /// `CONVERGED_RGAP`), within `VDF_PER_LINK_MAX_ITER` iterations.
    /// Frank-Wolfe and CFW are not held to it: AequilibraE's own
    /// single-function runs miss it at that cap.
    pub const VDF_PER_LINK_RGAP: f64 = 1e-5;
    /// Iteration cap for those runs (the fixture builder's `CONVERGED_MAX_ITER`).
    pub const VDF_PER_LINK_MAX_ITER: usize = 2000;
    /// A network mixing functions: the relative gap recomputed independently
    /// at the final flows and their own times (shortest paths from a fresh
    /// skim) must be at most this, ten times the target.
    pub const VDF_PER_LINK_INDEPENDENT_GAP: Tolerance = Tolerance::new(1e-4, 0.0);
    /// Route choice sets: each OD pair's routes, each an ordered list of
    /// signed link IDs, equal as a set (upstream lists them in hash-table
    /// order, so their order within a set is not compared). Exact.
    pub const ROUTE_CHOICE_SETS: Tolerance = Tolerance::EXACT;
    /// Route cost, path overlap, and the logit mask: the same operations in
    /// the same order as upstream, so exact.
    pub const ROUTE_CHOICE_COST: Tolerance = Tolerance::EXACT;
    /// Path-size logit probabilities: within 1e-12 relative. The sum over a
    /// set's routes follows upstream's hash-table order there and the order
    /// found here, and `exp` and `pow` differ in the last bit.
    pub const ROUTE_CHOICE_PROBABILITY: Tolerance = Tolerance::rel(1e-12);
    /// Route choice link loads: within 1e-9 relative, the all-or-nothing criterion.
    pub const ROUTE_CHOICE_LOADS: Tolerance = Tolerance::rel(1e-9);

    // Round 7, stated before the ports they govern (2026-11-17).

    /// Select-link sets inside route choice: which (set, origin, destination)
    /// entries of each select-link OD matrix are non-zero. Exact.
    pub const ROUTE_CHOICE_SL_ENTRIES: Tolerance = Tolerance::EXACT;
    /// Select-link sets inside route choice: OD matrix values and link loads
    /// within 1e-9 relative, the route choice load criterion. A set's routes
    /// are summed in upstream's hash-table order there and in the order found
    /// here.
    pub const ROUTE_CHOICE_SL: Tolerance = Tolerance::rel(1e-9);
    /// Sub-area geometry: the links that cross the polygon's boundary and the
    /// nodes that intersect the polygon, as Shapely finds them. Identical ID
    /// lists, exact.
    pub const SUB_AREA_GEOMETRY: Tolerance = Tolerance::EXACT;
    /// Sub-area demand matrix: the row keys (origin, destination, and the
    /// original pair when kept), in upstream's sorted order. Exact.
    pub const SUB_AREA_KEYS: Tolerance = Tolerance::EXACT;
    /// Sub-area demand matrix values: within 1e-9 relative, the route choice
    /// load criterion they are summed from.
    pub const SUB_AREA_DEMAND: Tolerance = Tolerance::rel(1e-9);
    /// Preload: the preload columns of the results, exact. Flows, gap, and
    /// step sizes of a preloaded run use the criterion of the same run
    /// without preload (`AON`, `MSA`, `LINE_SEARCH_LEVEL_A`).
    pub const PRELOAD_COLUMNS: Tolerance = Tolerance::EXACT;
    /// `Graph.exclude_links`: graph build after exclusion, identical node and
    /// edge order (exact); its skims use `SKIMS` and its loads `AON`.
    pub const EXCLUDE_LINKS_GRAPH: Tolerance = Tolerance::EXACT;
    /// `skim_congested` after an MSA run: each skim within 1e-9 relative, the
    /// MSA criterion of the costs it is built on.
    pub const SKIM_CONGESTED_MSA: Tolerance = Tolerance::rel(1e-9);
    /// `skim_congested` after a biconjugate Frank-Wolfe run: Level A, 1e-6 relative.
    pub const SKIM_CONGESTED_LEVEL_A: Tolerance = Tolerance::rel(1e-6);
    /// Several demand cores in one class: each core's flows, the gap, and the
    /// step sizes under the criterion of the algorithm run (`AON`, `MSA`,
    /// `LINE_SEARCH_LEVEL_A`); this constant names the all-or-nothing case.
    pub const MULTI_CORE_AON: Tolerance = Tolerance::rel(1e-9);
    /// Early-exit single paths (Dijkstra): predecessors, connectors, and
    /// reached-first order identical, exact; skims within `SKIMS`.
    pub const EARLY_EXIT_TREE: Tolerance = Tolerance::EXACT;

    // Frequency-based transit assignment (optimal strategies), AequilibraE
    // 1.7.2. Stated 2026-11-17 before any of the port was written or any
    // number compared.

    /// Transit graph builder, structure: line segments (pattern, sequence,
    /// stops, line ID, mean travel time, headway, frequency), vertices
    /// (order, node ID, type, stop, line, segment index, zone), edges (order,
    /// link ID, type, line, stop, segment index, tail, head, frequency,
    /// transfer lines, direction), the zone-to-node table, and the travel
    /// time of every edge not measured from coordinates. Exact.
    pub const TRANSIT_GRAPH_STRUCTURE: Tolerance = Tolerance::EXACT;
    /// Zone centroid coordinates (longitude, latitude), which upstream takes
    /// in EPSG:3857 and returns to EPSG:4326 through PROJ and the platform's
    /// `tan`, `asinh`, `atan`, and `sinh`: within 1e-12 relative.
    pub const TRANSIT_GRAPH_COORDINATES: Tolerance = Tolerance::rel(1e-12);
    /// Times measured from coordinates (access and egress connectors,
    /// walking edges, transfers between stops of a station), in seconds at
    /// 1 m/s: within 1e-6 + 1e-9 x reference. Projected coordinates near
    /// 7.9e6 m carry last-bit differences from the platform's math library
    /// (one unit in the last place there is 9.3e-10 m), and are differenced
    /// into distances as short as a few meters.
    pub const TRANSIT_GRAPH_WALK_TIMES: Tolerance = Tolerance::new(1e-6, 1e-9);
    /// `to_transit_graph`: the prepared graph (`graph.graph` rows, node
    /// indices, centroids). Identical node and edge order, exact, as the road
    /// graph build criterion.
    pub const TRANSIT_GRAPH_PREPARED: Tolerance = Tolerance::EXACT;
    /// Hyperpath first pass on the same edges: expected travel time to the
    /// destination from every vertex, and every skim core, within 1e-12
    /// relative, as the road skim criterion.
    pub const HYPERPATH_LABELS: Tolerance = Tolerance::rel(1e-12);
    /// Hyperpath strategy: for each destination, the set of edges that carry
    /// flow when every origin sends one trip to it. Exact.
    pub const HYPERPATH_STRATEGY: Tolerance = Tolerance::EXACT;
    /// Optimal-strategies edge volumes on the same edges and demand: within
    /// 1e-9 relative, the all-or-nothing load criterion. Upstream orders the
    /// strategy's edges with the C library's `qsort`, which leaves equal
    /// keys in an unspecified order; this allows the rounding of sums taken
    /// in another order among equal keys and nothing more.
    pub const HYPERPATH_VOLUMES: Tolerance = Tolerance::rel(1e-9);
    /// End to end (graph built here from the same tables, then assigned
    /// here): edge volumes within 1e-9 relative, as `HYPERPATH_VOLUMES`.
    pub const TRANSIT_END_TO_END_VOLUMES: Tolerance = Tolerance::rel(1e-9);
    /// End to end: skims within 1e-6 + 1e-9 x reference, the walk time
    /// criterion they inherit from the connectors.
    pub const TRANSIT_END_TO_END_SKIMS: Tolerance = Tolerance::new(1e-6, 1e-9);
    /// School escorting's own tables (`escort_bundles`, `school_escort_tours`,
    /// `school_escort_trips`), stated before the port: index, column names
    /// and order, and every value exact, floats within `ACTIVITYSIM_FLOAT`.
    /// Dtypes are not compared, because upstream holds lists and mixed
    /// Python types in object columns there that have no fixed dtype (the
    /// builder's `normalize_side_tables` writes them as text and numbers).
    /// Every pipeline table the step also writes (households, tours, person
    /// windows, and the trips of later steps) is compared in full, dtypes
    /// included.
    pub const SCHOOL_ESCORT_SIDE_TABLES: Tolerance = ACTIVITYSIM_FLOAT;
}
