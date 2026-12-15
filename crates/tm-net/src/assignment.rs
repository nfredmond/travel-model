//! Static traffic assignment, ported from AequilibraE 1.7.2
//! `paths/linear_approximation.py`, `paths/traffic_assignment.py`,
//! `paths/traffic_class.py`, `paths/all_or_nothing.py`,
//! `paths/results/assignment_results.py`, and `paths/cython/parallel_numpy.pyx`.
//!
//! Algorithms: all-or-nothing, MSA, Frank-Wolfe, conjugate Frank-Wolfe, and
//! biconjugate Frank-Wolfe, for one or more traffic classes with passenger
//! car equivalents, with any of upstream's five volume-delay functions
//! ([`VdfFunction`]) and optional select-link analysis per class
//! ([`ClassSelectLinks`]). Every array indexed by link here is in
//! `__supernet_id__` order, as upstream's are, except select-link loads,
//! which are by compact link as upstream keeps them.
//!
//! The run is single-threaded and mirrors upstream's one-core order of
//! operations, which is what the reference fixtures use.

use std::collections::HashMap;
use std::fmt;

use crate::assignment_paths::{AssignmentPaths, ClassPaths, OriginPathTable, PathIteration};
use crate::graph::{Graph, GraphError};
use crate::numsum::np_sum_product;
use crate::optimize::{minimize_scalar_bounded, root_scalar_brentq};
use crate::paths::{
    SkimMatrix, blocking_centroid_flows, network_loading, path_finding, skim_single_path,
    sl_network_loading,
};
use crate::vdf::{LINK_VDF_PARAMETERS, LinkVdf, VdfFunction, pow};

mod shared_trees;
#[cfg(test)]
mod shared_trees_tests;

/// Assignment algorithm (`TrafficAssignment.all_algorithms`, `traffic_assignment.py:247`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    AllOrNothing,
    Msa,
    FrankWolfe,
    /// Conjugate Frank-Wolfe ("cfw").
    ConjugateFrankWolfe,
    /// Biconjugate Frank-Wolfe ("bfw").
    BiconjugateFrankWolfe,
}

impl Algorithm {
    /// Parse an upstream algorithm name; "fw" is accepted for Frank-Wolfe.
    pub fn from_name(name: &str) -> Option<Algorithm> {
        match name.to_lowercase().as_str() {
            "all-or-nothing" => Some(Algorithm::AllOrNothing),
            "msa" => Some(Algorithm::Msa),
            "frank-wolfe" | "fw" => Some(Algorithm::FrankWolfe),
            "cfw" => Some(Algorithm::ConjugateFrankWolfe),
            "bfw" => Some(Algorithm::BiconjugateFrankWolfe),
            _ => None,
        }
    }

    fn is_conjugate(self) -> bool {
        matches!(
            self,
            Algorithm::ConjugateFrankWolfe | Algorithm::BiconjugateFrankWolfe
        )
    }
}

/// A volume-delay function parameter: a graph field or one value for every link.
#[derive(Clone, Debug, PartialEq)]
pub enum VdfParameter {
    Field(String),
    Value(f64),
}

/// A named set of links for select-link analysis. A path is selected when it
/// uses any link in the set (`basic_path_finding.pyx:117-133`).
#[derive(Clone, Debug, PartialEq)]
pub struct SelectLinkSet {
    /// Set name. Spaces become underscores, as upstream does (`traffic_class.py:164-166`).
    pub name: String,
    /// `(link_id, direction)` pairs. Direction 1 is AB, -1 is BA, and 0 is
    /// both (`traffic_class.py:169-175`).
    pub links: Vec<(i64, i8)>,
}

/// The select-link sets of one traffic class (`TrafficClass.set_select_links`).
#[derive(Clone, Debug, PartialEq)]
pub struct ClassSelectLinks {
    /// Name of the traffic class the sets belong to.
    pub class: String,
    pub sets: Vec<SelectLinkSet>,
}

/// Select-link results of one set for one class (`AssignmentResults.select_link_od`,
/// `select_link_loading`, and `get_sl_results`). Values are in vehicles of the
/// class, never multiplied by its PCE, as upstream leaves them.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectLinkResult {
    pub name: String,
    /// Demand whose path uses the set, `zones x zones` row-major by origin.
    pub od: Vec<f64>,
    /// Flow of that demand on every compact link (`compact.num_links` entries).
    pub compact_loading: Vec<f64>,
    /// The same flow by link ID in ascending order (`get_sl_results`). AB and
    /// BA are NaN where the link has no edge in that direction, and total is
    /// their sum with NaN taken as zero.
    pub flow_ab: Vec<f64>,
    pub flow_ba: Vec<f64>,
    pub flow_tot: Vec<f64>,
}

/// A fixed cost added to congested time for one class (`TrafficClass.set_fixed_cost`, `set_vot`).
#[derive(Clone, Debug, PartialEq)]
pub struct FixedCost {
    pub field: String,
    pub multiplier: f64,
    pub value_of_time: f64,
}

/// One traffic class: a graph for its mode, its demand, and its PCE.
#[derive(Clone, Debug)]
pub struct TrafficClass<'g> {
    /// Unique class name.
    pub name: String,
    pub graph: &'g Graph,
    /// Demand, `zones x zones` row-major by origin, in `graph.centroids` order.
    pub demand: Vec<f64>,
    /// Label of the demand core; upstream names flow columns after it
    /// (`assignment_results.py:253-262`).
    pub demand_name: String,
    /// Passenger car equivalent.
    pub pce: f64,
    /// Fields skimmed along each all-or-nothing tree (`graph.set_skimming`).
    /// When the time field is among them, its skim is the congested time.
    pub skim_fields: Vec<String>,
    pub fixed_cost: Option<FixedCost>,
}

/// One traffic class with several demand cores: upstream's `TrafficClass`
/// given a matrix whose computational view has more than one core
/// (`traffic_class.py:48`, "Supports multiple user classes"). The cores share
/// the class's graph, PCE, and paths, and each is loaded separately.
/// [`TrafficClass`] is the one-core case.
#[derive(Clone, Debug)]
pub struct MultiCoreClass<'g> {
    /// Unique class name.
    pub name: String,
    pub graph: &'g Graph,
    /// Core names and demand, each `zones x zones` row-major by origin, in
    /// `graph.centroids` order. Flow columns are named after the cores.
    pub cores: Vec<(String, Vec<f64>)>,
    pub pce: f64,
    pub skim_fields: Vec<String>,
    pub fixed_cost: Option<FixedCost>,
}

impl<'g> From<&TrafficClass<'g>> for MultiCoreClass<'g> {
    fn from(c: &TrafficClass<'g>) -> Self {
        MultiCoreClass {
            name: c.name.clone(),
            graph: c.graph,
            cores: vec![(c.demand_name.clone(), c.demand.clone())],
            pce: c.pce,
            skim_fields: c.skim_fields.clone(),
            fixed_cost: c.fixed_cost.clone(),
        }
    }
}

/// Flows of one demand core of a class (`get_load_results` columns
/// `{core}_ab`, `{core}_ba`, `{core}_tot`).
#[derive(Clone, Debug, PartialEq)]
pub struct CoreFlows {
    pub name: String,
    pub flow_ab: Vec<f64>,
    pub flow_ba: Vec<f64>,
    pub flow_tot: Vec<f64>,
}

/// A fixed load on links before assignment (`TrafficAssignment.add_preload`,
/// `traffic_assignment.py:527-572`), in PCE: transit vehicles, or traffic not
/// in the demand.
#[derive(Clone, Debug, PartialEq)]
pub struct Preload {
    /// Upstream's column name; preloads are summed in name order.
    pub name: String,
    /// `(link_id, direction, preload)`. Graph edges not listed get 0;
    /// rows that match no graph edge are ignored, as upstream's left merge
    /// ignores them.
    pub loads: Vec<(i64, i8, f64)>,
}

/// Settings for one assignment run.
#[derive(Clone, Debug, PartialEq)]
pub struct AssignmentSpec {
    pub algorithm: Algorithm,
    pub max_iter: usize,
    pub rgap_target: f64,
    /// Free-flow time field.
    pub time_field: String,
    pub capacity_field: String,
    /// Volume-delay function (upstream default BPR).
    pub vdf: VdfFunction,
    /// Alpha: used by every function.
    pub alpha: VdfParameter,
    /// Beta (BPR power): used by BPR, BPR2, and conical.
    pub beta: VdfParameter,
    /// Akcelik's tau, with the usual factor of 8 absorbed (`traffic_assignment.py:398-400`).
    pub tau: Option<VdfParameter>,
    /// Akcelik's length.
    pub length: Option<VdfParameter>,
    /// Consecutive iterations below the gap target needed to stop (upstream default 1).
    pub steps_below_needed_to_terminate: usize,
    /// Select-link sets by class; empty for none.
    pub select_links: Vec<ClassSelectLinks>,
    /// A graph field naming each link's volume-delay function by
    /// [`VdfFunction::code`]; `None` (the default) applies [`Self::vdf`] to
    /// every link, as AequilibraE does. When set, `vdf` is not used, and
    /// alpha, beta, tau, and length are read per link, each only on links
    /// whose function takes it (see [`LinkVdf`]). A per-link choice is not
    /// an AequilibraE feature: a network mixing functions has no upstream
    /// reference.
    pub vdf_field: Option<String>,
    /// Fixed loads added to the assigned flows before every volume-delay
    /// evaluation; empty for none.
    pub preloads: Vec<Preload>,
}

impl AssignmentSpec {
    /// A spec with upstream's defaults for the stopping rule.
    pub fn new(algorithm: Algorithm, max_iter: usize, rgap_target: f64) -> Self {
        AssignmentSpec {
            algorithm,
            max_iter,
            rgap_target,
            time_field: "free_flow_time".into(),
            capacity_field: "capacity".into(),
            vdf: VdfFunction::Bpr,
            alpha: VdfParameter::Value(0.15),
            beta: VdfParameter::Value(4.0),
            tau: None,
            length: None,
            steps_below_needed_to_terminate: 1,
            select_links: Vec::new(),
            vdf_field: None,
            preloads: Vec::new(),
        }
    }

    /// Choose the volume-delay function. For Akcelik, alpha is reset to
    /// upstream's default of 0.25, which applies when no alpha is given
    /// (`traffic_assignment.py:409-412`); set `alpha` after this call to change it.
    pub fn with_vdf(mut self, vdf: VdfFunction) -> Self {
        self.vdf = vdf;
        if vdf == VdfFunction::Akcelik {
            self.alpha = VdfParameter::Value(0.25);
        }
        self
    }
}

