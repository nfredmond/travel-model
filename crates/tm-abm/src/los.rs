//! Skims and time periods, as ActivitySim's one-zone `SkimDict` holds and
//! looks them up (`core/skim_dictionary.py`, `core/skim_dict_factory.py`,
//! `core/los.py`).
//!
//! Skims are stored as float32 whatever the source type, because
//! `Network_LOS.skim_dtype_name` is "float32" (`core/los.py:72`) and every
//! matrix is copied into a float32 buffer (`skim_dict_factory.py:416-417`).
//! The reference tests read the Parquet copy of `skims.omx`. Regional
//! runs also expose shared roads and empty transit matrices directly.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use crate::error::{Error, Result, bail};
use crate::yaml::Value;

/// `NOT_IN_SKIM_ZONE_ID` (`skim_dictionary.py:17`).
pub const NOT_IN_SKIM_ZONE_ID: i64 = -1;

/// The skim time periods from `network_los.yaml` (`TimeSettings`,
/// `core/configuration/network.py`) and the period-label lookup
/// (`Network_LOS.skim_time_period_label`, `core/los.py:603`).
#[derive(Clone, Debug, PartialEq)]
pub struct TimePeriods {
    /// Bin edges, for example `[0, 3, 5, 9, 14, 18, 24]`.
    pub periods: Vec<i64>,
    /// One label per bin; labels may repeat (`EA` twice in prototype_mtc).
    pub labels: Vec<String>,
    pub period_minutes: i64,
    pub time_window: i64,
}

impl TimePeriods {
    /// From the `skim_time_periods` mapping. `hours` is accepted for
    /// `periods`, as upstream's deprecated alias.
    pub fn from_value(v: &Value) -> Result<TimePeriods> {
        let m = v
            .as_map()
            .ok_or_else(|| Error::new("skim_time_periods must be a mapping"))?;
        let ints = |key: &str| -> Result<Vec<i64>> {
            let seq = m
                .get(key)
                .and_then(|v| v.as_seq())
                .ok_or_else(|| Error::new(format!("'{key}' must be a list")))?;
            seq.iter()
                .map(|x| {
                    x.as_i64()
                        .ok_or_else(|| Error::new(format!("'{key}' must hold integers")))
                })
                .collect()
        };
        let periods = if m.contains("periods") {
            ints("periods")?
        } else {
            ints("hours")?
        };
        let labels_v = m
            .get("labels")
            .and_then(|v| v.as_seq())
            .ok_or_else(|| Error::new("'labels' must be a list"))?;
        let labels = labels_v
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| Error::new("'labels' must hold strings"))
            })
            .collect::<Result<Vec<_>>>()?;
        let pos = |key: &str, default: i64| -> Result<i64> {
            match m.get(key) {
                None => Ok(default),
                Some(Value::Int(i)) if *i > 0 => Ok(*i),
                Some(other) => bail!("'{key}' must be a positive integer, found {other:?}"),
            }
        };
        let tp = TimePeriods {
            periods,
            labels,
            period_minutes: pos("period_minutes", 60)?,
            time_window: pos("time_window", 1440)?,
        };
        if tp.time_window % tp.period_minutes != 0 {
            bail!(
                "time_window {} is not a multiple of period_minutes {}",
                tp.time_window,
                tp.period_minutes
            );
        }
        if tp.periods.len() < 2 || tp.periods.windows(2).any(|w| w[0] >= w[1]) {
            bail!("periods must be at least two increasing breakpoints");
        }
        Ok(tp)
    }

    /// Distinct labels in first-appearance order: the categories of
    /// `SkimDict.time_label_dtype` (`skim_dictionary.py:208-216`).
    pub fn categories(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for l in &self.labels {
            if !out.contains(&l.as_str()) {
                out.push(l);
            }
        }
        out
    }

    /// The scalar path (`los.py:642-656`): `t % total_periods`, then
    /// `np.digitize(..., right=True) - 1`, then a Python list index, so a
    /// result of -1 is the last label. Hour 0 (and 24, 48, ...) is therefore
    /// the last period, not the first. NaN is an error, as upstream.
    pub fn label_scalar(&self, t: f64) -> Result<&str> {
        let total = self.time_window as f64 / self.period_minutes as f64;
        let x = python_float_mod(t, total);
        if x.is_nan() {
            bail!("time period {t} has no label (upstream raises IndexError)");
        }
        // np.digitize(x, bins, right=True) == number of bins strictly below x.
        let i = self.periods.iter().filter(|&&b| (b as f64) < x).count() as i64;
        let bin = i - 1;
        let n = self.labels.len() as i64;
        let idx = if bin < 0 { bin + n } else { bin };
        if idx < 0 || idx >= n {
            bail!(
                "time period {t} maps to bin {bin}, outside the {n} labels (upstream raises IndexError)"
            );
        }
        Ok(&self.labels[idx as usize])
    }

    /// The Series path (`los.py:662-676`): `pd.cut(t, periods, labels=...)`
    /// with right-closed bins and no modulo. Values outside `(first, last]`
    /// and NaN have no label (`None`; "nan" after `astype(str)`).
    pub fn label_series(&self, t: &[f64]) -> Vec<Option<&str>> {
        t.iter()
            .map(|&x| {
                if x.is_nan() {
                    return None;
                }
                // bins.searchsorted(x, side="left")
                let ids = self.periods.iter().filter(|&&b| (b as f64) < x).count();
                if ids == 0 || ids == self.periods.len() {
                    None
                } else {
                    Some(self.labels[ids - 1].as_str())
                }
            })
            .collect()
    }

    /// The Series path with `as_cat=True`: codes into [`TimePeriods::categories`],
    /// -1 where there is no label.
    pub fn label_codes(&self, t: &[f64]) -> Vec<i32> {
        let cats = self.categories();
        self.label_series(t)
            .into_iter()
            .map(|l| {
                l.map_or(-1, |l| {
                    cats.iter()
                        .position(|c| *c == l)
                        .expect("label is a category") as i32
                })
            })
            .collect()
    }
}

