//! Route choice, ported from AequilibraE 1.7.2 `paths/route_choice.py` and
//! the Cython in `paths/cython/route_choice_set.pyx`,
//! `route_choice_set_results.pyx`, and `route_choice_link_loading_results.pyx`:
//! choice set generation by link penalisation and by breadth-first search
//! with link elimination (BFS-LE, Rieser-Schüssler, Balmer, and Axhausen,
//! "Route Choice Sets for Very High-Resolution Data",
//! <https://doi.org/10.1080/18128602.2012.671383>), path-size logit
//! probabilities, and link loading.
//!
//! Select-link sets inside route choice (`RouteChoice.set_select_links`,
//! `route_choice.py:514-599`, and `sl_link_load_single_route_set`,
//! `route_choice_link_loading_results.pyx:374-487`) are run by
//! [`route_choice_select_links`].
//!
//! **Not ported:** A* (upstream switches it off, `route_choice_set.pyx:103`
//! and `:254`), assignment from saved path files (`assign_from_df`), float32
//! demand columns, and the Parquet writer.
//!
//! **Order and determinism.** Upstream keeps each OD pair's routes in a
//! `std::unordered_set` and emits them in that hash table's iteration order
//! (`route_choice_set_results.pyx:181-192`), which depends on the C++
//! library and on hash functions published under CC BY-SA, which this
//! project does not copy (`route_choice_types.pxd:54-79`). This port keeps
//! routes in the order it finds them. Which routes are found does not depend
//! on that order: duplicates are detected by content. The order changes only
//! the order of two sums (the logit denominator and the link loads), so
//! probabilities and loads can differ from upstream's in the last bits.
//! One thread, fixed order: the same inputs give the same bits.
//!
//! **The BFS-LE queue shuffle.** When the route set could fill at a depth,
//! upstream shuffles the queue with `std::minstd_rand` seeded per OD pair and
//! `std::shuffle` (`route_choice_set.pyx:621` and `:636-638`). `std::shuffle`'s
//! algorithm is left to each C++ library, so upstream's choice sets with
//! `max_routes` set depend on the platform it was built on. This port
//! reproduces Microsoft's C++ library ([`StlShuffle`]), which the Windows
//! builds of AequilibraE use; `minstd_rand` itself is fixed by the C++
//! standard. Runs limited by `max_depth` alone never shuffle.
//!
//! The two shuffle variants are ported from Microsoft's STL (`stl/inc/algorithm`,
//! `_Random_shuffle1`, `_Rng_from_urng`, and `_Rng_from_urng_v2`), distributed with
//! this notice: "Copyright (c) Microsoft Corporation. SPDX-License-Identifier:
//! Apache-2.0 WITH LLVM-exception".

use std::collections::BTreeSet;
use std::fmt;

use crate::assignment::{nan_to_num, network_mapping};
use crate::graph::{Graph, GraphError};
use crate::paths::{blocking_centroid_flows, path_finding};

/// How choice sets are generated (`RouteChoice.all_algorithms`, `route_choice.py:27`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChoiceSetMethod {
    /// Breadth-first search with link elimination (`"bfsle"`).
    Bfsle,
    /// Link penalisation (`"lp"`, `"link-penalisation"`).
    LinkPenalisation,
}

/// The `std::shuffle` whose results BFS-LE reproduces when it shuffles its
/// queue. Both are Microsoft's: [`StlShuffle::MsvcRejection`] is
/// `_Rng_from_urng` (before STL pull request 5735, 2025-09-25), and
/// [`StlShuffle::MsvcLemire`] is `_Rng_from_urng_v2`, Lemire's method, after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StlShuffle {
    MsvcRejection,
    MsvcLemire,
}

/// Settings for a route choice run (`RouteChoice.default_parameters`,
/// `route_choice.py:29-42`).
#[derive(Clone, Debug, PartialEq)]
pub struct RouteChoiceSpec {
    pub method: ChoiceSetMethod,
    /// Graph field used as link cost.
    pub cost_field: String,
    /// Largest route set per OD pair; 0 for no limit.
    pub max_routes: u32,
    /// Depth limit for BFS-LE, iteration limit for link penalisation; 0 for none.
    pub max_depth: u32,
    /// Duplicate routes allowed before an OD pair stops.
    pub max_misses: u32,
    /// Seed of the BFS-LE queue shuffle.
    pub seed: u32,
    /// Link penalty factor (1.0 turns penalisation off in BFS-LE).
    pub penalty: f64,
    /// Path-size logit exponent on the path overlap.
    pub beta: f64,
    /// Routes whose binary logit against the cheapest falls below this are
    /// left out of the logit (`route_choice.py:126-137`).
    pub cutoff_prob: f64,
    /// The `std::shuffle` to reproduce.
    pub shuffle: StlShuffle,
}