/// Errors from setting up an assignment.
#[derive(Clone, Debug, PartialEq)]
pub enum AssignmentError {
    Graph(GraphError),
    NoClasses,
    DuplicateClass(String),
    /// Class graphs must share links and centroids.
    IncompatibleGraphs(String),
    /// Demand has the wrong size for the class graph.
    DemandSize {
        class: String,
        expected: usize,
        found: usize,
    },
    /// A field or parameter failed upstream's checks (NaN, out of bounds).
    InvalidValues(String),
}

impl fmt::Display for AssignmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AssignmentError::Graph(e) => write!(f, "{e}"),
            AssignmentError::NoClasses => write!(f, "no traffic classes"),
            AssignmentError::DuplicateClass(n) => write!(f, "class {n} appears twice"),
            AssignmentError::IncompatibleGraphs(m) => write!(f, "incompatible class graphs: {m}"),
            AssignmentError::DemandSize {
                class,
                expected,
                found,
            } => {
                write!(
                    f,
                    "class {class} demand has {found} values; expected {expected}"
                )
            }
            AssignmentError::InvalidValues(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for AssignmentError {}

impl From<GraphError> for AssignmentError {
    fn from(e: GraphError) -> Self {
        AssignmentError::Graph(e)
    }
}

/// One row of the convergence report (`LinearApproximation.convergence_report`).
#[derive(Clone, Debug, PartialEq)]
pub struct ReportRow {
    pub iteration: usize,
    pub rgap: f64,
    /// Step size.
    pub alpha: f64,
    pub warnings: String,
    /// `beta0`, `beta1`, `beta2`, reported for conjugate and biconjugate runs only.
    pub betas: Option<[f64; 3]>,
}

/// Link results in network form, one entry per link ID in ascending order
/// (`TrafficAssignment.results`, `traffic_assignment.py:653-755`).
#[derive(Clone, Debug, PartialEq)]
pub struct LinkResults {
    pub link_id: Vec<i64>,
    pub congested_time_ab: Vec<f64>,
    pub congested_time_ba: Vec<f64>,
    pub congested_time_max: Vec<f64>,
    pub delay_factor_ab: Vec<f64>,
    pub delay_factor_ba: Vec<f64>,
    pub delay_factor_max: Vec<f64>,
    pub voc_ab: Vec<f64>,
    pub voc_ba: Vec<f64>,
    pub voc_max: Vec<f64>,
    /// PCE-weighted total flow.
    pub pce_ab: Vec<f64>,
    pub pce_ba: Vec<f64>,
    pub pce_tot: Vec<f64>,
    /// `Preload_AB`, `Preload_BA`, `Preload_tot`; 0 without preload.
    pub preload_ab: Vec<f64>,
    pub preload_ba: Vec<f64>,
    pub preload_tot: Vec<f64>,
}

/// Results for one class.
#[derive(Clone, Debug, PartialEq)]
pub struct ClassResults {
    pub name: String,
    pub demand_name: String,
    /// Class flows in vehicles (not PCE), by link ID in ascending order.
    pub flow_ab: Vec<f64>,
    pub flow_ba: Vec<f64>,
    pub flow_tot: Vec<f64>,
    /// Class flows by `__supernet_id__`, `links x cores` row-major (one
    /// value per link for a one-core class).
    pub link_loads: Vec<f64>,
    /// Skims of the last all-or-nothing iteration (`cls._aon_results.skims`).
    pub final_skims: Option<SkimMatrix>,
    /// Skims blended with the step sizes (`cls.results.skims`).
    pub blended_skims: Option<SkimMatrix>,
    /// Select-link results, one per set in the order given; empty for none.
    pub select_links: Vec<SelectLinkResult>,
    /// Flows of every demand core, in the order given; the first equals
    /// `flow_ab`, `flow_ba`, and `flow_tot`.
    pub cores: Vec<CoreFlows>,
    /// The compact link costs of the last all-or-nothing (`graph.compact_cost`
    /// as the assignment leaves it), on which [`AssignmentResults::skim_congested`]
    /// routes.
    pub last_compact_cost: Vec<f64>,
}

/// Everything an assignment run returns.
#[derive(Clone, Debug, PartialEq)]
pub struct AssignmentResults {
    pub algorithm: Algorithm,
    /// Last iteration run.
    pub iterations: usize,
    /// Last relative gap computed (infinity if none was).
    pub rgap: f64,
    pub report: Vec<ReportRow>,
    pub links: LinkResults,
    pub classes: Vec<ClassResults>,
    /// PCE-weighted total flow by `__supernet_id__`.
    pub total_flow: Vec<f64>,
    /// Congested time by `__supernet_id__`.
    pub congested_time: Vec<f64>,
}

/// Link loads, totals, and skims of one class (`AssignmentResults`).
#[derive(Clone, Debug)]
struct Loads {
    /// `links x cores`, row-major (upstream's `link_loads[:, :]`).
    link_loads: Vec<f64>,
    cores: usize,
    total_link_loads: Vec<f64>,
    /// `zones x zones x nskims`.
    skims: Vec<f64>,
}

impl Loads {
    fn new(links: usize, cores: usize, skim_len: usize) -> Self {
        Loads {
            link_loads: vec![0.0; links * cores],
            cores,
            total_link_loads: vec![0.0; links],
            skims: vec![0.0; skim_len],
        }
    }

    /// `total_flows` -> `sum_axis1_cython` (`parallel_numpy.pyx:16-27`).
    fn total_flows(&mut self) {
        let k = self.cores;
        for (i, t) in self.total_link_loads.iter_mut().enumerate() {
            *t = 0.0;
            for j in 0..k {
                *t += self.link_loads[i * k + j];
            }
        }
    }

    /// `copy_two_dimensions` of loads plus `copy_three_dimensions` of skims.
    fn copy_from(&mut self, other: &Loads, skims: bool) {
        self.link_loads.copy_from_slice(&other.link_loads);
        if skims {
            self.skims.copy_from_slice(&other.skims);
        }
    }
}

/// `np.sum(f(link, core), axis=1)` for one link: the cores in order from 0.0.
fn sum_cores(i: usize, k: usize, f: impl Fn(usize) -> f64) -> f64 {
    let mut t = 0.0;
    for j in 0..k {
        t += f(i * k + j);
    }
    t
}

/// Select-link OD matrices and compact link loads, one of each per set
/// (`temp_sl_od_matrix`, `temp_sl_link_loading`, the step-direction
/// dictionaries `sl_step_dir_od` and `sl_step_dir_ll`, and the class results'
/// `select_link_od` and `select_link_loading`).
#[derive(Clone, Debug)]
struct SlArrays {
    /// `zones x zones` per set.
    od: Vec<Vec<f64>>,
    /// `compact.num_links` per set.
    ll: Vec<Vec<f64>>,
}

impl SlArrays {
    fn new(sets: usize, zones: usize, compact_links: usize) -> Self {
        SlArrays {
            od: vec![vec![0.0; zones * zones]; sets],
            ll: vec![vec![0.0; compact_links]; sets],
        }
    }

    /// `copy_two_dimensions` and `copy_three_dimensions` of every set.
    fn copy_from(&mut self, other: &SlArrays) {
        for (a, b) in self.od.iter_mut().zip(&other.od) {
            a.copy_from_slice(b);
        }
        for (a, b) in self.ll.iter_mut().zip(&other.ll) {
            a.copy_from_slice(b);
        }
    }

    fn arrays_mut(&mut self) -> impl Iterator<Item = &mut Vec<f64>> {
        self.od.iter_mut().chain(self.ll.iter_mut())
    }

    fn arrays(&self) -> impl Iterator<Item = &Vec<f64>> {
        self.od.iter().chain(self.ll.iter())
    }
}

/// Select-link state of one class.
#[derive(Clone, Debug)]
struct SlState {
    names: Vec<String>,
    /// Compact link IDs of each set (`TrafficClass._selected_links`).
    links: Vec<Vec<i64>>,
    /// This iteration's all-or-nothing (`aux_res.temp_sl_*`, summed over one thread).
    aon: SlArrays,
    /// Step direction (`"sdr"`), previous step direction (`"prev_sdr"`), and the copy (`"temp_prev_sdr"`).
    sdr: SlArrays,
    prev: SlArrays,
    temp: SlArrays,
    /// Blended results (`select_link_od`, `select_link_loading`).
    results: SlArrays,
}

/// `linear_combination_cython` (`parallel_numpy.pyx:111-125`): `a1 * s + a2 * (1 - s)`.
fn linear_combination(results: &mut [f64], array1: &[f64], array2: &[f64], stepsize: f64) {
    for i in 0..results.len() {
        results[i] = array1[i] * stepsize + array2[i] * (1.0 - stepsize);
    }
}

/// `linear_combination` where the output is also the first input.
fn linear_combination_into_first(results: &mut [f64], array2: &[f64], stepsize: f64) {
    for i in 0..results.len() {
        results[i] = results[i] * stepsize + array2[i] * (1.0 - stepsize);
    }
}

/// `linear_combination` where the output is also the second input.
fn linear_combination_into_second(results: &mut [f64], array1: &[f64], stepsize: f64) {
    for i in 0..results.len() {
        results[i] = array1[i] * stepsize + results[i] * (1.0 - stepsize);
    }
}

/// `triple_linear_combination_cython` with the output also the second input
/// (`parallel_numpy.pyx:176-190`): `a1 * b0 + a2 * b1 + a3 * b2`.
fn triple_linear_combination_into_second(
    results: &mut [f64],
    array1: &[f64],
    array3: &[f64],
    betas: &[f64; 3],
) {
    for i in 0..results.len() {
        results[i] = array1[i] * betas[0] + results[i] * betas[1] + array3[i] * betas[2];
    }
}

/// `sum_a_times_b_minus_c_cython` (`parallel_numpy.pyx:45-61`), summed in order.
fn sum_a_times_b_minus_c(a: &[f64], b: &[f64], c: &[f64]) -> f64 {
    let mut result = 0.0;
    for i in 0..a.len() {
        let row = a[i] * (b[i] - c[i]);
        result += row;
    }
    result
}

/// `aggregate_link_costs_cython` (`parallel_numpy.pyx:334-345`) into column
/// `col` of a `rows x stride` matrix.
fn aggregate_link_costs(
    actual: &[f64],
    compressed: &mut [f64],
    rows: usize,
    stride: usize,
    col: usize,
    crosswalk: &[i64],
) {
    for i in 0..rows {
        compressed[i * stride + col] = 0.0;
    }
    for (i, &k) in crosswalk.iter().enumerate() {
        if (k as usize) < rows {
            compressed[k as usize * stride + col] += actual[i];
        }
    }
}

/// `np.sum(list_of_arrays, axis=0)`: element by element, in list order.
fn sum_axis0(arrays: &[Vec<f64>], n: usize) -> Vec<f64> {
    let mut out = vec![0.0; n];
    for a in arrays {
        for (o, &v) in out.iter_mut().zip(a) {
            *o += v;
        }
    }
    out
}

/// `np.nan_to_num`.
pub(crate) fn nan_to_num(x: f64) -> f64 {
    if x.is_nan() {
        0.0
    } else if x == f64::INFINITY {
        f64::MAX
    } else if x == f64::NEG_INFINITY {
        f64::MIN
    } else {
        x
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Fw,
    Cfw,
    Bfw,
}

/// Per-class working state.
struct ClassState<'g> {
    name: String,
    /// Core names; upstream's `classes["names"]`.
    demand_names: Vec<String>,
    graph: &'g Graph,
    /// `zones x zones x cores`, row-major (upstream's `matrix_view`).
    demand: Vec<f64>,
    ncores: usize,
    pce: f64,
    skim_fields: Vec<String>,
    nskims: usize,
    time_skim_idx: Option<usize>,
    fixed_cost: Vec<f64>,
    crosswalk: Vec<i64>,
    /// `graph.compact_cost` (`compact.num_links + 1` entries).
    compact_cost: Vec<f64>,
    /// `graph.compact_skims`: `(compact.num_links + 1) x (nskims + 1)`.
    compact_skims: Vec<f64>,
    results: Loads,
    aon: Loads,
    step: Loads,
    previous: Loads,
    temp_copy: Loads,
    sl: Option<SlState>,
    paths: Option<ClassPaths>,
}

impl ClassState<'_> {
    /// `allOrNothing.execute` (`all_or_nothing.py:44-72`) with `one_to_all`
    /// (`AoN.pyx:18-191`) for every origin, on one core.
    fn all_or_nothing(&mut self, congested_time: &[f64], iteration: usize) {
        let g = self.graph;
        // cost = c.fixed_cost + self.congested_time (linear_approximation.py:552-553)
        let cost: Vec<f64> = self
            .fixed_cost
            .iter()
            .zip(congested_time)
            .map(|(f, c)| f + c)
            .collect();
        let rows = g.compact.num_links + 1;
        aggregate_link_costs(&cost, &mut self.compact_cost, rows, 1, 0, &self.crosswalk);
        if let Some(paths) = &mut self.paths {
            paths.iterations.push(PathIteration {
                iteration,
                compact_cost: self.compact_cost.clone(),
                alpha: 1.0,
                betas: None,
                origins: Vec::new(),
                empty_origins: Vec::new(),
            });
        }

        let zones = g.num_zones;
        let k = self.ncores;
        let nodes = g.compact.num_nodes;
        let nsk = self.nskims;
        let gstride = nsk + 1;
        let mut temp_link_loads = vec![0.0; rows * k];
        let mut temp_b_nodes = g.compact.b_node.clone();
        let mut pred = vec![0i64; nodes];
        let mut conn = vec![0i64; nodes];
        let mut reached = vec![0i64; nodes];
        let mut tskim = vec![0.0; nodes * nsk.max(1)];
        // Between iterations upstream calls `_aon_results.reset()`, which zeroes the skims.
        self.aon.skims.iter_mut().for_each(|v| *v = 0.0);
        // `aux_res.prepare` makes new select-link buffers for every all-or-nothing
        // (`all_or_nothing.py:49`, `multi_threaded_aon.py:36-53`).
        let mut has_flow_mask = Vec::new();
        if let Some(sl) = &mut self.sl {
            sl.aon
                .arrays_mut()
                .for_each(|a| a.iter_mut().for_each(|v| *v = 0.0));
            has_flow_mask = vec![false; g.compact.num_links];
        }

        for &orig in &g.centroids {
            let i = g.nodes_to_indices[orig as usize] as usize;
            // all_or_nothing.py:57, np.nansum(mat[i, :, :]) over every core.
            let row = &self.demand[i * zones * k..(i + 1) * zones * k];
            let nansum: f64 = row.iter().filter(|v| !v.is_nan()).sum();
            if !(nansum > 0.0 || nsk > 0) {
                continue;
            }
            if g.fs[i] == g.fs[i + 1] {
                // "Centroid ... is not connected" (all_or_nothing.py:59-60)
                continue;
            }
            let origin_index = g.compact.nodes_to_indices[orig as usize] as usize;
            let demand_view =
                &self.demand[origin_index * zones * k..(origin_index + 1) * zones * k];

            let mut nnz: i64;
            let mut destinations = vec![false; nodes];
            if nsk == 0 {
                // AoN.pyx:46-48: destinations whose demand summed over cores is non-zero.
                nnz = 0;
                for j in 0..zones {
                    if sum_cores(j, k, |p| demand_view[p]) != 0.0 {
                        destinations[j] = true;
                        nnz += 1;
                    }
                }
            } else {
                for &c in &g.centroids {
                    destinations[g.nodes_to_indices[c as usize] as usize] = true;
                }
                nnz = zones as i64;
            }
            if nnz == 0 {
                destinations.clear();
                nnz = -1;
            }

            if g.block_centroid_flows {
                blocking_centroid_flows(
                    0,
                    origin_index,
                    zones,
                    &g.compact.fs,
                    &mut temp_b_nodes,
                    &g.compact.b_node,
                );
            }
            let w = path_finding(
                origin_index,
                &mut destinations,
                if nsk > 0 { -1 } else { nnz },
                &self.compact_cost,
                &temp_b_nodes,
                &g.compact.fs,
                &mut pred,
                &g.compact.id,
                &mut conn,
                &mut reached,
            );
            if g.block_centroid_flows {
                blocking_centroid_flows(
                    1,
                    origin_index,
                    zones,
                    &g.compact.fs,
                    &mut temp_b_nodes,
                    &g.compact.b_node,
                );
            }
            if nsk > 0 {
                skim_single_path(
                    origin_index,
                    nodes,
                    nsk,
                    &mut tskim,
                    &pred,
                    &conn,
                    &self.compact_skims,
                    gstride,
                    &reached,
                    w,
                );
                let base = origin_index * zones * nsk;
                self.aon.skims[base..base + zones * nsk].copy_from_slice(&tskim[..zones * nsk]);
            }
            if let Some(sl) = &mut self.sl {
                // AoN.pyx:166-169: select-link and regular loading in one walk.
                sl_network_loading(
                    &sl.links,
                    demand_view,
                    zones,
                    &pred,
                    &conn,
                    &mut temp_link_loads,
                    &mut sl.aon.od,
                    origin_index,
                    &mut sl.aon.ll,
                    &mut has_flow_mask,
                );
            } else {
                network_loading(k, demand_view, zones, &pred, &conn, &mut temp_link_loads);
            }
            // AoN.pyx:180-190 saves this same stopped tree after loading.
            if let Some(paths) = &mut self.paths {
                let it = paths.iterations.last_mut().expect("iteration started");
                let table = OriginPathTable::from_tree(origin_index, zones, &pred, &conn);
                if table.data.is_empty() {
                    // path_file_saving.pyx:44 cannot make a Cython view of a
                    // NULL empty-vector pointer. The actual 1.7.2 writer
                    // reports an unraisable ValueError and creates no file.
                    it.empty_origins.push(origin_index);
                } else {
                    it.origins.push(table);
                }
            }
        }
        // np.sum(aux_res.temp_sl_*, axis=0) over one thread adds each value to 0.0.
        if let Some(sl) = &mut self.sl {
            sl.aon
                .arrays_mut()
                .for_each(|a| a.iter_mut().for_each(|v| *v += 0.0));
        }
        // compact_link_loads = np.sum(temp_link_loads, axis=0) over one core, then
        // assign_link_loads (parallel_numpy.pyx:307-320).
        for (s, &key) in self.crosswalk.iter().enumerate() {
            for j in 0..k {
                self.aon.link_loads[s * k + j] = 0.0 + temp_link_loads[key as usize * k + j];
            }
        }
    }

    fn skim_matrix(&self, values: &[f64]) -> Option<SkimMatrix> {
        if self.nskims == 0 {
            return None;
        }
        Some(SkimMatrix {
            index: self.graph.centroids.clone(),
            fields: self.skim_fields.clone(),
            values: values.to_vec(),
        })
    }
}

