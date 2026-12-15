//! Optional assignment path capture and portable storage.
//!
//! Ported path-table rules: Copyright (c) 2014-, AequilibraE Developers.
//! MIT License (with added clause), as retained in
//! `licenses/AequilibraE-MIT-with-clause.txt` and THIRD-PARTY-NOTICES.md.
//!
//! AequilibraE 1.7.2 `paths/cython/path_file_saving.pyx:11-54` writes
//! **compact connector IDs**, in reverse path order, and cumulative exclusive
//! end offsets for every centroid destination. These are not network link IDs
//! or unique route IDs. `assignment_paths.py:108-124` reverses each slice when
//! retrieving it. Empty slices conflate self, unreachable, and unscanned nodes.
//! Origins skipped by the assignment have no table, even with positive demand
//! if their forward star is empty. Capture uses the actual assignment trees;
//! it does not reroute or disable early exit.
//! Wholly empty computed trees are listed in [`PathIteration::empty_origins`]:
//! the pinned upstream writer raises an unraisable empty-buffer error and
//! creates no file for them. Retrieval therefore returns `None` for them.
//!
//! [`AssignmentPaths::write`] and [`AssignmentPaths::read`] use the native
//! **TMAPATH1** format described below. This is not Feather or Parquet file
//! interchange. No Python or additional shipping dependency is required.
//!
//! ## TMAPATH1 format
//!
//! Eight magic bytes `TMAPATH1`, followed by algorithm name and class vector.
//! All lengths and indices are unsigned 64-bit little-endian; IDs are signed
//! 64-bit little-endian; floats are IEEE-754 binary64 bits, little-endian.
//! Strings are byte-length-prefixed UTF-8. Vectors are element-count-prefixed.
//! Options have a one-byte tag (0 absent, 1 present). Struct fields follow
//! their declaration order below. Edge directions are signed 64-bit integers.
//! `FixedCost` is field string, multiplier float, value-of-time float.
//! The reader rejects unknown versions, invalid indices, duplicate keys,
//! truncated arrays, excessive counts relative to remaining bytes and trailing
//! bytes. There is no checksum, compression or crash-resume protocol.

use std::io::{self, Read, Write};
use std::path::Path;

use crate::{Algorithm, FixedCost, Graph, MultiCoreClass};

/// Exact upstream two-table representation for one compact origin index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginPathTable {
    pub origin_index: usize,
    /// Concatenated reverse-order compact connector IDs (`data` column).
    pub data: Vec<i64>,
    /// Cumulative exclusive ends (`data` column of the index table).
    pub index: Vec<i64>,
}

impl OriginPathTable {
    pub(crate) fn from_tree(origin_index: usize, zones: usize, pred: &[i64], conn: &[i64]) -> Self {
        let mut table = Self {
            origin_index,
            data: Vec::new(),
            index: Vec::with_capacity(zones),
        };
        // path_file_saving.pyx:26-41, including connector lookup BEFORE
        // predecessor update. Keep the raw storage order exactly.
        for node in 0..zones {
            let mut predecessor = pred[node];
            if predecessor != -1 {
                table.data.push(conn[node]);
                while predecessor != -1 {
                    let connector = conn[predecessor as usize];
                    predecessor = pred[predecessor as usize];
                    if predecessor != -1 && connector != -1 {
                        table.data.push(connector);
                    }
                }
            }
            table.index.push(table.data.len() as i64);
        }
        table
    }

    /// Compact connector IDs in origin-to-destination order. `None` means an
    /// invalid destination index or malformed offsets. An empty path retains
    /// upstream's ambiguity between self, unreachable, and unscanned nodes.
    pub fn path_for_destination(&self, destination_index: usize) -> Option<Vec<i64>> {
        let end = usize::try_from(*self.index.get(destination_index)?).ok()?;
        let start = if destination_index == 0 {
            0
        } else {
            usize::try_from(self.index[destination_index - 1]).ok()?
        };
        Some(self.data.get(start..end)?.iter().rev().copied().collect())
    }
}