impl RouteChoiceSpec {
    /// Upstream's defaults for the method: penalty 1.01 for link
    /// penalisation and 1.0 for BFS-LE, 100 misses, seed 0, beta 1, cut-off 0.
    /// One of `max_routes` and `max_depth` must then be set.
    pub fn new(method: ChoiceSetMethod) -> Self {
        RouteChoiceSpec {
            method,
            cost_field: "free_flow_time".into(),
            max_routes: 0,
            max_depth: 0,
            max_misses: 100,
            seed: 0,
            penalty: match method {
                ChoiceSetMethod::Bfsle => 1.0,
                ChoiceSetMethod::LinkPenalisation => 1.01,
            },
            beta: 1.0,
            cutoff_prob: 0.0,
            shuffle: StlShuffle::MsvcLemire,
        }
    }
}

/// Errors from setting up a route choice run (`route_choice_set.pyx:209-225`).
#[derive(Clone, Debug, PartialEq)]
pub enum RouteChoiceError {
    Graph(GraphError),
    InvalidSettings(String),
    /// An origin or destination is not in the compact graph.
    UnknownNode(i64),
}

impl fmt::Display for RouteChoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RouteChoiceError::Graph(e) => write!(f, "{e}"),
            RouteChoiceError::InvalidSettings(m) => write!(f, "{m}"),
            RouteChoiceError::UnknownNode(n) => {
                write!(f, "Node {n} is not present within the compact graph")
            }
        }
    }
}

impl std::error::Error for RouteChoiceError {}

impl From<GraphError> for RouteChoiceError {
    fn from(e: GraphError) -> Self {
        RouteChoiceError::Graph(e)
    }
}

/// One route of a choice set.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    /// Compact link IDs, origin to destination.
    pub compact_links: Vec<i64>,
    /// Network link IDs, signed by direction (`link_id x direction`), as
    /// upstream's `route set` column (`route_choice_set_results.pyx:557-563`).
    pub links: Vec<i64>,
    /// Sum of link costs. Filled only when probabilities are computed.
    pub cost: f64,
    /// Kept in the path-size logit.
    pub mask: bool,
    pub path_overlap: f64,
    pub probability: f64,
}

/// The choice set of one OD pair, routes in the order found.
#[derive(Clone, Debug, PartialEq)]
pub struct OdRoutes {
    pub origin: i64,
    pub destination: i64,
    pub demand: f64,
    pub routes: Vec<Route>,
}

/// Link loads in network form, one entry per link ID in ascending order
/// (`RouteChoice.get_load_results`, `route_choice.py:470-512`).
#[derive(Clone, Debug, PartialEq)]
pub struct RouteLoads {
    pub link_id: Vec<i64>,
    pub ab: Vec<f64>,
    pub ba: Vec<f64>,
    pub tot: Vec<f64>,
    /// Loads by compact link, before mapping.
    pub compact: Vec<f64>,
}

/// A select-link set for route choice (`RouteChoice.set_select_links`,
/// `route_choice.py:514-599`): a route satisfies the set when it uses every
/// link of at least one of the AND sets, in any order.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteSelectLinkSet {
    pub name: String,
    /// The AND sets, OR'd together. Each entry is `(link_id, direction)`;
    /// direction 0 adds both directions of the link to that AND set, as
    /// upstream's query does (`route_choice.py:568-571`).
    pub and_sets: Vec<Vec<(i64, i8)>>,
}

/// Results of one select-link set.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteSelectLinkResult {
    pub name: String,
    /// The set's OD matrix as upstream's COO builds it
    /// (`route_choice_link_loading_results.pyx:466`): one entry per route that
    /// satisfies the set and carries load, `(origin index, destination index,
    /// load)` in compact node indices, in the order appended.
    pub od: Vec<(usize, usize, f64)>,
    /// Link loads of the routes that satisfy the set, when link loading was
    /// asked for (`sl_link_loading`).
    pub loads: Option<RouteLoads>,
}

impl RouteSelectLinkResult {
    /// The OD matrix with duplicate entries summed, sorted by origin then
    /// destination index, as `scipy.sparse.coo_matrix.todok` leaves it:
    /// a stable sort, then each run of equal keys summed in append order.
    pub fn od_summed(&self) -> Vec<((usize, usize), f64)> {
        sum_coo(&self.od)
    }
}