/// `LinearApproximation` state (`linear_approximation.py:34-153`).
struct LinearApproximation<'g> {
    algorithm: Algorithm,
    rgap_target: f64,
    max_iter: usize,
    steps_below_needed_to_terminate: usize,
    classes: Vec<ClassState<'g>>,

    iter: usize,
    rgap: f64,
    stepsize: f64,
    conjugate_stepsize: f64,
    steps_below: usize,
    conjugate_direction_max: f64,
    current_direction: Direction,
    next_direction: Option<Direction>,
    betas: [f64; 3],
    iteration_issue: Vec<String>,
    report: Vec<ReportRow>,

    capacity: Vec<f64>,
    free_flow_tt: Vec<f64>,
    vdf: VdfEval,
    congested_time: Vec<f64>,
    vdf_der: Vec<f64>,
    congested_value: Vec<f64>,
    trap_new_flow: Vec<f64>,
    trap_new_cost: Vec<f64>,
    trap_avg_cost: Vec<f64>,
    fw_total_flow: Vec<f64>,
    step_direction_flow: Vec<f64>,
    /// Sum of the preloads by `__supernet_id__` (`linear_approximation.py:111-115`).
    preload: Option<Vec<f64>>,
}

/// Python's `repr` of a float is close enough to Rust's `{:?}` for messages.
fn fmt_float(x: f64) -> String {
    format!("{x:?}")
}