/// Graph correspondence row, in upstream graph-table order. The last field
/// may equal the compact link count, the sentinel for a removed edge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathEdge {
    pub link_id: i64,
    pub a_node: i64,
    pub b_node: i64,
    pub direction: i64,
    pub id: i64,
    pub supernet_id: i64,
    pub compressed_id: i64,
}

/// One AoN iteration with the costs actually used and upstream report values.
/// These tables describe AoN routes, not independently estimated route flows.
/// Alpha and beta are preserved as reported, including upstream's sentinel
/// beta values after a direction reset. They must not be read as route shares.
#[derive(Clone, Debug, PartialEq)]
pub struct PathIteration {
    pub iteration: usize,
    /// Compact edge order, including the final removed-edge sentinel cost.
    pub compact_cost: Vec<f64>,
    pub alpha: f64,
    pub betas: Option<[f64; 3]>,
    /// Ascending compact origin index. Missing origins have no upstream file.
    pub origins: Vec<OriginPathTable>,
    /// Computed trees with no connectors. Upstream's empty-vector writer
    /// fails before writing either table. Kept separately so callers can
    /// distinguish these from origins skipped for zero demand or no edges.
    pub empty_origins: Vec<usize>,
}

/// Everything needed to interpret a class's captured compact IDs after the
/// graph and assignment are dropped. Degree-two contraction remains subject
/// to the existing graph builder's limits; capture does not change them.
#[derive(Clone, Debug, PartialEq)]
pub struct ClassPaths {
    pub name: String,
    pub core_names: Vec<String>,
    pub centroids: Vec<i64>,
    pub nodes_to_indices: Vec<i64>,
    pub compact_nodes_to_indices: Vec<i64>,
    pub compact_all_nodes: Vec<i64>,
    pub compact_link_count: usize,
    pub edges: Vec<PathEdge>,
    pub pce: f64,
    pub fixed_cost: Option<FixedCost>,
    pub iterations: Vec<PathIteration>,
}

impl ClassPaths {
    pub(crate) fn new(class: &MultiCoreClass<'_>) -> Self {
        let g: &Graph = class.graph;
        Self {
            name: class.name.clone(),
            core_names: class.cores.iter().map(|(n, _)| n.clone()).collect(),
            centroids: g.centroids.clone(),
            nodes_to_indices: g.nodes_to_indices.clone(),
            compact_nodes_to_indices: g.compact.nodes_to_indices.clone(),
            compact_all_nodes: g.compact.all_nodes.clone(),
            compact_link_count: g.compact.num_links,
            edges: (0..g.num_links)
                .map(|i| PathEdge {
                    link_id: g.edges.link_id[i],
                    a_node: g.edges.a_node[i],
                    b_node: g.edges.b_node[i],
                    direction: i64::from(g.edges.direction[i]),
                    id: g.edges.id[i],
                    supernet_id: g.edges.supernet_id[i],
                    compressed_id: g.edges.compressed_id[i],
                })
                .collect(),
            pce: class.pce,
            fixed_cost: class.fixed_cost.clone(),
            iterations: Vec::new(),
        }
    }

    pub fn iteration(&self, iteration: usize) -> Option<&PathIteration> {
        self.iterations.iter().find(|i| i.iteration == iteration)
    }

    /// Lookup by compact centroid indices, the indices used in upstream file
    /// names. `None` means no origin file or an invalid key; `Some([])` keeps
    /// the empty path behavior of upstream's file reader.
    pub fn path(
        &self,
        iteration: usize,
        origin_index: usize,
        destination_index: usize,
    ) -> Option<Vec<i64>> {
        self.iteration(iteration)?
            .origins
            .iter()
            .find(|o| o.origin_index == origin_index)?
            .path_for_destination(destination_index)
    }

    /// Lookup using external centroid IDs. No implicit cast from an ID to an
    /// index is made. Non-centroid nodes are not valid destinations here.
    pub fn path_by_node_ids(
        &self,
        iteration: usize,
        origin: i64,
        destination: i64,
    ) -> Option<Vec<i64>> {
        self.path(
            iteration,
            self.centroids.iter().position(|&x| x == origin)?,
            self.centroids.iter().position(|&x| x == destination)?,
        )
    }
}