/// Python's float `%`: the result takes the sign of the divisor.
fn python_float_mod(x: f64, y: f64) -> f64 {
    let m = x % y; // fmod
    if m != 0.0 {
        if (y < 0.0) != (m < 0.0) { m + y } else { m }
    } else {
        0.0f64.copysign(y)
    }
}

/// Matrix contents before conversion to ActivitySim's float32 storage.
/// Only a source that knows a matrix is all positive zero can omit its cells.
pub enum SkimValues<'a> {
    Owned(Vec<f64>),
    Borrowed(&'a [f64]),
    Zero,
}

/// Where skim matrices come from.
pub trait SkimSource {
    /// (origins, destinations).
    fn shape(&self) -> (usize, usize);
    /// The zone ID of each skim row, if the source carries a mapping (an OMX
    /// "mapping"). `None` means one-based zone IDs.
    fn zone_ids(&self) -> Option<Vec<i64>>;
    /// Matrix names in the source's order, with time-period skims named
    /// `BASE__PERIOD`.
    fn matrix_names(&self) -> Vec<String>;
    /// One matrix, row-major, origins by destinations.
    fn read_matrix(&self, name: &str) -> Result<Vec<f64>>;

    /// A source may lend immutable data to avoid another dense f64 copy.
    /// The default preserves the contract of file-backed readers.
    fn matrix_values(&self, name: &str) -> Result<SkimValues<'_>> {
        self.read_matrix(name).map(SkimValues::Owned)
    }
}

/// Skim matrices already in memory.
#[derive(Clone, Debug)]
pub struct InMemorySkims {
    pub shape: (usize, usize),
    pub zone_ids: Option<Vec<i64>>,
    pub matrices: Vec<(String, Vec<f64>)>,
}

impl SkimSource for InMemorySkims {
    fn shape(&self) -> (usize, usize) {
        self.shape
    }
    fn zone_ids(&self) -> Option<Vec<i64>> {
        self.zone_ids.clone()
    }
    fn matrix_names(&self) -> Vec<String> {
        self.matrices.iter().map(|(n, _)| n.clone()).collect()
    }
    fn read_matrix(&self, name: &str) -> Result<Vec<f64>> {
        self.matrices
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, m)| m.clone())
            .ok_or_else(|| Error::new(format!("no skim '{name}'")))
    }
}

/// A skim key: a plain name (`DIST`) or a name and time period (`SOV_TIME`, `AM`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkimKey {
    Plain(String),
    Period(String, String),
}

impl SkimKey {
    pub fn plain(name: &str) -> SkimKey {
        SkimKey::Plain(name.to_string())
    }
    pub fn period(name: &str, period: &str) -> SkimKey {
        SkimKey::Period(name.to_string(), period.to_string())
    }
}