impl LinearApproximation<'_> {
    fn n_links(&self) -> usize {
        self.capacity.len()
    }

    /// `_refresh_congested_costs` (`linear_approximation.py:251-264`).
    fn refresh_congested_costs(&mut self) {
        self.vdf.apply(
            &mut self.congested_time,
            &self.fw_total_flow,
            &self.capacity,
            &self.free_flow_tt,
        );
        for c in &mut self.classes {
            if let Some(k) = c.time_skim_idx {
                let rows = c.graph.compact.num_links + 1;
                aggregate_link_costs(
                    &self.congested_time,
                    &mut c.compact_skims,
                    rows,
                    c.nskims + 1,
                    k,
                    &c.crosswalk,
                );
            }
        }
    }

    /// `calculate_conjugate_stepsize` (`linear_approximation.py:155-191`).
    fn calculate_conjugate_stepsize(&mut self) {
        self.vdf.apply_derivative(
            &mut self.vdf_der,
            &self.fw_total_flow,
            &self.capacity,
            &self.free_flow_tt,
        );
        let n = self.n_links();
        let mut prev_dir_minus_current_sol = Vec::new();
        let mut aon_minus_current_sol = Vec::new();
        let mut aon_minus_prev_dir = Vec::new();
        for c in &self.classes {
            let ll = &c.results.link_loads;
            let sd = &c.step.link_loads;
            let aon = &c.aon.link_loads;
            let k = c.ncores;
            prev_dir_minus_current_sol.push(
                (0..n)
                    .map(|i| sum_cores(i, k, |p| sd[p] - ll[p]))
                    .collect::<Vec<f64>>(),
            );
            aon_minus_current_sol.push(
                (0..n)
                    .map(|i| sum_cores(i, k, |p| aon[p] - ll[p]))
                    .collect::<Vec<f64>>(),
            );
            aon_minus_prev_dir.push(
                (0..n)
                    .map(|i| sum_cores(i, k, |p| aon[p] - sd[p]))
                    .collect::<Vec<f64>>(),
            );
        }
        let mut numerator = vec![0.0; n];
        let mut denominator = vec![0.0; n];
        for c0 in 0..self.classes.len() {
            for c1 in 0..self.classes.len() {
                for i in 0..n {
                    numerator[i] +=
                        prev_dir_minus_current_sol[c0][i] * aon_minus_current_sol[c1][i];
                    denominator[i] += prev_dir_minus_current_sol[c0][i] * aon_minus_prev_dir[c1][i];
                }
            }
        }
        let numerator = np_sum_product(&numerator, &self.vdf_der);
        let denominator = np_sum_product(&denominator, &self.vdf_der);
        // Quirk (linear_approximation.py:179-185): 0/0 gives NaN, which passes
        // both comparisons and becomes the conjugate coefficient.
        let alpha = numerator / denominator;
        self.conjugate_stepsize = if alpha < 0.0 {
            0.0
        } else if alpha > self.conjugate_direction_max {
            self.conjugate_direction_max
        } else {
            alpha
        };
        self.betas[0] = 1.0 - self.conjugate_stepsize;
        self.betas[1] = self.conjugate_stepsize;
        self.betas[2] = 0.0;
    }

    /// `calculate_biconjugate_direction` (`linear_approximation.py:193-242`).
    fn calculate_biconjugate_direction(&mut self) {
        self.vdf.apply_derivative(
            &mut self.vdf_der,
            &self.fw_total_flow,
            &self.capacity,
            &self.free_flow_tt,
        );
        let n = self.n_links();
        let s = self.stepsize;
        let mut w_ = Vec::new();
        let mut x_ = Vec::new();
        let mut y_ = Vec::new();
        let mut z_ = Vec::new();
        for c in &self.classes {
            let sd = &c.step.link_loads;
            let psd = &c.previous.link_loads;
            let ll = &c.results.link_loads;
            let aon = &c.aon.link_loads;
            let k = c.ncores;
            x_.push(
                (0..n)
                    .map(|i| sum_cores(i, k, |p| sd[p] * s + psd[p] * (1.0 - s) - ll[p]))
                    .collect::<Vec<f64>>(),
            );
            y_.push(
                (0..n)
                    .map(|i| sum_cores(i, k, |p| aon[p] - ll[p]))
                    .collect::<Vec<f64>>(),
            );
            z_.push(
                (0..n)
                    .map(|i| sum_cores(i, k, |p| sd[p] - ll[p]))
                    .collect::<Vec<f64>>(),
            );
            w_.push(
                (0..n)
                    .map(|i| sum_cores(i, k, |p| psd[p] - sd[p]))
                    .collect::<Vec<f64>>(),
            );
        }
        let mut mu_numerator = vec![0.0; n];
        let mut mu_denominator = vec![0.0; n];
        let mut nu_nom = vec![0.0; n];
        let mut nu_denom = vec![0.0; n];
        for c0 in 0..self.classes.len() {
            for c1 in 0..self.classes.len() {
                for i in 0..n {
                    mu_numerator[i] += x_[c0][i] * y_[c1][i];
                    mu_denominator[i] += x_[c0][i] * w_[c1][i];
                    nu_nom[i] += z_[c0][i] * y_[c1][i];
                    nu_denom[i] += z_[c0][i] * z_[c1][i];
                }
            }
        }
        let mu_numerator = np_sum_product(&mu_numerator, &self.vdf_der);
        let mu_denominator = np_sum_product(&mu_denominator, &self.vdf_der);
        // Python's max(0.0, x) keeps 0.0 unless x > 0.0, so NaN becomes 0.0.
        let mu = if mu_denominator == 0.0 {
            0.0
        } else {
            let mu = -mu_numerator / mu_denominator;
            if mu > 0.0 { mu } else { 0.0 }
        };
        let nu_nom = np_sum_product(&nu_nom, &self.vdf_der);
        let nu_denom = np_sum_product(&nu_denom, &self.vdf_der);
        let nu = if nu_denom == 0.0 {
            0.0
        } else {
            let nu = -(nu_nom / nu_denom) + mu * s / (1.0 - s);
            if nu > 0.0 { nu } else { 0.0 }
        };
        self.betas[0] = 1.0 / (1.0 + nu + mu);
        self.betas[1] = nu * self.betas[0];
        self.betas[2] = mu * self.betas[0];
    }

    /// `__calculate_step_direction` (`linear_approximation.py:266-450`).
    fn calculate_step_direction(&mut self) {
        let mut sd_flows: Vec<Vec<f64>> = Vec::new();
        let direction = self.next_direction.take();

        if self.iter == 2
            || direction == Some(Direction::Fw)
            || matches!(self.algorithm, Algorithm::Msa | Algorithm::FrankWolfe)
        {
            self.current_direction = Direction::Fw;
            if self.algorithm == Algorithm::BiconjugateFrankWolfe {
                self.next_direction = Some(Direction::Cfw);
            }
            self.conjugate_stepsize = 0.0;
            for c in &mut self.classes {
                let skims = c.nskims > 0;
                c.step.copy_from(&c.aon, skims);
                c.step.total_flows();
                sd_flows.push(c.aon.total_link_loads.clone());
                // linear_approximation.py:288-300
                if let Some(sl) = &mut c.sl {
                    sl.sdr.copy_from(&sl.aon);
                }
            }
        } else if self.iter == 3
            || direction == Some(Direction::Cfw)
            || self.algorithm == Algorithm::ConjugateFrankWolfe
        {
            self.current_direction = Direction::Cfw;
            self.calculate_conjugate_stepsize();
            let cs = self.conjugate_stepsize;
            for c in &mut self.classes {
                let skims = c.nskims > 0;
                c.previous.copy_from(&c.step, skims);
                c.previous.total_flows();
                linear_combination_into_first(&mut c.step.link_loads, &c.aon.link_loads, cs);
                if skims {
                    linear_combination_into_first(&mut c.step.skims, &c.aon.skims, cs);
                }
                // linear_approximation.py:328-358
                if let Some(sl) = &mut c.sl {
                    sl.prev.copy_from(&sl.sdr);
                    for (d, a) in sl.sdr.arrays_mut().zip(sl.aon.arrays()) {
                        linear_combination_into_first(d, a, cs);
                    }
                }
                c.step.total_flows();
                sd_flows.push(c.step.total_link_loads.clone());
            }
        } else {
            self.current_direction = Direction::Bfw;
            self.calculate_biconjugate_direction();
            let betas = self.betas;
            for c in &mut self.classes {
                let skims = c.nskims > 0;
                c.temp_copy.copy_from(&c.step, skims);
                c.temp_copy.total_flows();
                triple_linear_combination_into_second(
                    &mut c.step.link_loads,
                    &c.aon.link_loads,
                    &c.previous.link_loads,
                    &betas,
                );
                c.step.total_flows();
                if skims {
                    triple_linear_combination_into_second(
                        &mut c.step.skims,
                        &c.aon.skims,
                        &c.previous.skims,
                        &betas,
                    );
                }
                // linear_approximation.py:398-441
                if let Some(sl) = &mut c.sl {
                    sl.temp.copy_from(&sl.sdr);
                    for ((d, a), p) in sl
                        .sdr
                        .arrays_mut()
                        .zip(sl.aon.arrays())
                        .zip(sl.prev.arrays())
                    {
                        triple_linear_combination_into_second(d, a, p, &betas);
                    }
                    sl.prev.copy_from(&sl.temp);
                }
                // np.sum(stp_dir.link_loads, axis=1)
                let (sd, k) = (&c.step.link_loads, c.ncores);
                sd_flows.push(
                    (0..c.step.total_link_loads.len())
                        .map(|i| sum_cores(i, k, |p| sd[p]))
                        .collect(),
                );
                c.previous.copy_from(&c.temp_copy, skims);
                c.previous.total_flows();
            }
        }
        let n = self.n_links();
        self.step_direction_flow = sum_axis0(&sd_flows, n);
    }

    /// `__retry_with_fw_direction` (`linear_approximation.py:452-460`).
    fn retry_with_fw_direction(&mut self, msg: String) {
        if self.algorithm == Algorithm::BiconjugateFrankWolfe {
            self.betas = [-1.0; 3];
        }
        self.iteration_issue.push(msg);
        self.next_direction = Some(Direction::Fw);
        self.calculate_step_direction();
        self.calculate_stepsize();
    }

    /// `__derivative_of_objective_stepsize_dependent` (`linear_approximation.py:688-698`).
    fn derivative_dependent(&mut self, stepsize: f64, const_term: f64) -> f64 {
        let mut x = vec![0.0; self.n_links()];
        linear_combination(
            &mut x,
            &self.step_direction_flow,
            &self.fw_total_flow,
            stepsize,
        );
        self.vdf.apply(
            &mut self.congested_value,
            &x,
            &self.capacity,
            &self.free_flow_tt,
        );
        let link_cost_term = sum_a_times_b_minus_c(
            &self.congested_value,
            &self.step_direction_flow,
            &self.fw_total_flow,
        );
        link_cost_term + const_term
    }

    /// `__derivative_of_objective_stepsize_independent` (`linear_approximation.py:700-710`).
    fn derivative_independent(&self) -> f64 {
        let mut class_specific_term = 0.0;
        for c in &self.classes {
            class_specific_term += sum_a_times_b_minus_c(
                &c.fixed_cost,
                &c.step.total_link_loads,
                &c.results.total_link_loads,
            );
        }
        class_specific_term
    }

    /// `__objective_change_at_stepsize` (`linear_approximation.py:712-754`).
    fn objective_change_at_stepsize(&mut self, independent: f64, stepsize: f64) -> f64 {
        linear_combination(
            &mut self.trap_new_flow,
            &self.step_direction_flow,
            &self.fw_total_flow,
            stepsize,
        );
        self.vdf.apply(
            &mut self.trap_new_cost,
            &self.trap_new_flow,
            &self.capacity,
            &self.free_flow_tt,
        );
        for i in 0..self.trap_avg_cost.len() {
            self.trap_avg_cost[i] = self.congested_time[i] + self.trap_new_cost[i];
        }
        let link_term = 0.5
            * stepsize
            * sum_a_times_b_minus_c(
                &self.trap_avg_cost,
                &self.step_direction_flow,
                &self.fw_total_flow,
            );
        let fixed_cost_term = stepsize * independent;
        link_term + fixed_cost_term
    }

    /// `__clip_stepsize` (`linear_approximation.py:756-765`). `Err` is the
    /// ValueError upstream raises for a non-finite step.
    fn clip_stepsize(&mut self, stepsize: f64, upper_bound: f64) -> Result<f64, String> {
        if !stepsize.is_finite() {
            return Err(format!(
                "Non-finite stepsize {} encountered",
                fmt_float(stepsize)
            ));
        }
        // min(max(stepsize, 0.0), upper_bound) with Python's first-wins ties.
        let lower = if 0.0 > stepsize { 0.0 } else { stepsize };
        let clipped = if upper_bound < lower {
            upper_bound
        } else {
            lower
        };
        if clipped != stepsize {
            self.iteration_issue.push(format!(
                "Stepsize {} outside [0, {}]; clipping to {}.",
                fmt_float(stepsize),
                fmt_float(upper_bound),
                fmt_float(clipped)
            ));
        }
        Ok(clipped)
    }

    /// `use_tiny_step` inside `calculate_stepsize` (`linear_approximation.py:805-813`).
    fn use_tiny_step(&mut self, message: &str, alpha_max: f64) {
        let tiny_step = 1e-2 / self.iter as f64;
        if !message.is_empty() {
            self.iteration_issue.push(message.to_string());
        }
        self.stepsize = self
            .clip_stepsize(tiny_step, alpha_max)
            .expect("tiny step is finite");
    }

    /// Conjugate and biconjugate failure handling: a tiny step after a
    /// Frank-Wolfe direction, otherwise a retry in the Frank-Wolfe direction.
    fn line_search_failed(&mut self, msg: String, alpha_max: f64) {
        if self.current_direction == Direction::Fw {
            self.use_tiny_step(&msg, alpha_max);
        } else {
            self.retry_with_fw_direction(msg);
        }
    }

    /// `calculate_stepsize` (`linear_approximation.py:767-906`).
    fn calculate_stepsize(&mut self) {
        if self.algorithm == Algorithm::Msa {
            self.stepsize = self
                .clip_stepsize(1.0 / self.iter as f64, 1.0)
                .expect("MSA step is finite");
            return;
        }

        if self.algorithm.is_conjugate() {
            // alpha_max = min(1.0, 1.0 / max(iter, 1) ** 0.5) for BFW (:793). Python's
            // int ** 0.5 calls the C runtime's pow, as `pow` here does.
            let alpha_max = if self.algorithm == Algorithm::BiconjugateFrankWolfe {
                let v = 1.0 / pow(self.iter.max(1) as f64, 0.5);
                if v < 1.0 { v } else { 1.0 }
            } else {
                1.0
            };
            let independent = self.derivative_independent();
            let res = minimize_scalar_bounded(
                |s| self.objective_change_at_stepsize(independent, s),
                0.0,
                alpha_max,
                1e-4,
                10,
            );

            let candidate = match self.clip_stepsize(res.x, alpha_max) {
                Ok(v) => v,
                Err(e) => {
                    let msg = format!("BFW/CFW line search returned an invalid stepsize. ('{e}',)");
                    self.line_search_failed(msg, alpha_max);
                    return;
                }
            };
            let z_interior = res.fun;
            if !z_interior.is_finite() {
                let msg = format!(
                    "BFW/CFW line search returned a non-finite objective value ({}); falling back to FW.",
                    if z_interior.is_nan() {
                        "nan".to_string()
                    } else {
                        fmt_float(z_interior)
                    }
                );
                self.line_search_failed(msg, alpha_max);
                return;
            }
            let z_at_max = self.objective_change_at_stepsize(independent, alpha_max);
            if !z_at_max.is_finite() {
                let msg = format!(
                    "BFW/CFW line search returned a non-finite boundary objective ({}); falling back to FW.",
                    if z_at_max.is_nan() {
                        "nan".to_string()
                    } else {
                        fmt_float(z_at_max)
                    }
                );
                self.line_search_failed(msg, alpha_max);
                return;
            }
            if z_at_max < z_interior && z_at_max < 0.0 {
                self.stepsize = self.clip_stepsize(alpha_max, alpha_max).expect("finite");
            } else if z_interior < 0.0 {
                self.stepsize = candidate;
            } else {
                let msg =
                    "BFW/CFW direction yielded no improvement; falling back to FW.".to_string();
                if self.current_direction == Direction::Fw {
                    self.use_tiny_step("", alpha_max);
                } else {
                    self.retry_with_fw_direction(msg);
                }
                return;
            }
            assert!(0.0 <= self.stepsize && self.stepsize <= alpha_max + 1e-12);
            return;
        }

        // Frank-Wolfe: root of the objective's derivative on [0, 1] (:861-906).
        let class_specific_term = self.derivative_independent();
        // x_tol = max(min(1e-6, rgap * 1e-5), 1e-12) with Python's first-wins ties.
        let m = {
            let v = self.rgap * 1e-5;
            if v < 1e-6 { v } else { 1e-6 }
        };
        let x_tol = if 1e-12 > m { 1e-12 } else { m };

        let outcome = root_scalar_brentq(
            |s| self.derivative_dependent(s, class_specific_term),
            0.0,
            1.0,
            x_tol,
        );
        let failed = match outcome {
            Ok(r) => match self.clip_stepsize(r.root, 1.0) {
                Ok(v) => {
                    self.stepsize = v;
                    None
                }
                Err(e) => Some(e),
            },
            Err(_) => Some("f(a) and f(b) must have different signs".to_string()),
        };
        if let Some(err) = failed {
            // ValueError branch (:874-904): decide by the derivative at zero.
            let d0_for_branch = self.derivative_dependent(0.0, class_specific_term);
            if d0_for_branch >= 0.0 {
                if self.current_direction == Direction::Fw
                    || self.algorithm == Algorithm::FrankWolfe
                {
                    let tiny_step = 1e-2 / self.iter as f64;
                    self.stepsize = self.clip_stepsize(tiny_step, 1.0).expect("finite");
                } else {
                    let msg = format!(
                        "Found bad conjugate direction step. Performing FW search. ('{err}',)"
                    );
                    self.retry_with_fw_direction(msg);
                }
            } else {
                self.stepsize = self.clip_stepsize(1.0, 1.0).expect("finite");
            }
        }
        assert!(0.0 <= self.stepsize && self.stepsize <= 1.0);
    }

    /// `check_convergence` (`linear_approximation.py:908-942`).
    fn check_convergence(&mut self) -> bool {
        // Quirk: no gap is computed after a full step; rgap keeps its last value.
        if self.stepsize == 1.0 {
            return false;
        }
        let mut aon_cost = 0.0;
        let mut current_cost = 0.0;
        for c in &self.classes {
            let cost: Vec<f64> = self
                .congested_time
                .iter()
                .zip(&c.fixed_cost)
                .map(|(t, f)| t + f)
                .collect();
            aon_cost += np_sum_product(&cost, &c.aon.total_link_loads);
            current_cost += np_sum_product(&cost, &c.results.total_link_loads);
        }
        if current_cost != 0.0 {
            self.rgap = (current_cost - aon_cost).abs() / current_cost;
        } else {
            let trivially_converged = aon_cost == 0.0;
            self.rgap = if trivially_converged {
                0.0
            } else {
                f64::INFINITY
            };
            return trivially_converged;
        }
        self.rgap_target >= self.rgap
    }

    /// `_apply_assigned_flow` (`linear_approximation.py:244-249`): the flows
    /// just assigned, with any preload added on top.
    fn apply_assigned_flow(&mut self, mut total: Vec<f64>) {
        if let Some(p) = &self.preload {
            for (t, &x) in total.iter_mut().zip(p) {
                *t += x;
            }
        }
        self.fw_total_flow = total;
    }

    /// `execute` (`linear_approximation.py:476-686`), main loop.
    fn execute(&mut self, share_trees: bool) {
        // A terminal-station assignment can have two graphs on the same
        // physical links. Reuse trees only within contiguous groups that
        // share the identical graph, without reordering any class totals.
        let mut start = 0;
        let groups: Vec<_> = self
            .classes
            .chunk_by(|a, b| std::ptr::eq(a.graph, b.graph))
            .map(|group| {
                let range = start..start + group.len();
                start = range.end;
                (range, share_trees && shared_trees::eligible(group))
            })
            .collect();
        // :534
        self.apply_assigned_flow(vec![0.0; self.n_links()]);
        self.refresh_congested_costs();

        for iter in 1..=self.max_iter {
            self.iter = iter;
            self.iteration_issue.clear();

            for (range, enabled) in &groups {
                let group = &mut self.classes[range.clone()];
                if !enabled || !shared_trees::all_or_nothing(group, &self.congested_time) {
                    for c in group {
                        c.all_or_nothing(&self.congested_time, self.iter);
                    }
                }
            }
            for c in &mut self.classes {
                // c._aon_results.link_loads *= c.pce (:561)
                for v in c.aon.link_loads.iter_mut() {
                    *v *= c.pce;
                }
                c.aon.total_flows();
            }

            let mut flows: Vec<Vec<f64>> = Vec::new();
            if self.iter == 1 {
                for c in &mut self.classes {
                    let skims = c.nskims > 0;
                    c.results.copy_from(&c.aon, skims);
                    c.results.total_flows();
                    // linear_approximation.py:575-590
                    if let Some(sl) = &mut c.sl {
                        sl.results.copy_from(&sl.aon);
                    }
                    flows.push(c.results.total_link_loads.clone());
                }
            } else {
                self.calculate_step_direction();
                self.calculate_stepsize();
                let s = self.stepsize;
                for c in &mut self.classes {
                    linear_combination_into_second(
                        &mut c.results.link_loads,
                        &c.step.link_loads,
                        s,
                    );
                    if c.nskims > 0 {
                        linear_combination_into_second(&mut c.results.skims, &c.step.skims, s);
                    }
                    // linear_approximation.py:614-632
                    if let Some(sl) = &mut c.sl {
                        for (r, d) in sl.results.arrays_mut().zip(sl.sdr.arrays()) {
                            linear_combination_into_second(r, d, s);
                        }
                    }
                    c.results.total_flows();
                    flows.push(c.results.total_link_loads.clone());
                }
            }
            let n = self.n_links();
            // :637
            self.apply_assigned_flow(sum_axis0(&flows, n));

            for c in &mut self.classes {
                if let Some(paths) = &mut c.paths {
                    let it = paths.iterations.last_mut().expect("iteration captured");
                    it.alpha = self.stepsize;
                    it.betas = if self.algorithm.is_conjugate() {
                        Some(self.betas)
                    } else {
                        None
                    };
                }
            }

            if self.algorithm == Algorithm::AllOrNothing {
                break;
            }

            // Gap with the costs used for this iteration's all-or-nothing (:642-645).
            let converged = if self.iter > 1 {
                self.check_convergence()
            } else {
                false
            };
            self.refresh_congested_costs();

            self.report.push(ReportRow {
                iteration: self.iter,
                rgap: self.rgap,
                alpha: self.stepsize,
                warnings: self.iteration_issue.join("; "),
                betas: if self.algorithm.is_conjugate() {
                    Some(self.betas)
                } else {
                    None
                },
            });

            if converged {
                self.steps_below += 1;
                if self.steps_below >= self.steps_below_needed_to_terminate {
                    break;
                }
            } else {
                self.steps_below = 0;
            }
        }

        for c in &mut self.classes {
            for v in c.results.link_loads.iter_mut() {
                *v /= c.pce;
            }
            c.results.total_flows();
        }
    }
}