/// Sum a COO entry list as scipy's `sum_duplicates` does: stable sort by
/// (row, column), then add each run of equal keys left to right.
pub(crate) fn sum_coo(entries: &[(usize, usize, f64)]) -> Vec<((usize, usize), f64)> {
    let mut sorted: Vec<(usize, usize, f64)> = entries.to_vec();
    sorted.sort_by_key(|&(o, d, _)| (o, d));
    let mut out: Vec<((usize, usize), f64)> = Vec::new();
    for (o, d, v) in sorted {
        match out.last_mut() {
            Some((k, acc)) if *k == (o, d) => *acc += v,
            _ => out.push(((o, d), v)),
        }
    }
    out
}

/// Everything a route choice run returns.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteChoiceResults {
    /// One entry per OD pair given, in that order.
    pub ods: Vec<OdRoutes>,
    /// Present when probabilities and loads were asked for.
    pub loads: Option<RouteLoads>,
    /// OD pairs with a zero-cost route, whose whole set is masked out.
    pub zero_cost_ods: Vec<(i64, i64)>,
    /// OD pairs with no route (`route_choice_set.pyx:364-369`).
    pub unreachable_ods: Vec<(i64, i64)>,
    /// One entry per select-link set given to [`route_choice_select_links`],
    /// in that order; empty from [`route_choice`].
    pub select_links: Vec<RouteSelectLinkResult>,
}

/// `std::minstd_rand`: `x <- 48271 x mod (2^31 - 1)`, as the C++ standard
/// defines `linear_congruential_engine<uint_fast32_t, 48271, 0, 2147483647>`.
#[derive(Clone, Debug)]
pub struct MinstdRand {
    state: u64,
}

impl MinstdRand {
    const M: u64 = 2_147_483_647;
    pub const MIN: u64 = 1;
    pub const MAX: u64 = Self::M - 1;

    /// `seed(s)`: the state is `s mod m`, or 1 when that is 0.
    pub fn new(seed: u32) -> Self {
        let s = u64::from(seed) % Self::M;
        MinstdRand {
            state: if s == 0 { 1 } else { s },
        }
    }

    pub fn next_u32(&mut self) -> u32 {
        self.state = (48_271 * self.state) % Self::M;
        self.state as u32
    }
}

/// Random bits per draw from `minstd_rand` in Microsoft's adaptors: the
/// widest all-ones mask not above `max - min = 2^31 - 3` is `2^30 - 1`.
const MS_BITS: u32 = 30;
const MS_BMASK: u64 = (1 << MS_BITS) - 1;

/// `_Get_bits`: draw until `value - min` fits in 30 bits.
fn ms_get_bits(rng: &mut MinstdRand) -> u64 {
    loop {
        let v = u64::from(rng.next_u32()) - MinstdRand::MIN;
        if v <= MS_BMASK {
            return v;
        }
    }
}

/// `_Rng_from_urng::operator()` (Microsoft STL `algorithm`, before PR 5735):
/// a value in `[0, index)` by rejection. `_Udiff` is 64-bit here.
fn ms_rejection_index(rng: &mut MinstdRand, index: u64) -> u64 {
    loop {
        let (mut ret, mut mask) = (0u64, 0u64);
        while mask < index - 1 {
            ret <<= MS_BITS - 1;
            ret <<= 1;
            ret |= ms_get_bits(rng);
            mask <<= MS_BITS - 1;
            mask <<= 1;
            mask |= MS_BMASK;
        }
        if ret / index < mask / index || mask % index == index - 1 {
            return ret % index;
        }
    }
}

/// `_Rng_from_urng_v2::operator()` (Microsoft STL `algorithm`, PR 5735):
/// Lemire's multiply-and-shift with a 128-bit product.
fn ms_lemire_index(rng: &mut MinstdRand, index: u64) -> u64 {
    let mut mask = MS_BMASK;
    let mut niter = 1u32;
    while mask < index - 1 {
        mask <<= MS_BITS;
        mask |= MS_BMASK;
        niter += 1;
    }
    let product = |rng: &mut MinstdRand| -> u128 {
        let mut ret = ms_get_bits(rng);
        for _ in 1..niter {
            ret <<= MS_BITS;
            ret |= ms_get_bits(rng);
        }
        u128::from(ret) * u128::from(index)
    };
    let mut p = product(rng);
    let mut rem = (p as u64) & mask;
    if rem < index {
        let threshold = (mask - index + 1) % index;
        while rem < threshold {
            p = product(rng);
            rem = (p as u64) & mask;
        }
    }
    (p >> mask.count_ones()) as u64
}