/// How zone IDs map to skim rows (`OffsetMapper`).
#[derive(Clone, Debug)]
enum ZoneOffset {
    /// index = zone + offset; `NOT_IN_SKIM_ZONE_ID` stays itself.
    Int(i64),
    /// An explicit list of zone IDs by skim row.
    Map(BTreeMap<i64, i64>),
}

/// A read-only, block-major float32 skim array. Names sharing the same
/// source slice use one buffer. None represents a known all-zero matrix.
#[derive(Debug)]
struct Blocks {
    // Input checking looks up names in the whole source manifest before
    // SkimDict excludes matrices for periods outside the time settings.
    base_names: std::collections::BTreeSet<String>,
    values: Vec<Option<Arc<Vec<f32>>>>,
    offsets: BTreeMap<SkimKey, usize>,
    dim3: BTreeMap<String, BTreeMap<String, usize>>,
}

/// Clones share the matrices. Each pipeline keeps its own zone offset.
#[derive(Clone, Debug)]
pub struct SkimStore {
    shape: (usize, usize),
    offset: ZoneOffset,
    zone_ids_list: Option<Vec<i64>>,
    data: Arc<Blocks>,
    usage: Option<Arc<Mutex<BTreeSet<SkimKey>>>>,
}

impl SkimStore {
    /// Load every matrix whose period, if it has one, is among `period_labels`
    /// (`SkimInfo.load_skim_info`, `skim_dict_factory.py:109-312`).
    pub fn load(source: &dyn SkimSource, period_labels: &[String]) -> Result<SkimStore> {
        let shape = source.shape();
        if shape.0 > i64::MAX as usize || shape.1 > i64::MAX as usize {
            bail!("skim dimensions exceed the range of zone IDs");
        }
        let names = source.matrix_names();
        // omx_keys: skim key -> matrix name, first-insertion order.
        let mut omx_keys: Vec<(SkimKey, String)> = Vec::new();
        for name in &names {
            let key = match name.split_once("__") {
                Some((k1, k2)) => {
                    if !period_labels.is_empty() && !period_labels.iter().any(|l| l == k2) {
                        continue; // upstream warns "unknown time period" and skips it
                    }
                    SkimKey::period(k1, k2)
                }
                None => SkimKey::Plain(name.clone()),
            };
            match omx_keys.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = name.clone(),
                None => omx_keys.push((key, name.clone())),
            }
        }
        // key1_subkeys and block offsets (skim_dict_factory.py:268-300).
        let mut key1_order: Vec<(String, Vec<String>)> = Vec::new();
        for (key, _) in &omx_keys {
            let (k1, k2) = match key {
                SkimKey::Plain(k) => (k.clone(), k.clone()),
                SkimKey::Period(a, b) => (a.clone(), b.clone()),
            };
            match key1_order.iter_mut().find(|(k, _)| *k == k1) {
                Some((_, subs)) => {
                    if !subs.contains(&k2) {
                        subs.push(k2);
                    }
                }
                None => key1_order.push((k1, vec![k2])),
            }
        }
        let mut key1_offset = BTreeMap::new();
        let mut offset = 0usize;
        for (k1, subs) in &key1_order {
            key1_offset.insert(k1.clone(), offset);
            offset += subs.len();
        }
        let num_skims = omx_keys.len();
        let cells = shape
            .0
            .checked_mul(shape.1)
            .ok_or_else(|| Error::new("skim dimensions overflow"))?;
        let mut data = vec![None; num_skims];
        // The slices are borrowed from the same source for this load only.
        // Never use approximate numerical equality to merge blocks.
        let mut shared: Vec<(&[f64], Arc<Vec<f32>>)> = Vec::new();
        let mut block_offsets = BTreeMap::new();
        let mut dim3: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        for (key, name) in &omx_keys {
            let (k1, k2) = match key {
                SkimKey::Plain(k) => (k.clone(), k.clone()),
                SkimKey::Period(a, b) => (a.clone(), b.clone()),
            };
            let subs = &key1_order.iter().find(|(k, _)| *k == k1).expect("key1").1;
            let block = key1_offset[&k1] + subs.iter().position(|s| *s == k2).expect("key2");
            block_offsets.insert(key.clone(), block);
            if let SkimKey::Period(a, b) = key {
                dim3.entry(a.clone()).or_default().insert(b.clone(), block);
            }
            let matrix = source.matrix_values(name)?;
            let m: &[f64] = match &matrix {
                SkimValues::Zero => {
                    data[block] = None;
                    continue;
                }
                SkimValues::Borrowed(slice) => {
                    if let Some((_, prior)) = shared.iter().find(|(s, _)| std::ptr::eq(*s, *slice))
                    {
                        data[block] = Some(Arc::clone(prior));
                        continue;
                    }
                    slice
                }
                SkimValues::Owned(values) => values,
            };
            if m.len() != cells {
                bail!("skim '{name}' has {} values, expected {cells}", m.len());
            }
            // a[:] = omx_data[:] into a float32 buffer: round to nearest.
            let mut values = Vec::new();
            values.try_reserve_exact(cells).map_err(|_| {
                Error::new(format!(
                    "not enough memory for the {} by {} '{name}' skim",
                    shape.0, shape.1
                ))
            })?;
            values.extend(m.iter().map(|&v| v as f32));
            let values = Arc::new(values);
            if let SkimValues::Borrowed(slice) = matrix {
                shared.push((slice, Arc::clone(&values)));
            }
            data[block] = Some(values);
        }
        let zone_ids = source.zone_ids();
        let offset = match &zone_ids {
            None => ZoneOffset::Int(-1), // "assume this is a one-based skim map"
            Some(list) => offset_from_list(list, shape.0)?,
        };
        Ok(SkimStore {
            shape,
            offset,
            zone_ids_list: zone_ids,
            usage: None,
            data: Arc::new(Blocks {
                base_names: names
                    .iter()
                    .map(|n| {
                        n.split_once("__")
                            .map_or(n.as_str(), |pair| pair.0)
                            .to_owned()
                    })
                    .collect(),
                values: data,
                offsets: block_offsets,
                dim3,
            }),
        })
    }

    /// Wrappers for one pipeline share this tracker. Another pipeline can
    /// share the same large matrices without inheriting its lookups.
    pub(crate) fn track_usage(&mut self, active: bool) {
        self.usage = active.then(Default::default);
    }

    /// Recorded lookup keys and unused base names for the current skim store.
    /// Output must be enabled on its pipeline. Clones used by model expressions
    /// share the log, but installing the same store on another pipeline starts
    /// a separate log. A resumed run sees only lookups since that restart.
    pub fn usage(&self) -> Result<(BTreeSet<SkimKey>, BTreeSet<String>)> {
        let used = self
            .usage
            .as_ref()
            .ok_or_else(|| Error::new("enable output before running skim lookups"))?
            .lock()
            .map_err(|_| Error::new("interrupted skim usage recording"))?
            .clone();
        // The upstream difference is relative to base keys. A (name,
        // period) pair does not remove the plain name from that set.
        let unused = self
            .data
            .offsets
            .keys()
            .filter_map(|s| match s {
                SkimKey::Plain(k) | SkimKey::Period(k, _) if !used.contains(&SkimKey::plain(k)) => {
                    Some(k.clone())
                }
                _ => None,
            })
            .collect();
        Ok((used, unused))
    }

    fn mark_used(&self, key: impl FnOnce() -> SkimKey) -> Result<()> {
        if let Some(log) = &self.usage {
            log.lock()
                .map_err(|_| Error::new("interrupted skim usage recording"))?
                .insert(key());
        }
        Ok(())
    }

    pub(crate) fn has_source_base(&self, name: &str) -> bool {
        self.data.base_names.contains(name)
    }

    /// Replace the zone offset with an integer, as `Network_LOS` does with 0
    /// when the land use zone IDs were recoded to zero-based
    /// (`offset_preprocessing`, `los.py:282-290`).
    pub fn set_offset_int(&mut self, offset: i64) {
        self.offset = ZoneOffset::Int(offset);
    }

    pub fn shape(&self) -> (usize, usize) {
        self.shape
    }

    /// Zone IDs in skim order (`SkimDict.zone_ids`).
    pub fn zone_ids(&self) -> Vec<i64> {
        match (&self.offset, &self.zone_ids_list) {
            (ZoneOffset::Map(_), Some(list)) => list.clone(),
            (ZoneOffset::Int(off), _) => (0..self.shape.0 as i64).map(|i| i - off).collect(),
            (ZoneOffset::Map(m), None) => m.keys().copied().collect(),
        }
    }

    pub fn contains(&self, key: &SkimKey) -> bool {
        self.data.offsets.contains_key(key)
    }

    /// Number of matrices held.
    pub fn len(&self) -> usize {
        self.data.offsets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.offsets.is_empty()
    }

    /// `OffsetMapper.map` for one zone ID.
    fn map_zone(&self, z: i64) -> i64 {
        match &self.offset {
            ZoneOffset::Int(0) => z,
            ZoneOffset::Int(off) => {
                if z == NOT_IN_SKIM_ZONE_ID {
                    NOT_IN_SKIM_ZONE_ID
                } else {
                    z.saturating_add(*off)
                }
            }
            ZoneOffset::Map(m) => m.get(&z).copied().unwrap_or(NOT_IN_SKIM_ZONE_ID),
        }
    }

    /// `SkimDict._lookup` (`skim_dictionary.py:293`). Pairs outside the skim
    /// give NaN only when the origin or destination is `NOT_IN_SKIM_ZONE_ID`;
    /// any other pair outside the skim is an error, as upstream (an
    /// `IndexError` for an index past the array, else an `AssertionError`).
    fn lookup_blocks(
        &self,
        orig: &[i64],
        dest: &[i64],
        block: &dyn Fn(usize) -> usize,
    ) -> Result<Vec<f32>> {
        if orig.len() != dest.len() {
            bail!(
                "skim lookup: {} origins but {} destinations",
                orig.len(),
                dest.len()
            );
        }
        let (n0, n1) = (self.shape.0 as i64, self.shape.1 as i64);
        let mut out = Vec::with_capacity(orig.len());
        // First pass: NumPy fancy indexing raises before the in-skim check.
        let mapped: Vec<(i64, i64)> = orig
            .iter()
            .zip(dest)
            .map(|(&o, &d)| (self.map_zone(o), self.map_zone(d)))
            .collect();
        for (i, &(mo, md)) in mapped.iter().enumerate() {
            if mo < -n0 || mo >= n0 || md < -n1 || md >= n1 {
                bail!(
                    "skim lookup: zone pair ({}, {}) maps outside the {n0} by {n1} skim (IndexError upstream)",
                    orig[i],
                    dest[i]
                );
            }
        }
        for (i, &(mo, md)) in mapped.iter().enumerate() {
            let in_skim = mo >= 0 && mo < n0 && md >= 0 && md < n1;
            if !in_skim && orig[i] != NOT_IN_SKIM_ZONE_ID && dest[i] != NOT_IN_SKIM_ZONE_ID {
                bail!(
                    "skim lookup: od pair ({}, {}) not in skim",
                    orig[i],
                    dest[i]
                );
            }
            if in_skim {
                let b = block(i);
                let idx = (mo as usize) * self.shape.1 + md as usize;
                out.push(self.data.values[b].as_ref().map_or(0.0, |m| m[idx]));
            } else {
                out.push(f32::NAN);
            }
        }
        Ok(out)
    }

    /// `SkimDict.lookup(orig, dest, key)` for integer zone IDs.
    pub fn lookup(&self, orig: &[i64], dest: &[i64], key: &SkimKey) -> Result<Vec<f32>> {
        let Some(&block) = self.data.offsets.get(key) else {
            bail!("SkimDict lookup key {key:?} not in skims");
        };
        self.mark_used(|| key.clone())?;
        self.lookup_blocks(orig, dest, &|_| block)
    }

    /// `SkimDict.lookup_3d(orig, dest, dim3, key)`: one period label per pair.
    pub fn lookup_3d(
        &self,
        orig: &[i64],
        dest: &[i64],
        periods: &[&str],
        key: &str,
    ) -> Result<Vec<f32>> {
        let Some(by_period) = self.data.dim3.get(key) else {
            bail!("3d skim key {key} not in skims.");
        };
        if periods.len() != orig.len() {
            bail!(
                "skim lookup_3d: {} periods for {} pairs",
                periods.len(),
                orig.len()
            );
        }
        let mut blocks = Vec::with_capacity(periods.len());
        for p in periods {
            match by_period.get(*p) {
                Some(&b) => blocks.push(b),
                None => bail!("skim lookup_3d: key {key} has no period '{p}'"),
            }
        }
        self.mark_used(|| SkimKey::plain(key))?;
        self.lookup_blocks(orig, dest, &|i| blocks[i])
    }
}