/// The volume-delay function of a run: upstream's one function for every
/// link, or this port's per-link choice ([`LinkVdf`], no upstream reference).
enum VdfEval {
    /// The function and one supernet-ordered array per parameter, in kernel
    /// order (`self.vdf_parameters`, `traffic_assignment.py:416-447`).
    Single(VdfFunction, Vec<Vec<f64>>),
    PerLink(LinkVdf),
}

impl VdfEval {
    fn apply(&self, out: &mut [f64], flows: &[f64], capacity: &[f64], fftime: &[f64]) {
        match self {
            VdfEval::Single(f, p) => f.apply(out, flows, capacity, fftime, p),
            VdfEval::PerLink(l) => l.apply(out, flows, capacity, fftime),
        }
    }

    fn apply_derivative(&self, out: &mut [f64], flows: &[f64], capacity: &[f64], fftime: &[f64]) {
        match self {
            VdfEval::Single(f, p) => f.apply_derivative(out, flows, capacity, fftime, p),
            VdfEval::PerLink(l) => l.apply_derivative(out, flows, capacity, fftime),
        }
    }
}

/// The per-link functions and parameters of a spec with a function field,
/// in supernet order. Not an upstream feature (see [`AssignmentSpec::vdf_field`]).
fn link_vdf(graph: &Graph, spec: &AssignmentSpec, field: &str) -> Result<LinkVdf, AssignmentError> {
    let codes = graph.supernet_field(field)?;
    let mut functions = Vec::with_capacity(codes.len());
    for &c in &codes {
        functions.push(VdfFunction::from_code(c).ok_or_else(|| {
            AssignmentError::InvalidValues(format!(
                "{field} holds {c}, which is not a volume-delay function code (0 to 4)"
            ))
        })?);
    }
    let mut arrays: Vec<Vec<f64>> = Vec::new();
    for name in LINK_VDF_PARAMETERS {
        let p = match name {
            "alpha" => Some(&spec.alpha),
            "beta" => Some(&spec.beta),
            "tau" => spec.tau.as_ref(),
            _ => spec.length.as_ref(),
        };
        let used = functions
            .iter()
            .any(|f| f.parameter_bounds().iter().any(|(p, _, _)| *p == name));
        arrays.push(match (p, used) {
            (_, false) => Vec::new(),
            (None, true) => {
                return Err(AssignmentError::InvalidValues(format!(
                    "{name} should exist in the set of parameters provided"
                )));
            }
            (Some(VdfParameter::Field(f)), true) => graph.supernet_field(f)?,
            (Some(VdfParameter::Value(v)), true) => vec![*v; graph.num_links],
        });
    }
    LinkVdf::new(functions, &arrays[0], &arrays[1], &arrays[2], &arrays[3])
        .map_err(AssignmentError::InvalidValues)
}