/// `std::shuffle` as Microsoft's `_Random_shuffle1` runs it: for each
/// position from the second on, swap it with a position drawn from
/// `[0, position]`.
pub fn msvc_shuffle<T>(v: &mut [T], rng: &mut MinstdRand, kind: StlShuffle) {
    for target in 1..v.len() {
        let index = target as u64 + 1;
        let off = match kind {
            StlShuffle::MsvcRejection => ms_rejection_index(rng, index),
            StlShuffle::MsvcLemire => ms_lemire_index(rng, index),
        } as usize;
        if off != target {
            v.swap(target, off);
        }
    }
}

/// A route set: routes in the order found, and their contents for the
/// duplicate test (`RouteSet_t`, compared by value).
#[derive(Default)]
struct RouteSet {
    routes: Vec<Vec<i64>>,
    seen: BTreeSet<Vec<i64>>,
}

impl RouteSet {
    fn insert(&mut self, r: Vec<i64>) -> bool {
        if self.seen.insert(r.clone()) {
            self.routes.push(r);
            true
        } else {
            false
        }
    }

    fn len(&self) -> usize {
        self.routes.len()
    }
}

/// Per-run buffers (upstream's per-thread matrices).
struct Search<'g> {
    g: &'g Graph,
    cost: Vec<f64>,
    thread_cost: Vec<f64>,
    pred: Vec<i64>,
    conn: Vec<i64>,
    reached: Vec<i64>,
    destinations: Vec<bool>,
    b_nodes: Vec<i64>,
}

impl Search<'_> {
    /// `path_find` with Dijkstra and one destination (`route_choice_set.pyx:550-564`).
    fn path_find(&mut self, origin: usize, dest: usize) {
        self.destinations[dest] = true;
        path_finding(
            origin,
            &mut self.destinations,
            1,
            &self.thread_cost,
            &self.b_nodes,
            &self.g.compact.fs,
            &mut self.pred,
            &self.g.compact.id,
            &mut self.conn,
            &mut self.reached,
        );
        self.destinations[dest] = false;
    }

    /// Walk the predecessors back from the destination (`route_choice_set.pyx:681-685`).
    fn walk(&self, origin: usize, dest: usize) -> Vec<i64> {
        let mut v = Vec::new();
        let mut p = dest;
        while p != origin {
            v.push(self.conn[p]);
            p = self.pred[p] as usize;
        }
        v
    }

    /// `bfsle` (`route_choice_set.pyx:570-747`).
    fn bfsle(&mut self, spec: &RouteChoiceSpec, origin: usize, dest: usize) -> RouteSet {
        let max_routes = if spec.max_routes == 0 {
            usize::MAX
        } else {
            spec.max_routes as usize
        };
        let max_depth = if spec.max_depth == 0 {
            u32::MAX
        } else {
            spec.max_depth
        };
        let mut route_set = RouteSet::default();
        let mut removed: BTreeSet<BTreeSet<i64>> = BTreeSet::new();
        let mut queue: Vec<BTreeSet<i64>> = vec![BTreeSet::new()];
        let mut next_queue: Vec<BTreeSet<i64>> = Vec::new();
        let mut rng = MinstdRand::new(spec.seed);
        let mut miss_count: u32 = 0;
        let lp = spec.penalty != 1.0;
        let mut penalised = self.cost.clone();
        let mut next_penalised = self.cost.clone();
        // :615, never reset: once the set is full, the rest of every queue is skipped.
        let mut free_remaining = false;

        for _depth in 0..max_depth {
            if miss_count > spec.max_misses || route_set.len() >= max_routes || queue.is_empty() {
                break;
            }
            // :637-638: shuffle when this depth could fill the route set.
            if queue.len().saturating_add(route_set.len()) >= max_routes {
                msvc_shuffle(&mut queue, &mut rng, spec.shuffle);
            }
            next_queue.clear();
            for banned in &queue {
                if free_remaining {
                    continue;
                }
                // :646-655
                if lp {
                    self.thread_cost.copy_from_slice(&penalised);
                } else {
                    self.thread_cost.copy_from_slice(&self.cost);
                }
                for &c in banned {
                    self.thread_cost[c as usize] = f64::INFINITY;
                }
                self.path_find(origin, dest);
                // :670-674: mark this set of banned links as seen.
                removed.insert(banned.clone());
                if self.pred[dest] >= 0 {
                    let mut vec = self.walk(origin, dest);
                    if lp {
                        // :687-692: penalise for the next depth.
                        for &c in &vec {
                            // penalty * cost upstream; IEEE products commute.
                            next_penalised[c as usize] *= spec.penalty;
                        }
                    }
                    vec.reverse();
                    // :696-710
                    for &c in &vec {
                        let mut new_banned = banned.clone();
                        new_banned.insert(c);
                        if !removed.contains(&new_banned) {
                            next_queue.push(new_banned);
                        }
                    }
                    // :713-716
                    if !route_set.insert(vec) {
                        miss_count += 1;
                    }
                    if miss_count > spec.max_misses || route_set.len() >= max_routes {
                        free_remaining = true;
                        continue;
                    }
                }
            }
            std::mem::swap(&mut queue, &mut next_queue);
            if lp {
                penalised.copy_from_slice(&next_penalised);
            }
        }
        route_set
    }

    /// `link_penalisation` (`route_choice_set.pyx:753-822`).
    fn link_penalisation(
        &mut self,
        spec: &RouteChoiceSpec,
        origin: usize,
        dest: usize,
    ) -> RouteSet {
        let max_routes = if spec.max_routes == 0 {
            usize::MAX
        } else {
            spec.max_routes as usize
        };
        let max_depth = if spec.max_depth == 0 {
            u32::MAX
        } else {
            spec.max_depth
        };
        let mut route_set = RouteSet::default();
        let mut miss_count: u32 = 0;
        self.thread_cost.copy_from_slice(&self.cost);
        for _depth in 0..max_depth {
            if route_set.len() >= max_routes {
                break;
            }
            self.path_find(origin, dest);
            if self.pred[dest] < 0 {
                break;
            }
            let mut vec = self.walk(origin, dest);
            // :808-809, before the path is reversed.
            for &c in &vec {
                // penalty * cost upstream; IEEE products commute.
                self.thread_cost[c as usize] *= spec.penalty;
            }
            vec.reverse();
            if !route_set.insert(vec) {
                miss_count += 1;
            }
            if miss_count > spec.max_misses {
                break;
            }
        }
        route_set
    }
}