/// `np.asanyarray(zone_ids).astype(int)` for float zone IDs: truncation
/// toward zero. NaN is refused, as `_lookup` asserts.
pub fn truncate_zone_ids(v: &[f64]) -> Result<Vec<i64>> {
    v.iter()
        .map(|&x| {
            if x.is_nan() {
                bail!("skim lookup with a NaN zone ID");
            }
            let t = x.trunc();
            if !(-9.2e18..9.2e18).contains(&t) {
                bail!("zone ID {x} does not fit in int64");
            }
            Ok(t as i64)
        })
        .collect()
}

/// `OffsetMapper.set_offset_list` (`skim_dictionary.py:98`): a run of
/// consecutive IDs becomes an integer offset, anything else an explicit map.
fn offset_from_list(list: &[i64], rows: usize) -> Result<ZoneOffset> {
    if list.len() != rows {
        bail!("zone mapping has {} IDs for {rows} skim rows", list.len());
    }
    if let Some(&first) = list.first()
        && let Some(offset) = first.checked_neg()
        && list
            .iter()
            .enumerate()
            .all(|(i, &z)| first.checked_add(i as i64) == Some(z))
    {
        return Ok(ZoneOffset::Int(offset));
    }
    let mut m = BTreeMap::new();
    for (i, &z) in list.iter().enumerate() {
        m.insert(z, i as i64);
    }
    Ok(ZoneOffset::Map(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mtc_periods() -> TimePeriods {
        TimePeriods {
            periods: vec![0, 3, 5, 9, 14, 18, 24],
            labels: ["EA", "EA", "AM", "MD", "PM", "EV"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            period_minutes: 60,
            time_window: 1440,
        }
    }

    #[test]
    fn scalar_and_series_paths_differ_at_the_edges() {
        let tp = mtc_periods();
        assert_eq!(tp.label_scalar(0.0).unwrap(), "EV"); // bin -1 is the last label
        assert_eq!(tp.label_scalar(3.0).unwrap(), "EA");
        assert_eq!(tp.label_scalar(5.0).unwrap(), "EA");
        assert_eq!(tp.label_scalar(5.5).unwrap(), "AM");
        assert_eq!(tp.label_scalar(24.0).unwrap(), "EV");
        assert_eq!(tp.label_scalar(-1.0).unwrap(), "EV"); // -1 % 24 == 23
        assert!(tp.label_scalar(f64::NAN).is_err());
        assert_eq!(
            tp.label_series(&[0.0, 0.5, 24.0, 24.5, f64::NAN]),
            [None, Some("EA"), Some("EV"), None, None]
        );
        assert_eq!(tp.categories(), ["EA", "AM", "MD", "PM", "EV"]);
        assert_eq!(tp.label_codes(&[9.0, 0.0]), [1, -1]);
    }

    #[test]
    fn shared_matrices_preserve_offsets_periods_and_float_bits() {
        struct Roads(Vec<f64>, Vec<f64>);
        impl SkimSource for Roads {
            fn shape(&self) -> (usize, usize) {
                (2, 2)
            }
            fn zone_ids(&self) -> Option<Vec<i64>> {
                Some(vec![11, 14])
            }
            fn matrix_names(&self) -> Vec<String> {
                ["SOV__AM", "HOV__AM", "TOLL", "SOV__PM", "SOV__unused"]
                    .map(String::from)
                    .to_vec()
            }
            fn read_matrix(&self, _: &str) -> Result<Vec<f64>> {
                panic!("unexpected full copy")
            }
            fn matrix_values(&self, name: &str) -> Result<SkimValues<'_>> {
                Ok(match name {
                    "SOV__AM" | "HOV__AM" => SkimValues::Borrowed(&self.0),
                    "SOV__PM" => SkimValues::Borrowed(&self.1),
                    "TOLL" => SkimValues::Zero,
                    _ => panic!("unexpected matrix {name}"),
                })
            }
        }
        let source = Roads(
            vec![-0.0, 2.3, f64::NAN, 4.0],
            vec![0.0, 2.3, f64::NAN, 4.01],
        );
        let labels = ["AM".to_string(), "PM".to_string()];
        let sk = SkimStore::load(&source, &labels).unwrap();
        assert_eq!(sk.len(), 4);
        let m = |key| sk.data.values[sk.data.offsets[&key]].as_ref();
        let am = m(SkimKey::period("SOV", "AM")).unwrap();
        let hov = m(SkimKey::period("HOV", "AM")).unwrap();
        let pm = m(SkimKey::period("SOV", "PM")).unwrap();
        assert!(Arc::ptr_eq(am, hov));
        assert!(!Arc::ptr_eq(am, pm));
        assert!(m(SkimKey::plain("TOLL")).is_none());
        assert_eq!(
            sk.lookup(&[11, 14], &[14, 11], &SkimKey::plain("TOLL"))
                .unwrap(),
            [0.0; 2]
        );
        let mut worker = sk.clone();
        assert!(Arc::ptr_eq(&sk.data, &worker.data));
        worker.set_offset_int(0);
        let expected = [-0.0_f32, 0.0, 2.3, f32::NAN, 4.01].map(f32::to_bits);
        let times = ["AM", "PM", "PM", "AM", "PM"];
        let lookup = sk
            .lookup_3d(&[11, 11, 11, 14, 14], &[11, 11, 14, 11, 14], &times, "SOV")
            .unwrap();
        assert_eq!(
            lookup.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
            expected
        );
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let shifted = worker
                    .lookup_3d(&[0, 0, 0, 1, 1], &[0, 0, 1, 0, 1], &times, "SOV")
                    .unwrap();
                assert_eq!(
                    shifted.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                    expected
                );
            });
        });
        assert_eq!(sk.zone_ids(), [11, 14]);
        let malformed = Roads(vec![1.0; 3], vec![1.0; 4]);
        assert!(
            SkimStore::load(&malformed, &labels)
                .unwrap_err()
                .to_string()
                .contains("expected 4")
        );
    }

    #[test]
    fn empty_and_oversize_sources_do_not_panic() {
        let mut src = InMemorySkims {
            shape: (0, 0),
            zone_ids: Some(vec![]),
            matrices: vec![],
        };
        let empty = SkimStore::load(&src, &[]).unwrap();
        assert!(empty.is_empty() && empty.zone_ids().is_empty());
        src.shape = (usize::MAX / 2, 4);
        assert!(
            SkimStore::load(&src, &[])
                .unwrap_err()
                .to_string()
                .contains("overflow")
        );
        src.shape = (1, 1);
        src.zone_ids = Some(vec![i64::MIN]);
        src.matrices.push(("D".to_string(), vec![0.0]));
        let huge = SkimStore::load(&src, &[]).unwrap();
        assert_eq!(
            huge.lookup(&[i64::MIN], &[i64::MIN], &SkimKey::plain("D"))
                .unwrap(),
            [0.0]
        );
    }

    #[test]
    fn lookups_follow_upstream_rules() {
        let src = InMemorySkims {
            shape: (2, 2),
            zone_ids: None,
            matrices: vec![
                ("DIST".into(), vec![1.0, 2.0, 3.0, 4.1]),
                ("T__AM".into(), vec![5.0, 6.0, 7.0, 8.0]),
                ("T__XX".into(), vec![0.0; 4]),
            ],
        };
        let s = SkimStore::load(&src, &["AM".to_string()]).unwrap();
        assert_eq!(s.len(), 2); // T__XX has an unknown period
        assert_eq!(
            s.lookup(&[1, 2], &[2, 2], &SkimKey::plain("DIST")).unwrap(),
            [2.0, 4.1f64 as f32]
        );
        assert_eq!(
            s.lookup(&[2], &[1], &SkimKey::period("T", "AM")).unwrap(),
            [7.0]
        );
        assert_eq!(s.lookup_3d(&[1], &[1], &["AM"], "T").unwrap(), [5.0]);
        assert!(s.lookup(&[-1], &[1], &SkimKey::plain("DIST")).unwrap()[0].is_nan());
        assert!(s.lookup(&[0], &[1], &SkimKey::plain("DIST")).is_err()); // maps to -1, not NOT_IN_SKIM
        assert!(s.lookup(&[3], &[1], &SkimKey::plain("DIST")).is_err());
        assert!(s.lookup_3d(&[1], &[1], &["PM"], "T").is_err());
        assert_eq!(truncate_zone_ids(&[1.9, -0.5]).unwrap(), [1, 0]);
        assert_eq!(s.zone_ids(), [1, 2]);
    }
}