/// Upstream `_check_field`: no NaN, and positive unless zeros are allowed (`traffic_assignment.py:146-159`).
fn check_field(graph: &Graph, class: &str, field: &str) -> Result<(), AssignmentError> {
    let v = graph.field(field)?;
    if v.iter().any(|x| x.is_nan()) {
        return Err(AssignmentError::InvalidValues(format!(
            "At least one link for {field} is NaN for '{class}'"
        )));
    }
    if v.iter().any(|&x| x <= 0.0) {
        return Err(AssignmentError::InvalidValues(format!(
            "There is at least one link with zero or negative {field} for '{class}'"
        )));
    }
    Ok(())
}

/// Build a supernet-ordered parameter array and check its bounds (`traffic_assignment.py:427-445`).
fn vdf_parameter(
    graph: &Graph,
    name: &str,
    p: &VdfParameter,
    minimum: f64,
    maximum: f64,
) -> Result<Vec<f64>, AssignmentError> {
    let array = match p {
        VdfParameter::Field(f) => graph.supernet_field(f)?,
        VdfParameter::Value(v) => vec![*v; graph.num_links],
    };
    if array.iter().any(|x| x.is_nan()) {
        return Err(AssignmentError::InvalidValues(format!(
            "At least one {name} is NaN"
        )));
    }
    if array.iter().any(|&x| x < minimum) {
        return Err(AssignmentError::InvalidValues(format!(
            "At least one {name} is less than {minimum}"
        )));
    }
    if array.iter().any(|&x| x > maximum) {
        return Err(AssignmentError::InvalidValues(format!(
            "At least one {name} is greater than {maximum}"
        )));
    }
    Ok(array)
}

/// Every parameter of the spec's function, in kernel order (`traffic_assignment.py:416-447`).
fn vdf_parameters(graph: &Graph, spec: &AssignmentSpec) -> Result<Vec<Vec<f64>>, AssignmentError> {
    let mut out = Vec::new();
    for &(name, minimum, maximum) in spec.vdf.parameter_bounds() {
        let p = match name {
            "alpha" => Some(&spec.alpha),
            "beta" => Some(&spec.beta),
            "tau" => spec.tau.as_ref(),
            "length" => spec.length.as_ref(),
            _ => None,
        };
        let p = p.ok_or_else(|| {
            AssignmentError::InvalidValues(format!(
                "{name} should exist in the set of parameters provided"
            ))
        })?;
        out.push(vdf_parameter(graph, name, p, minimum, maximum)?);
    }
    Ok(out)
}

/// Compact link IDs of each set (`TrafficClass.set_select_links`, `traffic_class.py:154-189`).
fn select_link_state(g: &Graph, sets: &[SelectLinkSet]) -> Result<SlState, AssignmentError> {
    let mut names: Vec<String> = Vec::new();
    let mut links = Vec::new();
    for set in sets {
        // traffic_class.py:164-166: spaces become underscores.
        let name = set.name.split(' ').collect::<Vec<_>>().join("_");
        if names.contains(&name) {
            return Err(AssignmentError::InvalidValues(format!(
                "select-link set {name} appears twice"
            )));
        }
        let mut ids: Vec<i64> = Vec::new();
        for &(link, dir) in &set.links {
            // traffic_class.py:170-175: direction 0 matches both directions.
            let rows: Vec<usize> = (0..g.num_links)
                .filter(|&i| {
                    g.edges.link_id[i] == link
                        && if dir == 0 {
                            g.edges.direction[i] == -1 || g.edges.direction[i] == 1
                        } else {
                            g.edges.direction[i] == dir
                        }
                })
                .collect();
            if rows.is_empty() {
                return Err(AssignmentError::InvalidValues(format!(
                    "link_id or direction ({link}, {dir}) is not present within graph."
                )));
            }
            // traffic_class.py:178-187: a compact link already in the set is dropped.
            for i in rows {
                let comp = g.edges.compressed_id[i];
                if !ids.contains(&comp) {
                    ids.push(comp);
                }
            }
        }
        names.push(name);
        links.push(ids);
    }
    let n = names.len();
    let zones = g.num_zones;
    let cl = g.compact.num_links;
    let arrays = || SlArrays::new(n, zones, cl);
    Ok(SlState {
        names,
        links,
        aon: arrays(),
        sdr: arrays(),
        prev: arrays(),
        temp: arrays(),
        results: arrays(),
    })
}