/// `inverse_binary_logit` (`route_choice_set_results.pyx:575-582`).
fn inverse_binary_logit(prob: f64, beta0: f64, beta1: f64) -> f64 {
    if prob == 1.0 {
        f64::INFINITY
    } else if prob == 0.0 {
        f64::NEG_INFINITY
    } else {
        (tm_core::math::ln(prob / (1.0 - prob)) - beta0) / beta1
    }
}

/// `compute_result` (`route_choice_set_results.pyx:218-264`) and the
/// functions it calls, for one OD pair. Returns whether a zero-cost route was found.
fn compute_result(routes: &mut [Route], cost_view: &[f64], cutoff: f64, beta: f64) -> bool {
    let n = routes.len();
    // compute_cost (:270-292): sum in route order.
    let mut found_zero_cost = false;
    for r in routes.iter_mut() {
        let mut c = 0.0;
        for &l in &r.compact_links {
            c += cost_view[l as usize];
        }
        r.cost = c;
        if c == 0.0 {
            found_zero_cost = true;
        }
    }
    // compute_mask (:298-336): the first minimum, as std::min_element.
    let mut min: Option<usize> = None;
    for (i, r) in routes.iter().enumerate() {
        if min.is_none_or(|m| r.cost < routes[m].cost) {
            min = Some(i);
        }
    }
    let cutoff_cost = match min {
        None => f64::INFINITY,
        Some(m) => routes[m].cost + inverse_binary_logit(cutoff, 0.0, 1.0),
    };
    let mut zero = false;
    for r in routes.iter_mut() {
        r.mask = false;
    }
    for i in 0..n {
        if routes[i].cost == 0.0 {
            zero = true;
            break;
        } else if routes[i].cost <= cutoff_cost {
            routes[i].mask = true;
        }
    }
    if zero {
        for r in routes.iter_mut() {
            r.mask = false;
        }
    } else if let Some(m) = min {
        routes[m].mask = true;
    }
    // compute_frequency (:342-391): the sorted union of masked routes' links.
    let mut union: Vec<i64> = Vec::new();
    for r in routes.iter().filter(|r| r.mask) {
        union.extend_from_slice(&r.compact_links);
    }
    union.sort_unstable();
    let (mut keys, mut counts): (Vec<i64>, Vec<i64>) = (Vec::new(), Vec::new());
    let mut k = 0;
    while k < union.len() {
        let link = union[k];
        let mut count = 0;
        while k < union.len() && union[k] == link {
            count += 1;
            k += 1;
        }
        keys.push(link);
        counts.push(count);
    }
    // compute_path_overlap (:397-442).
    for r in routes.iter_mut() {
        r.path_overlap = 0.0;
        if !r.mask {
            continue;
        }
        let mut po = 0.0;
        for &l in &r.compact_links {
            let Ok(pos) = keys.binary_search(&l) else {
                continue;
            };
            po += cost_view[l as usize] / counts[pos] as f64;
        }
        r.path_overlap = po / r.cost;
    }
    // compute_prob (:448-475): sum over masked routes in route order.
    let probs: Vec<f64> = (0..n)
        .map(|i| {
            if !routes[i].mask {
                return 0.0;
            }
            let mut inv = 0.0;
            for j in 0..n {
                if !routes[j].mask {
                    continue;
                }
                inv += tm_core::math::pow(routes[j].path_overlap / routes[i].path_overlap, beta)
                    * tm_core::math::exp(routes[i].cost - routes[j].cost);
            }
            1.0 / inv
        })
        .collect();
    for (r, p) in routes.iter_mut().zip(probs) {
        r.probability = p;
    }
    found_zero_cost
}