/// Optional archive returned by `assign_with_paths` or `assign_cores_with_paths`.
/// Capturing every iteration can require substantial memory. Default
/// assignment APIs allocate no archive. Storage and retrieval require no graph.
#[derive(Clone, Debug, PartialEq)]
pub struct AssignmentPaths {
    pub algorithm: Algorithm,
    pub classes: Vec<ClassPaths>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl AssignmentPaths {
    pub fn class(&self, name: &str) -> Option<&ClassPaths> {
        self.classes.iter().find(|c| c.name == name)
    }

    /// Validate table offsets, correspondence and keys before storage or reuse.
    pub fn validate(&self) -> io::Result<()> {
        let mut names = std::collections::HashSet::new();
        for c in &self.classes {
            if !names.insert(&c.name) {
                return Err(invalid("duplicate class"));
            }
            let zones = c.centroids.len();
            if c.core_names.is_empty() || zones == 0 || zones > c.compact_all_nodes.len() {
                return Err(invalid("invalid class dimensions"));
            }
            let mut nodes = std::collections::HashSet::new();
            for (i, &id) in c.compact_all_nodes.iter().enumerate() {
                if id < 0
                    || !nodes.insert(id)
                    || c.compact_nodes_to_indices.get(id as usize) != Some(&(i as i64))
                {
                    return Err(invalid("invalid compact node map"));
                }
            }
            for (id, &index) in c.compact_nodes_to_indices.iter().enumerate() {
                if index < -1
                    || (index >= 0 && c.compact_all_nodes.get(index as usize) != Some(&(id as i64)))
                {
                    return Err(invalid("invalid inverse compact node map"));
                }
            }
            let full_nodes = c.nodes_to_indices.iter().filter(|&&i| i >= 0).count();
            let mut full_indices = std::collections::HashSet::new();
            for &index in &c.nodes_to_indices {
                if index < -1
                    || (index >= 0 && (index as usize >= full_nodes || !full_indices.insert(index)))
                {
                    return Err(invalid("invalid full node map"));
                }
            }
            for (i, &id) in c.centroids.iter().enumerate() {
                if c.compact_all_nodes.get(i) != Some(&id)
                    || c.nodes_to_indices.get(id as usize) != Some(&(i as i64))
                {
                    return Err(invalid("invalid centroid map"));
                }
            }
            let mut edge_ids = std::collections::HashSet::new();
            let mut supernet_ids = std::collections::HashSet::new();
            for e in &c.edges {
                if e.link_id <= 0
                    || ![-1, 1].contains(&e.direction)
                    || e.a_node < 0
                    || e.b_node < 0
                    || e.a_node as usize >= full_nodes
                    || e.b_node as usize >= full_nodes
                    || e.id < 0
                    || e.supernet_id < 0
                    || e.id as usize >= c.edges.len()
                    || e.supernet_id as usize >= c.edges.len()
                    || !edge_ids.insert(e.id)
                    || !supernet_ids.insert(e.supernet_id)
                    || e.compressed_id < 0
                    || e.compressed_id as usize > c.compact_link_count
                {
                    return Err(invalid("invalid edge correspondence"));
                }
            }
            for (i, it) in c.iterations.iter().enumerate() {
                if it.iteration != i + 1
                    || c.compact_link_count.checked_add(1) != Some(it.compact_cost.len())
                {
                    return Err(invalid("invalid iteration or cost dimensions"));
                }
                let mut previous_origin = None;
                for o in &it.origins {
                    if o.origin_index >= zones
                        || previous_origin.is_some_and(|p| p >= o.origin_index)
                        || o.index.len() != zones
                    {
                        return Err(invalid("invalid origin table order or size"));
                    }
                    previous_origin = Some(o.origin_index);
                    let mut previous = 0;
                    for &end in &o.index {
                        if end < previous || end < 0 || end as usize > o.data.len() {
                            return Err(invalid("invalid path end offset"));
                        }
                        previous = end;
                    }
                    if previous as usize != o.data.len()
                        || o.data
                            .iter()
                            .any(|&id| id < 0 || id as usize >= c.compact_link_count)
                    {
                        return Err(invalid("invalid path connector or final offset"));
                    }
                }
                let mut previous_empty = None;
                for &origin in &it.empty_origins {
                    if origin >= zones
                        || previous_empty.is_some_and(|p| p >= origin)
                        || it.origins.iter().any(|o| o.origin_index == origin)
                    {
                        return Err(invalid("invalid empty-origin list"));
                    }
                    previous_empty = Some(origin);
                }
            }
        }
        Ok(())
    }

    /// Encode the documented native format. The writer never claims Arrow
    /// compatibility. Validation runs before the first byte is written.
    pub fn write(&self, mut writer: impl Write) -> io::Result<()> {
        self.validate()?;
        let mut b = Vec::new();
        b.extend_from_slice(b"TMAPATH1");
        string(
            &mut b,
            match self.algorithm {
                Algorithm::AllOrNothing => "all-or-nothing",
                Algorithm::Msa => "msa",
                Algorithm::FrankWolfe => "frank-wolfe",
                Algorithm::ConjugateFrankWolfe => "cfw",
                Algorithm::BiconjugateFrankWolfe => "bfw",
            },
        );
        count(&mut b, self.classes.len());
        for c in &self.classes {
            string(&mut b, &c.name);
            count(&mut b, c.core_names.len());
            for n in &c.core_names {
                string(&mut b, n);
            }
            ints(&mut b, &c.centroids);
            ints(&mut b, &c.nodes_to_indices);
            ints(&mut b, &c.compact_nodes_to_indices);
            ints(&mut b, &c.compact_all_nodes);
            count(&mut b, c.compact_link_count);
            count(&mut b, c.edges.len());
            for e in &c.edges {
                for v in [
                    e.link_id,
                    e.a_node,
                    e.b_node,
                    e.direction,
                    e.id,
                    e.supernet_id,
                    e.compressed_id,
                ] {
                    b.extend_from_slice(&v.to_le_bytes());
                }
            }
            float(&mut b, c.pce);
            b.push(u8::from(c.fixed_cost.is_some()));
            if let Some(fc) = &c.fixed_cost {
                string(&mut b, &fc.field);
                float(&mut b, fc.multiplier);
                float(&mut b, fc.value_of_time);
            }
            count(&mut b, c.iterations.len());
            for it in &c.iterations {
                count(&mut b, it.iteration);
                count(&mut b, it.compact_cost.len());
                for &v in &it.compact_cost {
                    float(&mut b, v);
                }
                float(&mut b, it.alpha);
                b.push(u8::from(it.betas.is_some()));
                if let Some(betas) = it.betas {
                    for v in betas {
                        float(&mut b, v);
                    }
                }
                count(&mut b, it.origins.len());
                for o in &it.origins {
                    count(&mut b, o.origin_index);
                    ints(&mut b, &o.data);
                    ints(&mut b, &o.index);
                }
                count(&mut b, it.empty_origins.len());
                for &o in &it.empty_origins {
                    count(&mut b, o);
                }
            }
        }
        writer.write_all(&b)
    }

    /// Decode a native archive, validating offsets before exposing its tables.
    pub fn read(mut reader: impl Read) -> io::Result<Self> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes)?;
        let mut r = Decoder { bytes: &bytes };
        if r.take(8)? != b"TMAPATH1" {
            return Err(invalid("unknown assignment path format or version"));
        }
        let algorithm = Algorithm::from_name(&r.string()?)
            .ok_or_else(|| invalid("unknown assignment algorithm"))?;
        let mut classes = Vec::new();
        for _ in 0..r.length(1)? {
            let name = r.string()?;
            let mut core_names = Vec::new();
            for _ in 0..r.length(8)? {
                core_names.push(r.string()?);
            }
            let centroids = r.ints()?;
            let nodes_to_indices = r.ints()?;
            let compact_nodes_to_indices = r.ints()?;
            let compact_all_nodes = r.ints()?;
            let compact_link_count = r.usize()?;
            let mut edges = Vec::new();
            for _ in 0..r.length(56)? {
                edges.push(PathEdge {
                    link_id: r.int()?,
                    a_node: r.int()?,
                    b_node: r.int()?,
                    direction: r.int()?,
                    id: r.int()?,
                    supernet_id: r.int()?,
                    compressed_id: r.int()?,
                });
            }
            let pce = r.float()?;
            let fixed_cost = if r.tag()? {
                Some(FixedCost {
                    field: r.string()?,
                    multiplier: r.float()?,
                    value_of_time: r.float()?,
                })
            } else {
                None
            };
            let mut iterations = Vec::new();
            for _ in 0..r.length(1)? {
                let iteration = r.usize()?;
                let mut compact_cost = Vec::new();
                for _ in 0..r.length(8)? {
                    compact_cost.push(r.float()?);
                }
                let alpha = r.float()?;
                let betas = if r.tag()? {
                    Some([r.float()?, r.float()?, r.float()?])
                } else {
                    None
                };
                let mut origins = Vec::new();
                for _ in 0..r.length(24)? {
                    origins.push(OriginPathTable {
                        origin_index: r.usize()?,
                        data: r.ints()?,
                        index: r.ints()?,
                    });
                }
                let mut empty_origins = Vec::new();
                for _ in 0..r.length(8)? {
                    empty_origins.push(r.usize()?);
                }
                iterations.push(PathIteration {
                    iteration,
                    compact_cost,
                    alpha,
                    betas,
                    origins,
                    empty_origins,
                });
            }
            classes.push(ClassPaths {
                name,
                core_names,
                centroids,
                nodes_to_indices,
                compact_nodes_to_indices,
                compact_all_nodes,
                compact_link_count,
                edges,
                pce,
                fixed_cost,
                iterations,
            });
        }
        if !r.bytes.is_empty() {
            return Err(invalid("trailing assignment path bytes"));
        }
        let archive = Self { algorithm, classes };
        archive.validate()?;
        Ok(archive)
    }

    /// Create a new file, refusing to overwrite an existing result. Callers
    /// manage run directories and file extensions (recommended `.tmpaths`).
    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        self.validate()?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        self.write(&mut file)?;
        file.sync_all()
    }

    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::read(std::fs::File::open(path)?)
    }
}