/// Run a traffic assignment (`TrafficAssignment.execute`, then `results()`
/// and `report()`).
pub fn assign(
    spec: &AssignmentSpec,
    classes: &[TrafficClass<'_>],
) -> Result<AssignmentResults, AssignmentError> {
    let multi: Vec<MultiCoreClass> = classes.iter().map(MultiCoreClass::from).collect();
    assign_cores(spec, &multi)
}

/// [`assign`] for classes with several demand cores each. Select-link
/// analysis on a class with more than one core is not ported and is refused.
pub fn assign_cores(
    spec: &AssignmentSpec,
    classes: &[MultiCoreClass<'_>],
) -> Result<AssignmentResults, AssignmentError> {
    assign_cores_impl(spec, classes, false).map(|(result, _)| result)
}

/// Run an assignment and retain each iteration's exact compact path tables,
/// costs, graph correspondence, alpha and beta values for later reuse.
/// Existing [`assign`] keeps its default behavior and allocates no archive.
pub fn assign_with_paths(
    spec: &AssignmentSpec,
    classes: &[TrafficClass<'_>],
) -> Result<(AssignmentResults, AssignmentPaths), AssignmentError> {
    let multi: Vec<MultiCoreClass> = classes.iter().map(MultiCoreClass::from).collect();
    assign_cores_with_paths(spec, &multi)
}

/// [`assign_with_paths`] with several demand cores per class.
pub fn assign_cores_with_paths(
    spec: &AssignmentSpec,
    classes: &[MultiCoreClass<'_>],
) -> Result<(AssignmentResults, AssignmentPaths), AssignmentError> {
    let (result, paths) = assign_cores_impl(spec, classes, true)?;
    Ok((result, paths.expect("capture requested")))
}

fn assign_cores_impl(
    spec: &AssignmentSpec,
    classes: &[MultiCoreClass<'_>],
    capture_paths: bool,
) -> Result<(AssignmentResults, Option<AssignmentPaths>), AssignmentError> {
    assign_cores_with_tree_policy(spec, classes, capture_paths, true)
}

// The disabled policy exercises the original class-by-class algorithm in tests.
fn assign_cores_with_tree_policy(
    spec: &AssignmentSpec,
    classes: &[MultiCoreClass<'_>],
    capture_paths: bool,
    share_trees: bool,
) -> Result<(AssignmentResults, Option<AssignmentPaths>), AssignmentError> {
    let first = classes.first().ok_or(AssignmentError::NoClasses)?;
    let g0 = first.graph;
    let mut names = std::collections::HashSet::new();
    for c in classes {
        if !names.insert(c.name.clone()) {
            return Err(AssignmentError::DuplicateClass(c.name.clone()));
        }
        if c.graph.num_links != g0.num_links || c.graph.centroids != g0.centroids {
            return Err(AssignmentError::IncompatibleGraphs(format!(
                "class {} differs from class {}",
                c.name, first.name
            )));
        }
        let zones = c.graph.num_zones;
        if c.cores.is_empty() {
            return Err(AssignmentError::InvalidValues(format!(
                "class {} has no demand core",
                c.name
            )));
        }
        for (_, d) in &c.cores {
            if d.len() != zones * zones {
                return Err(AssignmentError::DemandSize {
                    class: c.name.clone(),
                    expected: zones * zones,
                    found: d.len(),
                });
            }
        }
        if c.cores.len() > 1
            && spec
                .select_links
                .iter()
                .any(|s| s.class == c.name && !s.sets.is_empty())
        {
            return Err(AssignmentError::InvalidValues(format!(
                "select-link analysis on class {}, which has several demand cores, is not ported",
                c.name
            )));
        }
        check_field(c.graph, &c.name, &spec.time_field)?;
        check_field(c.graph, &c.name, &spec.capacity_field)?;
    }

    for sl in &spec.select_links {
        if !classes.iter().any(|c| c.name == sl.class) {
            return Err(AssignmentError::InvalidValues(format!(
                "select links given for class {}, which is not assigned",
                sl.class
            )));
        }
    }

    let preload = preload_vector(g0, &spec.preloads)?;
    let free_flow_tt = g0.supernet_field(&spec.time_field)?;
    let capacity = g0.supernet_field(&spec.capacity_field)?;
    let vdf = match &spec.vdf_field {
        None => VdfEval::Single(spec.vdf, vdf_parameters(g0, spec)?),
        Some(field) => VdfEval::PerLink(link_vdf(g0, spec, field)?),
    };
    let n = g0.num_links;
    let time_field = spec.time_field.to_lowercase();

    let mut states = Vec::with_capacity(classes.len());
    for c in classes {
        let g = c.graph;
        let skim_fields: Vec<String> = c.skim_fields.iter().map(|s| s.to_lowercase()).collect();
        let nskims = skim_fields.len();
        let rows = g.compact.num_links + 1;
        let mut compact_skims = vec![0.0; rows * (nskims + 1)];
        for (j, f) in skim_fields.iter().enumerate() {
            let col = g.compact_field(f)?;
            for i in 0..rows {
                compact_skims[i * (nskims + 1) + j] = col[i];
            }
        }
        let mut fixed_cost = vec![0.0; n];
        if let Some(fc) = &c.fixed_cost {
            let v = g.field(&fc.field)?;
            if v.iter().any(|&x| x < 0.0) {
                return Err(AssignmentError::InvalidValues(format!(
                    "Cost field {} has negative values",
                    fc.field
                )));
            }
            for i in 0..g.num_links {
                let x = v[i] * fc.multiplier / fc.value_of_time;
                fixed_cost[g.edges.supernet_id[i] as usize] = if x.is_nan() { 0.0 } else { x };
            }
        }
        let skim_len = g.num_zones * g.num_zones * nskims;
        let k = c.cores.len();
        let zz = g.num_zones * g.num_zones;
        let mut demand = vec![0.0; zz * k];
        for (j, (_, d)) in c.cores.iter().enumerate() {
            for (p, &v) in d.iter().enumerate() {
                demand[p * k + j] = v;
            }
        }
        // An empty dictionary turns select-link analysis off (`if c._selected_links:`).
        let mut sl = None;
        for s in spec.select_links.iter().filter(|s| s.class == c.name) {
            if !s.sets.is_empty() {
                sl = Some(select_link_state(g, &s.sets)?);
            }
        }
        states.push(ClassState {
            name: c.name.clone(),
            demand_names: c.cores.iter().map(|(n, _)| n.clone()).collect(),
            graph: g,
            demand,
            ncores: k,
            pce: c.pce,
            time_skim_idx: skim_fields.iter().position(|f| *f == time_field),
            skim_fields,
            nskims,
            fixed_cost,
            crosswalk: g.supernet_crosswalk(),
            compact_cost: g.compact_field(&spec.time_field)?,
            compact_skims,
            results: Loads::new(n, k, skim_len),
            aon: Loads::new(n, k, skim_len),
            step: Loads::new(n, k, skim_len),
            previous: Loads::new(n, k, skim_len),
            temp_copy: Loads::new(n, k, skim_len),
            sl,
            paths: capture_paths.then(|| ClassPaths::new(c)),
        });
    }

    let mut la = LinearApproximation {
        algorithm: spec.algorithm,
        rgap_target: spec.rgap_target,
        max_iter: spec.max_iter,
        steps_below_needed_to_terminate: spec.steps_below_needed_to_terminate,
        classes: states,
        iter: 0,
        rgap: f64::INFINITY,
        stepsize: 1.0,
        conjugate_stepsize: 0.0,
        steps_below: 0,
        conjugate_direction_max: 0.99999,
        current_direction: Direction::Fw,
        next_direction: None,
        betas: [1.0, 0.0, 0.0],
        iteration_issue: Vec::new(),
        report: Vec::new(),
        congested_time: free_flow_tt.clone(),
        vdf_der: free_flow_tt.clone(),
        congested_value: free_flow_tt.clone(),
        trap_new_flow: vec![0.0; n],
        trap_new_cost: vec![0.0; n],
        trap_avg_cost: vec![0.0; n],
        fw_total_flow: vec![0.0; n],
        step_direction_flow: vec![0.0; n],
        preload,
        capacity,
        free_flow_tt,
        vdf,
    };
    la.execute(share_trees);

    let links = link_results(&la, g0);
    let classes_out = la
        .classes
        .iter()
        .map(|c| {
            let cores: Vec<CoreFlows> = (0..c.ncores)
                .map(|j| {
                    let (flow_ab, flow_ba, flow_tot) = class_flows(c, j);
                    CoreFlows {
                        name: c.demand_names[j].clone(),
                        flow_ab,
                        flow_ba,
                        flow_tot,
                    }
                })
                .collect();
            let first = &cores[0];
            ClassResults {
                name: c.name.clone(),
                demand_name: c.demand_names[0].clone(),
                flow_ab: first.flow_ab.clone(),
                flow_ba: first.flow_ba.clone(),
                flow_tot: first.flow_tot.clone(),
                cores: cores.clone(),
                link_loads: c.results.link_loads.clone(),
                final_skims: c.skim_matrix(&c.aon.skims),
                blended_skims: c.skim_matrix(&c.results.skims),
                select_links: select_link_results(c),
                last_compact_cost: c.compact_cost.clone(),
            }
        })
        .collect();
    let paths = capture_paths.then(|| AssignmentPaths {
        algorithm: la.algorithm,
        classes: la
            .classes
            .iter_mut()
            .map(|c| c.paths.take().expect("capture requested"))
            .collect(),
    });
    Ok((
        AssignmentResults {
            algorithm: la.algorithm,
            iterations: la.iter,
            rgap: la.rgap,
            report: la.report.clone(),
            links,
            classes: classes_out,
            total_flow: la.fw_total_flow.clone(),
            congested_time: la.congested_time.clone(),
        },
        paths,
    ))
}

/// The preload vector by `__supernet_id__`: each preload merged onto the
/// first class's edges sorted by `__supernet_id__`, missing edges filled
/// with 0 (`traffic_assignment.py:535-565`), then the columns summed row by
/// row in sorted name order (`columns.difference`, then `sum(axis=1)`,
/// `linear_approximation.py:113-115`).
fn preload_vector(g: &Graph, preloads: &[Preload]) -> Result<Option<Vec<f64>>, AssignmentError> {
    if preloads.is_empty() {
        return Ok(None);
    }
    let mut row_of: HashMap<(i64, i8), usize> = HashMap::new();
    for i in 0..g.num_links {
        row_of.insert(
            (g.edges.link_id[i], g.edges.direction[i]),
            g.edges.supernet_id[i] as usize,
        );
    }
    let mut names = std::collections::HashSet::new();
    let mut columns: Vec<(&str, Vec<f64>)> = Vec::new();
    for p in preloads {
        // :551-560
        if p.loads.is_empty() {
            return Err(AssignmentError::InvalidValues(
                "Cannot set empty preload!".into(),
            ));
        }
        if !names.insert(p.name.as_str()) {
            return Err(AssignmentError::InvalidValues(format!(
                "New preload has duplicate name {}",
                p.name
            )));
        }
        let mut col = vec![0.0; g.num_links];
        let mut seen = std::collections::HashSet::new();
        for &(link, dir, value) in &p.loads {
            // A repeated key would make upstream's merge add rows and misalign the vector.
            if !seen.insert((link, dir)) {
                return Err(AssignmentError::InvalidValues(format!(
                    "preload {} lists link {link} direction {dir} twice",
                    p.name
                )));
            }
            if let Some(&s) = row_of.get(&(link, dir)) {
                // :565 fillna(0) also turns a NaN preload into 0.
                col[s] = if value.is_nan() { 0.0 } else { value };
            }
        }
        columns.push((p.name.as_str(), col));
    }
    columns.sort_by(|a, b| a.0.cmp(b.0));
    let mut out = vec![0.0; g.num_links];
    for (s, v) in out.iter_mut().enumerate() {
        // np.sum along a row: the first value, plus the rest summed from 0.0.
        let rest: Vec<f64> = columns[1..].iter().map(|c| c.1[s]).collect();
        *v = if rest.is_empty() {
            columns[0].1[s]
        } else {
            columns[0].1[s] + crate::numsum::np_sum(&rest)
        };
    }
    Ok(Some(out))
}

impl AssignmentResults {
    /// `TrafficAssignment.skim_congested(skim_fields)` for one class
    /// (`traffic_assignment.py:582-600`, `traffic_class.py:191-208`): skims
    /// between the class's centroids of `skim_fields`, then
    /// `__assignment_cost__` and `__congested_time__`. `graph` is the class's
    /// graph and `time_field` the run's time field.
    ///
    /// Three things upstream does that this keeps:
    /// - Paths minimise the costs of the last all-or-nothing
    ///   ([`ClassResults::last_compact_cost`]), not the final congested times:
    ///   skimming reads `graph.compact_cost`, which the assignment last set
    ///   before its final cost update (`AoN.pyx:445`,
    ///   `linear_approximation.py:552-553`).
    /// - `__assignment_cost__` is `graph.cost`, which the assignment set to
    ///   the time field (free-flow time) and never updates
    ///   (`linear_approximation.py:533`).
    /// - `__congested_time__` is the final congested time, which is in
    ///   `__supernet_id__` order, assigned to graph rows by position
    ///   (`traffic_class.py:199-201`); where the two orders differ it sits on
    ///   other links.
    pub fn skim_congested(
        &self,
        class: usize,
        graph: &Graph,
        time_field: &str,
        skim_fields: &[&str],
    ) -> Result<SkimMatrix, GraphError> {
        let c = &self.classes[class];
        let mut cols: Vec<Vec<f64>> = skim_fields
            .iter()
            .map(|f| graph.compact_field(f))
            .collect::<Result<_, _>>()?;
        cols.push(graph.aggregate_to_compact(graph.field(time_field)?));
        cols.push(graph.aggregate_to_compact(&self.congested_time[..graph.num_links]));
        let mut names: Vec<String> = skim_fields.iter().map(|s| s.to_lowercase()).collect();
        names.push("__assignment_cost__".into());
        names.push("__congested_time__".into());
        Ok(graph.skim_compact(&c.last_compact_cost, &cols, names))
    }
}

/// (graph row, network row) pairs.
pub(crate) type RowPairs = Vec<(usize, usize)>;

/// `_get_graph_to_network_mapping` (`graph.py:26-35`): unique link IDs, and
/// the network row of each AB edge and each BA edge.
pub(crate) fn network_mapping(g: &Graph) -> (Vec<i64>, RowPairs, RowPairs) {
    let mut unique = g.edges.link_id.clone();
    unique.sort_unstable();
    unique.dedup();
    let rank: HashMap<i64, usize> = unique.iter().enumerate().map(|(i, &l)| (l, i)).collect();
    let mut ab = Vec::new();
    let mut ba = Vec::new();
    for i in 0..g.num_links {
        let r = rank[&g.edges.link_id[i]];
        if g.edges.direction[i] > 0 {
            ab.push((i, r));
        } else if g.edges.direction[i] < 0 {
            ba.push((i, r));
        }
    }
    (unique, ab, ba)
}

/// `get_load_results` (`assignment_results.py:237-264`) for core `j`.
fn class_flows(c: &ClassState<'_>, j: usize) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let g = c.graph;
    let k = c.ncores;
    let (unique, ab_map, ba_map) = network_mapping(g);
    let link_flows: Vec<f64> = (0..g.num_links)
        .map(|i| c.results.link_loads[g.edges.supernet_id[i] as usize * k + j])
        .collect();
    let mut ab = vec![0.0; unique.len()];
    let mut ba = vec![0.0; unique.len()];
    for &(gi, ni) in &ab_map {
        ab[ni] = nan_to_num(link_flows[gi]);
    }
    for &(gi, ni) in &ba_map {
        ba[ni] = nan_to_num(link_flows[gi]);
    }
    let tot = ab
        .iter()
        .zip(&ba)
        .map(|(a, b)| nan_to_num(*a) + nan_to_num(*b))
        .collect();
    (ab, ba, tot)
}

/// `get_sl_results` (`assignment_results.py:266-296`) with the OD matrices.
///
/// Upstream maps each graph edge to its compact link with
/// `assign_link_loads` (`assignment_results.py:283`). For an edge outside the
/// compact graph (a removed dead end, whose compressed ID equals the compact
/// link count) it reads one row past the end of the loading array, which has
/// `compact_num_links` rows (`assignment_results.py:181-184`) and no bounds
/// check (`parallel_numpy.pyx:304-320`), so its value there is undefined.
/// Here such an edge gets 0: no path can use it, as its class flow says.
fn select_link_results(c: &ClassState<'_>) -> Vec<SelectLinkResult> {
    let Some(sl) = &c.sl else {
        return Vec::new();
    };
    let g = c.graph;
    let (unique, ab_map, ba_map) = network_mapping(g);
    sl.names
        .iter()
        .enumerate()
        .map(|(k, name)| {
            let ll = &sl.results.ll[k];
            let link_flows: Vec<f64> = (0..g.num_links)
                .map(|i| {
                    let cid = g.edges.compressed_id[i];
                    if cid >= 0 && (cid as usize) < ll.len() {
                        ll[cid as usize]
                    } else {
                        0.0
                    }
                })
                .collect();
            let mut ab = vec![f64::NAN; unique.len()];
            let mut ba = vec![f64::NAN; unique.len()];
            for &(gi, ni) in &ab_map {
                ab[ni] = link_flows[gi];
            }
            for &(gi, ni) in &ba_map {
                ba[ni] = link_flows[gi];
            }
            // np.nansum over the AB and BA columns.
            let nz = |x: f64| if x.is_nan() { 0.0 } else { x };
            let tot = ab
                .iter()
                .zip(&ba)
                .map(|(&a, &b)| 0.0 + nz(a) + nz(b))
                .collect();
            SelectLinkResult {
                name: name.clone(),
                od: sl.results.od[k].clone(),
                compact_loading: ll.clone(),
                flow_ab: ab,
                flow_ba: ba,
                flow_tot: tot,
            }
        })
        .collect()
}

/// The aggregate columns of `TrafficAssignment.results` (`traffic_assignment.py:653-755`).
fn link_results(la: &LinearApproximation<'_>, g0: &Graph) -> LinkResults {
    let (unique, ab_map, ba_map) = network_mapping(g0);
    let idx = &g0.edges.supernet_id;
    let n = g0.num_links;
    let tot_flow: Vec<f64> = (0..n).map(|i| la.fw_total_flow[idx[i] as usize]).collect();
    let voc: Vec<f64> = (0..n)
        .map(|i| tot_flow[i] / la.capacity[idx[i] as usize])
        .collect();
    let congested: Vec<f64> = (0..n).map(|i| la.congested_time[idx[i] as usize]).collect();
    let fftt: Vec<f64> = (0..n).map(|i| la.free_flow_tt[idx[i] as usize]).collect();
    let delay: Vec<f64> = (0..n)
        .map(|i| {
            if fftt[i] != 0.0 {
                congested[i] / fftt[i]
            } else {
                0.0
            }
        })
        .collect();

    let spread = |values: &[f64]| {
        let mut ab = vec![0.0; unique.len()];
        let mut ba = vec![0.0; unique.len()];
        for &(gi, ni) in &ab_map {
            ab[ni] = nan_to_num(values[gi]);
        }
        for &(gi, ni) in &ba_map {
            ba[ni] = nan_to_num(values[gi]);
        }
        (ab, ba)
    };
    let nanmax = |a: &[f64], b: &[f64]| {
        a.iter()
            .zip(b)
            .map(|(&x, &y)| if y > x { y } else { x })
            .collect::<Vec<f64>>()
    };
    let nansum = |a: &[f64], b: &[f64]| {
        a.iter()
            .zip(b)
            .map(|(&x, &y)| 0.0 + x + y)
            .collect::<Vec<f64>>()
    };

    let (ct_ab, ct_ba) = spread(&congested);
    let (df_ab, df_ba) = spread(&delay);
    let (voc_ab, voc_ba) = spread(&voc);
    let (pce_ab, pce_ba) = spread(&tot_flow);
    // traffic_assignment.py:670 and :697-706. Upstream indexes the preload,
    // which is in __supernet_id__ order, by graph row without reordering it
    // as it reorders the other arrays (:663-669), so on a network whose two
    // orders differ the columns sit on other links. This keeps that.
    let preload: Vec<f64> = match &la.preload {
        Some(p) => p.clone(),
        None => vec![f64::NAN; n],
    };
    let (preload_ab, preload_ba) = spread(&preload);
    LinkResults {
        link_id: unique,
        congested_time_max: nanmax(&ct_ab, &ct_ba),
        delay_factor_max: nanmax(&df_ab, &df_ba),
        voc_max: nanmax(&voc_ab, &voc_ba),
        pce_tot: nansum(&pce_ab, &pce_ba),
        congested_time_ab: ct_ab,
        congested_time_ba: ct_ba,
        delay_factor_ab: df_ab,
        delay_factor_ba: df_ba,
        voc_ab,
        voc_ba,
        pce_ab,
        pce_ba,
        preload_tot: nansum(&preload_ab, &preload_ba),
        preload_ab,
        preload_ba,
    }
}