/// Network link IDs (`link_id x direction`) of each compact link, in travel
/// order (`create_compressed_link_network_mapping`, `graph_building.pyx:411-501`).
fn compact_to_network(g: &Graph) -> Vec<Vec<i64>> {
    let n = g.compact.num_links;
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in 0..g.num_links {
        let c = g.edges.compressed_id[i];
        // :442: links removed from the compact graph are skipped.
        if c >= 0 && (c as usize) < n {
            edges[c as usize].push(i);
        }
    }
    edges
        .iter()
        .map(|rows| {
            let signed = |i: usize| g.edges.link_id[i] * i64::from(g.edges.direction[i]);
            if rows.len() <= 1 {
                return rows.iter().map(|&i| signed(i)).collect();
            }
            // :480-495: start at the edge whose A node no edge ends at, then follow.
            let start = rows
                .iter()
                .copied()
                .find(|&i| !rows.iter().any(|&j| g.edges.b_node[j] == g.edges.a_node[i]))
                .expect("a chain of compressed edges has a first edge");
            let mut out = vec![signed(start)];
            let mut x = g.edges.b_node[start];
            while let Some(&next) = rows.iter().find(|&&j| g.edges.a_node[j] == x) {
                out.push(signed(next));
                x = g.edges.b_node[next];
                if out.len() > rows.len() {
                    break;
                }
            }
            out
        })
        .collect()
}

/// A select-link set as compressed link IDs: AND sets, OR'd together.
pub(crate) type CompiledSet = Vec<BTreeSet<i64>>;

/// `RouteChoice.set_select_links` (`route_choice.py:514-599`): each
/// `(link_id, direction)` becomes the compressed IDs of its graph edges.
/// Duplicate compressed IDs within an AND set are kept once, and duplicate
/// AND sets once (upstream builds frozensets).
pub(crate) fn compile_select_links(
    g: &Graph,
    sets: &[RouteSelectLinkSet],
) -> Result<Vec<CompiledSet>, RouteChoiceError> {
    // :554 max_id = compact_graph.id.max() + 1, the compressed ID of edges
    // outside the compact graph.
    let max_id = g.compact.id.iter().copied().max().map_or(0, |m| m + 1);
    let mut out = Vec::with_capacity(sets.len());
    for set in sets {
        let mut or_set: CompiledSet = Vec::new();
        for and_links in &set.and_sets {
            let mut and_set = BTreeSet::new();
            for &(link, dir) in and_links {
                // :567-575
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
                    return Err(RouteChoiceError::InvalidSettings(format!(
                        "link_id or direction ({link}, {dir}) is not present within graph."
                    )));
                }
                for i in rows {
                    let comp_id = g.edges.compressed_id[i];
                    // :579-583
                    if comp_id == max_id {
                        return Err(RouteChoiceError::InvalidSettings(format!(
                            "link ID {link} and direction {dir} is not present in compressed graph. It may have been removed during dead-end removal."
                        )));
                    }
                    // :584-590: a second link on the same compressed link is dropped with a warning.
                    and_set.insert(comp_id);
                }
            }
            if !or_set.contains(&and_set) {
                or_set.push(and_set);
            }
        }
        out.push(or_set);
    }
    Ok(out)
}

/// `is_in_select_link_set` (`route_choice_link_loading_results.pyx:374-405`):
/// count each AND set down as the route's links are found in it. Like
/// upstream, a link used twice by a route is counted twice.
pub(crate) fn is_in_select_link_set(route: &[i64], set: &CompiledSet) -> bool {
    for and_set in set {
        let mut count = and_set.len();
        for l in route {
            if and_set.contains(l) {
                // pre_dec on a size_t
                count = count.wrapping_sub(1);
                if count == 0 {
                    return true;
                }
            }
        }
    }
    false
}