fn count(b: &mut Vec<u8>, n: usize) {
    b.extend_from_slice(&(n as u64).to_le_bytes());
}
fn string(b: &mut Vec<u8>, s: &str) {
    count(b, s.len());
    b.extend_from_slice(s.as_bytes());
}
fn ints(b: &mut Vec<u8>, v: &[i64]) {
    count(b, v.len());
    for x in v {
        b.extend_from_slice(&x.to_le_bytes());
    }
}
fn float(b: &mut Vec<u8>, v: f64) {
    b.extend_from_slice(&v.to_bits().to_le_bytes());
}

struct Decoder<'a> {
    bytes: &'a [u8],
}
impl<'a> Decoder<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if n > self.bytes.len() {
            return Err(invalid("truncated assignment path archive"));
        }
        let (head, tail) = self.bytes.split_at(n);
        self.bytes = tail;
        Ok(head)
    }
    fn usize(&mut self) -> io::Result<usize> {
        usize::try_from(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
            .map_err(|_| invalid("length exceeds this platform"))
    }
    fn length(&mut self, min_bytes: usize) -> io::Result<usize> {
        let n = self.usize()?;
        if n > self.bytes.len() / min_bytes {
            return Err(invalid("array length exceeds remaining bytes"));
        }
        Ok(n)
    }
    fn int(&mut self) -> io::Result<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn float(&mut self) -> io::Result<f64> {
        Ok(f64::from_bits(u64::from_le_bytes(
            self.take(8)?.try_into().unwrap(),
        )))
    }
    fn tag(&mut self) -> io::Result<bool> {
        match self.take(1)?[0] {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid("invalid option tag")),
        }
    }
    fn string(&mut self) -> io::Result<String> {
        let n = self.length(1)?;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| invalid("invalid UTF-8 string"))
    }
    fn ints(&mut self) -> io::Result<Vec<i64>> {
        let n = self.length(8)?;
        (0..n).map(|_| self.int()).collect()
    }
}