/// Run route choice for OD pairs `(origin, destination, demand)` given by
/// node ID (`RouteChoiceSet.batched`, `route_choice_set.pyx:159-404`, on one
/// core). With `assign`, path-size logit probabilities and link loads are
/// computed too (`path_size_logit=True`). An OD pair whose origin equals its
/// destination gets no routes, as upstream skips it.
pub fn route_choice(
    graph: &Graph,
    spec: &RouteChoiceSpec,
    demand: &[(i64, i64, f64)],
    assign: bool,
) -> Result<RouteChoiceResults, RouteChoiceError> {
    run(graph, spec, demand, assign, &[], false)
}

/// Route choice with select-link sets (`RouteChoice.set_select_links`
/// followed by `execute(perform_assignment=True)`). Probabilities and link
/// loads are always computed, because upstream fills the select-link results
/// only then (`route_choice_set.pyx:352-361`). With `link_loading`, each set
/// also gets the link loads of its routes; without it, only its OD matrix
/// (`set_select_links(..., link_loading=False)`).
pub fn route_choice_select_links(
    graph: &Graph,
    spec: &RouteChoiceSpec,
    demand: &[(i64, i64, f64)],
    sets: &[RouteSelectLinkSet],
    link_loading: bool,
) -> Result<RouteChoiceResults, RouteChoiceError> {
    run(graph, spec, demand, true, sets, link_loading)
}

fn run(
    graph: &Graph,
    spec: &RouteChoiceSpec,
    demand: &[(i64, i64, f64)],
    assign: bool,
    sets: &[RouteSelectLinkSet],
    link_loading: bool,
) -> Result<RouteChoiceResults, RouteChoiceError> {
    // :209-225
    if spec.max_routes == 0 && spec.max_depth == 0 {
        return Err(RouteChoiceError::InvalidSettings(
            "Either `max_routes` or `max_depth` must be > 0".into(),
        ));
    }
    if assign && spec.beta < 0.0 {
        return Err(RouteChoiceError::InvalidSettings(
            "`beta` must be >= 0 for path sized logit model".into(),
        ));
    }
    if assign && !(0.0..=1.0).contains(&spec.cutoff_prob) {
        return Err(RouteChoiceError::InvalidSettings(
            "`cutoff_prob` must be 0 <= `cutoff_prob` <= 1 for path sized logit model".into(),
        ));
    }
    let g = graph;
    let index_of = |node: i64| -> Result<usize, RouteChoiceError> {
        let k = usize::try_from(node).map_err(|_| RouteChoiceError::UnknownNode(node))?;
        match g.compact.nodes_to_indices.get(k) {
            Some(&v) if v >= 0 => Ok(v as usize),
            _ => Err(RouteChoiceError::UnknownNode(node)),
        }
    };
    for &(o, d, _) in demand {
        index_of(o)?;
        index_of(d)?;
    }
    // :236: [0, 1] rescaled to [0.5, 1].
    let scaled_cutoff = (1.0 - spec.cutoff_prob) * 0.5 + 0.5;
    let cost = g.compact_field(&spec.cost_field)?;
    let nodes = g.compact.num_nodes;
    let mut s = Search {
        g,
        thread_cost: cost.clone(),
        cost,
        pred: vec![-1; nodes + 1],
        conn: vec![-1; nodes + 1],
        reached: vec![-1; nodes + 1],
        destinations: vec![false; nodes + 1],
        b_nodes: g.compact.b_node.clone(),
    };
    let to_network = compact_to_network(g);
    let compiled = compile_select_links(g, sets)?;
    let mut out = RouteChoiceResults {
        ods: Vec::with_capacity(demand.len()),
        loads: None,
        zero_cost_ods: Vec::new(),
        unreachable_ods: Vec::new(),
        select_links: Vec::new(),
    };
    let mut compact_loads = vec![0.0; g.compact.num_links];
    let mut sl_od: Vec<Vec<(usize, usize, f64)>> = vec![Vec::new(); compiled.len()];
    let mut sl_loads: Vec<Vec<f64>> = if link_loading {
        vec![vec![0.0; g.compact.num_links]; compiled.len()]
    } else {
        Vec::new()
    };
    for &(o, d, q) in demand {
        let (oi, di) = (index_of(o)?, index_of(d)?);
        let mut od = OdRoutes {
            origin: o,
            destination: d,
            demand: q,
            routes: Vec::new(),
        };
        if oi == di {
            out.ods.push(od);
            continue;
        }
        if g.block_centroid_flows {
            blocking_centroid_flows(
                0,
                oi,
                g.num_zones,
                &g.compact.fs,
                &mut s.b_nodes,
                &g.compact.b_node,
            );
        }
        let set = match spec.method {
            ChoiceSetMethod::Bfsle => s.bfsle(spec, oi, di),
            ChoiceSetMethod::LinkPenalisation => s.link_penalisation(spec, oi, di),
        };
        od.routes = set
            .routes
            .into_iter()
            .map(|r| Route {
                links: r
                    .iter()
                    .flat_map(|&c| to_network[c as usize].iter().copied())
                    .collect(),
                compact_links: r,
                cost: 0.0,
                mask: true,
                path_overlap: 0.0,
                probability: 0.0,
            })
            .collect();
        let mut zero = false;
        if assign {
            zero = compute_result(&mut od.routes, &s.cost, scaled_cutoff, spec.beta);
            // link_load_single_route_set (route_choice_link_loading_results.pyx:222-237)
            for r in &od.routes {
                let load = r.probability * q;
                if load == 0.0 {
                    continue;
                }
                for &l in &r.compact_links {
                    compact_loads[l as usize] += load;
                }
            }
            // sl_link_load_single_route_set
            // (route_choice_link_loading_results.pyx:411-487): for each set,
            // each route that satisfies it and carries load.
            for (k, set) in compiled.iter().enumerate() {
                for r in &od.routes {
                    if !is_in_select_link_set(&r.compact_links, set) {
                        continue;
                    }
                    let load = r.probability * q;
                    if load == 0.0 {
                        continue;
                    }
                    sl_od[k].push((oi, di, load));
                    if link_loading {
                        for &l in &r.compact_links {
                            sl_loads[k][l as usize] += load;
                        }
                    }
                }
            }
        }
        if od.routes.is_empty() {
            out.unreachable_ods.push((o, d));
        }
        if zero {
            out.zero_cost_ods.push((o, d));
        }
        if g.block_centroid_flows {
            blocking_centroid_flows(
                1,
                oi,
                g.num_zones,
                &g.compact.fs,
                &mut s.b_nodes,
                &g.compact.b_node,
            );
        }
        out.ods.push(od);
    }
    if assign {
        out.loads = Some(network_loads(g, compact_loads));
        let mut loads_iter = sl_loads.into_iter();
        out.select_links = sets
            .iter()
            .zip(sl_od)
            .map(|(set, od)| RouteSelectLinkResult {
                name: set.name.clone(),
                od,
                loads: if link_loading {
                    loads_iter.next().map(|l| network_loads(g, l))
                } else {
                    None
                },
            })
            .collect();
    }
    Ok(out)
}

/// `apply_generic_link_loading` (`route_choice_link_loading_results.pyx:313-372`)
/// then `__link_loads_to_df` (`route_choice.py:496-512`).
fn network_loads(g: &Graph, compact: Vec<f64>) -> RouteLoads {
    // :331-342: one trailing 0 so edges outside the compact graph read 0.
    let edge: Vec<f64> = (0..g.num_links)
        .map(|i| {
            let c = g.edges.compressed_id[i];
            if c >= 0 && (c as usize) < compact.len() {
                compact[c as usize]
            } else {
                0.0
            }
        })
        .collect();
    let (unique, ab_map, ba_map) = network_mapping(g);
    let mut ab = vec![0.0; unique.len()];
    let mut ba = vec![0.0; unique.len()];
    for &(gi, ni) in &ab_map {
        ab[ni] = nan_to_num(edge[gi]);
    }
    for &(gi, ni) in &ba_map {
        ba[ni] = nan_to_num(edge[gi]);
    }
    let tot = ab.iter().zip(&ba).map(|(a, b)| a + b).collect();
    RouteLoads {
        link_id: unique,
        ab,
        ba,
        tot,
        compact,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The C++ standard's check value: the 10,000th draw of a
    /// default-seeded `minstd_rand` is 399268537 ([rand.predef]).
    #[test]
    fn minstd_rand_matches_the_standard() {
        let mut r = MinstdRand::new(1);
        let mut x = 0;
        for _ in 0..10_000 {
            x = r.next_u32();
        }
        assert_eq!(x, 399_268_537);
        // Seed 0 behaves as seed 1.
        let (mut a, mut b) = (MinstdRand::new(0), MinstdRand::new(1));
        assert_eq!(a.next_u32(), b.next_u32());
    }

    #[test]
    fn shuffles_are_permutations() {
        for kind in [StlShuffle::MsvcRejection, StlShuffle::MsvcLemire] {
            let mut v: Vec<usize> = (0..50).collect();
            msvc_shuffle(&mut v, &mut MinstdRand::new(7), kind);
            let mut w = v.clone();
            w.sort_unstable();
            assert_eq!(w, (0..50).collect::<Vec<_>>());
            assert_ne!(v, (0..50).collect::<Vec<_>>());
        }
    }
}
