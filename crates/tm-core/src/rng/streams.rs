//! ActivitySim's per-row random streams, ported from `core/random.py` in
//! ActivitySim 1.6.0 (`Random` and `SimpleChannel`).
//!
//! ActivitySim gives every row of every chooser table (households, persons,
//! tours, joint tour participants, trips) its own NumPy `RandomState` stream.
//! Within a step, a row's stream is seeded with
//!
//! ```text
//! row_seed = (base_seed + hash32(channel) + hash32(step) + row_id) mod 2^32
//! ```
//!
//! (`core/random.py:107-109`), and an `offset` counts how far into that stream
//! earlier calls in the step have gone. Every draw call reseeds the row's
//! generator, discards `offset` doubles, draws, and then advances `offset`.
//!
//! The offset counts *calls' nominal sizes*, not words consumed:
//!
//! - `random_for_ids(n)` consumes `n` doubles and advances `n`.
//! - `normal_*` with `size` advances `size` (or 1), although the polar method
//!   consumes an even, variable number of doubles (`core/random.py:587-591`).
//! - `choice_for_ids(population, size)` advances `size`, although NumPy shuffles
//!   the whole population with 32-bit words (`core/random.py:641-646`).
//!
//! So after a normal or choice call, the next call in the same step starts at
//! a position in the stream that may overlap draws already used. This port
//! reproduces that exactly; it is how ActivitySim behaves.
//!
//! The API works on channel names and slices of row IDs in table order, not on
//! data frames. ActivitySim finds the channel from the data frame's index
//! name; the mapping in `prototype_mtc` is `household_id` to `households`,
//! `person_id` to `persons`, `tour_id` to `tours`, `participant_id` to
//! `joint_tour_participants`, and `trip_id` to `trips`.

use std::collections::{BTreeMap, HashMap};

use super::numpy::{NumpyError, RandomState};
use crate::hash::hash32;
use crate::math;

/// Errors from stream bookkeeping. ActivitySim raises or asserts in each case.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamError {
    /// A draw or global stream was requested outside a step.
    NoStep,
    /// `begin_step` while another step is active (`core/random.py:723-724`).
    StepActive { active: String },
    /// `end_step` or `reset_offsets_for_step` named a different step.
    StepMismatch { active: String, given: String },
    /// `set_base_seed` after a step began or a channel was added (`core/random.py:850-853`).
    BaseSeedTooLate,
    /// No channel by this name (ActivitySim's `TableIndexError`).
    UnknownChannel(String),
    /// A row ID that the channel does not hold (a pandas `KeyError`).
    UnknownRow { channel: String, id: i64 },
    /// A row ID listed twice where rows must be unique (`core/random.py:196`).
    DuplicateRow { channel: String, id: i64 },
    /// `add_channel` extending a channel with an ID it already holds (`core/random.py:146`).
    OverlappingDomain { channel: String, id: i64 },
    /// A per-row parameter whose length does not match the rows.
    ParamLength {
        name: &'static str,
        expected: usize,
        got: usize,
    },
    /// A per-row parameter where only a scalar is meaningful.
    ParamNotScalar { name: &'static str },
    /// A stable alternative position outside `[0, n_total_alts)`.
    AltPositionOutOfRange {
        position: usize,
        n_total_alts: usize,
    },
    /// A distribution parameter NumPy rejects.
    Numpy(NumpyError),
}

impl std::fmt::Display for StreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StreamError::NoStep => write!(f, "no step is active"),
            StreamError::StepActive { active } => write!(f, "already in step {active}"),
            StreamError::StepMismatch { active, given } => {
                write!(f, "step {given} does not match the active step {active}")
            }
            StreamError::BaseSeedTooLate => {
                write!(f, "Can only call set_base_seed before the first step.")
            }
            StreamError::UnknownChannel(c) => write!(f, "no channel named '{c}'"),
            StreamError::UnknownRow { channel, id } => {
                write!(f, "channel '{channel}' has no row {id}")
            }
            StreamError::DuplicateRow { channel, id } => {
                write!(f, "row {id} appears twice for channel '{channel}'")
            }
            StreamError::OverlappingDomain { channel, id } => {
                write!(f, "channel '{channel}' already holds row {id}")
            }
            StreamError::ParamLength {
                name,
                expected,
                got,
            } => {
                write!(f, "{name} has {got} values for {expected} rows")
            }
            StreamError::ParamNotScalar { name } => write!(f, "{name} must be a scalar here"),
            StreamError::AltPositionOutOfRange {
                position,
                n_total_alts,
            } => {
                write!(
                    f,
                    "stable alternative position {position} is outside [0, {n_total_alts})"
                )
            }
            StreamError::Numpy(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for StreamError {}

impl From<NumpyError> for StreamError {
    fn from(e: NumpyError) -> Self {
        StreamError::Numpy(e)
    }
}

/// A distribution parameter: one value for every row, or one value per row.
#[derive(Clone, Copy, Debug)]
pub enum Param<'a> {
    Scalar(f64),
    PerRow(&'a [f64]),
}

impl Param<'_> {
    fn check(&self, name: &'static str, rows: usize) -> Result<(), StreamError> {
        match self {
            Param::Scalar(_) => Ok(()),
            Param::PerRow(v) if v.len() == rows => Ok(()),
            Param::PerRow(v) => Err(StreamError::ParamLength {
                name,
                expected: rows,
                got: v.len(),
            }),
        }
    }

    #[inline]
    fn at(&self, i: usize) -> f64 {
        match self {
            Param::Scalar(x) => *x,
            Param::PerRow(v) => v[i],
        }
    }
}

/// `lognormal_for_df(..., scale=True)` turns the mean and standard deviation
/// of the lognormal distribution into the parameters of the underlying normal
/// (`core/random.py:1188-1193`, repeated in `core/assign.py:332-335`):
///
/// ```text
/// x = 1 + sd^2 / mean^2;  mu = ln(mean / sqrt(x));  sigma = sqrt(ln(x))
/// ```
///
/// The operations run in the same order as the Python. A zero mean gives a
/// non-finite result, as it does in ActivitySim.
pub fn lognormal_params_from_moments(mean: f64, sd: f64) -> (f64, f64) {
    let x = 1.0 + ((sd * sd) / (mean * mean));
    let mu = math::ln(mean / math::sqrt(x));
    let sigma = math::sqrt(math::ln(x));
    (mu, sigma)
}

/// One lognormal value from a standard normal draw `z`: `exp(z * sigma + mu)`,
/// the expression in `rng_lognormal` (`core/assign.py:336`) and in broadcast
/// `lognormal_for_df` (`core/random.py:1137, 1197`). NumPy's non-broadcast
/// `lognormal` computes `exp(mu + sigma * z)`, which is the same IEEE result.
#[inline]
pub fn lognormal_from_standard(z: f64, mu: f64, sigma: f64) -> f64 {
    math::exp(z * sigma + mu)
}

/// The random stream state of one table: a seed and an offset for each row.
#[derive(Clone, Debug)]
pub struct Channel {
    name: String,
    base_seed: u32,
    channel_seed: u32,
    step_seed: Option<u32>,
    ids: Vec<i64>,
    index: HashMap<i64, usize>,
    offsets: Vec<u64>,
}

impl Channel {
    fn new(name: &str, base_seed: u32) -> Self {
        Channel {
            name: name.to_string(),
            base_seed,
            channel_seed: hash32(name),
            step_seed: None,
            ids: Vec::new(),
            index: HashMap::new(),
            offsets: Vec::new(),
        }
    }

    /// Channel name, for example `persons`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// `hash32(name)`.
    pub fn channel_seed(&self) -> u32 {
        self.channel_seed
    }

    /// Row IDs in the order they were added.
    pub fn ids(&self) -> &[i64] {
        &self.ids
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Doubles to skip before the row's next draw in this step.
    pub fn offset(&self, id: i64) -> Option<u64> {
        self.index.get(&id).map(|&i| self.offsets[i])
    }

    /// The row's seed in the current step, or `None` outside a step or for an
    /// unknown row. Python computes `(base + channel + step + id) % 2^32` in
    /// int64 arithmetic with a floor modulo; because 2^64 is a multiple of
    /// 2^32, wrapping u32 addition of the same terms gives the same residue
    /// for every ID, negative ones included.
    pub fn row_seed(&self, id: i64) -> Option<u32> {
        let step_seed = self.step_seed?;
        self.index
            .contains_key(&id)
            .then(|| self.seed_for(step_seed, id))
    }

    #[inline]
    fn seed_for(&self, step_seed: u32, id: i64) -> u32 {
        self.base_seed
            .wrapping_add(self.channel_seed)
            .wrapping_add(step_seed)
            .wrapping_add(id as u32)
    }

    /// `extend_domain` (`core/random.py:116-147`). New rows start at offset 0.
    fn extend(&mut self, ids: &[i64]) -> Result<(), StreamError> {
        let mut seen = HashMap::with_capacity(ids.len());
        for &id in ids {
            if self.index.contains_key(&id) {
                return Err(StreamError::OverlappingDomain {
                    channel: self.name.clone(),
                    id,
                });
            }
            if seen.insert(id, ()).is_some() {
                return Err(StreamError::DuplicateRow {
                    channel: self.name.clone(),
                    id,
                });
            }
        }
        for &id in ids {
            self.index.insert(id, self.ids.len());
            self.ids.push(id);
            self.offsets.push(0);
        }
        Ok(())
    }

    /// `begin_step` (`core/random.py:149-167`): new seeds, offsets back to 0.
    fn begin_step(&mut self, step_seed: u32) {
        self.step_seed = Some(step_seed);
        self.offsets.iter_mut().for_each(|o| *o = 0);
    }

    /// `end_step` (`core/random.py:169-175`).
    fn end_step(&mut self) {
        self.step_seed = None;
        self.offsets.iter_mut().for_each(|o| *o = 0);
    }

    /// Positions of `ids` in this channel. With `unique`, a repeated ID is an
    /// error, as `_generators_for_df` asserts (`core/random.py:196`).
    fn positions(&self, ids: &[i64], unique: bool) -> Result<Vec<usize>, StreamError> {
        let mut pos = Vec::with_capacity(ids.len());
        let mut used = if unique {
            vec![false; self.ids.len()]
        } else {
            Vec::new()
        };
        for &id in ids {
            let &p = self.index.get(&id).ok_or_else(|| StreamError::UnknownRow {
                channel: self.name.clone(),
                id,
            })?;
            if unique {
                if used[p] {
                    return Err(StreamError::DuplicateRow {
                        channel: self.name.clone(),
                        id,
                    });
                }
                used[p] = true;
            }
            pos.push(p);
        }
        Ok(pos)
    }

    /// `_generators_for_df` (`core/random.py:177-210`): for each row in order,
    /// reseed the shared generator with the row seed (which clears the cached
    /// normal), skip `offset` doubles, and hand it to `draw`. Then advance
    /// every row's offset by `advance`.
    fn for_each_row(
        &mut self,
        positions: &[usize],
        advance: u64,
        mut draw: impl FnMut(usize, &mut RandomState),
    ) -> Result<(), StreamError> {
        let step_seed = self.step_seed.ok_or(StreamError::NoStep)?;
        let mut prng = RandomState::new(0);
        for (row, &p) in positions.iter().enumerate() {
            prng.seed(self.seed_for(step_seed, self.ids[p]));
            let offset = self.offsets[p];
            if offset != 0 {
                prng.skip_doubles(offset);
            }
            draw(row, &mut prng);
        }
        for &p in positions {
            self.offsets[p] += advance;
        }
        Ok(())
    }
}

/// ActivitySim's `Random`: the set of channels, the active step, and the
/// step's global stream.
#[derive(Clone, Debug, Default)]
pub struct Random {
    base_seed: u32,
    channels: BTreeMap<String, Channel>,
    step: Option<String>,
    global_rng: Option<RandomState>,
}

impl Random {
    /// A generator with base seed 0 and no channels.
    pub fn new() -> Self {
        Self::default()
    }

    /// `set_base_seed(seed)` (`core/random.py:830-862`). Allowed only before
    /// the first step and before any channel exists. ActivitySim's `None`
    /// (an unrepeatable seed) is not offered.
    pub fn set_base_seed(&mut self, seed: u32) -> Result<(), StreamError> {
        if self.step.is_some() || !self.channels.is_empty() {
            return Err(StreamError::BaseSeedTooLate);
        }
        self.base_seed = seed;
        Ok(())
    }

    pub fn base_seed(&self) -> u32 {
        self.base_seed
    }

    /// The active step, if any.
    pub fn step_name(&self) -> Option<&str> {
        self.step.as_deref()
    }

    /// `begin_step` (`core/random.py:712-735`): seed the global stream with
    /// `[base_seed, hash32(step)]` and reseed every channel for the step.
    pub fn begin_step(&mut self, step: &str) -> Result<(), StreamError> {
        if let Some(active) = &self.step {
            return Err(StreamError::StepActive {
                active: active.clone(),
            });
        }
        let step_seed = hash32(step);
        self.global_rng = Some(RandomState::from_array(&[self.base_seed, step_seed]));
        for channel in self.channels.values_mut() {
            channel.begin_step(step_seed);
        }
        self.step = Some(step.to_string());
        Ok(())
    }

    /// `end_step` (`core/random.py:737-757`). Without an active step this does
    /// nothing, as in ActivitySim (a step may have been aborted).
    pub fn end_step(&mut self, step: &str) -> Result<(), StreamError> {
        let Some(active) = &self.step else {
            return Ok(());
        };
        if active != step {
            return Err(StreamError::StepMismatch {
                active: active.clone(),
                given: step.to_string(),
            });
        }
        for channel in self.channels.values_mut() {
            channel.end_step();
        }
        self.step = None;
        self.global_rng = None;
        Ok(())
    }

    /// `add_channel` (`core/random.py:761-800`): create a channel for the
    /// row IDs, or extend an existing one with new, disjoint IDs. Rows added
    /// during a step get seeds for that step and start at offset 0.
    pub fn add_channel(&mut self, name: &str, ids: &[i64]) -> Result<(), StreamError> {
        if let Some(channel) = self.channels.get_mut(name) {
            return channel.extend(ids);
        }
        let mut channel = Channel::new(name, self.base_seed);
        channel.step_seed = self.step.as_deref().map(hash32);
        channel.extend(ids)?;
        self.channels.insert(name.to_string(), channel);
        Ok(())
    }

    /// `drop_channel` (`core/random.py:802-828`). Returns whether it existed.
    pub fn drop_channel(&mut self, name: &str) -> bool {
        self.channels.remove(name).is_some()
    }

    /// A channel's state, for inspection.
    pub fn channel(&self, name: &str) -> Option<&Channel> {
        self.channels.get(name)
    }

    /// Current channel names in deterministic order, including any
    /// channels created directly through the random stream interface.
    pub fn channel_names(&self) -> impl Iterator<Item = &str> {
        self.channels.keys().map(String::as_str)
    }

    fn channel_mut(&mut self, name: &str) -> Result<&mut Channel, StreamError> {
        self.channels
            .get_mut(name)
            .ok_or_else(|| StreamError::UnknownChannel(name.to_string()))
    }

    fn require_step(&self) -> Result<(), StreamError> {
        if self.step.is_none() {
            Err(StreamError::NoStep)
        } else {
            Ok(())
        }
    }

    /// `reset_offsets_for_step` (`core/random.py:679-692`).
    pub fn reset_offsets_for_step(&mut self, step: &str) -> Result<(), StreamError> {
        match &self.step {
            Some(active) if active == step => {}
            Some(active) => {
                return Err(StreamError::StepMismatch {
                    active: active.clone(),
                    given: step.to_string(),
                });
            }
            None => return Err(StreamError::NoStep),
        }
        for channel in self.channels.values_mut() {
            channel.offsets.iter_mut().for_each(|o| *o = 0);
        }
        Ok(())
    }

    /// `reset_offsets_for_df` (`core/random.py:694-710`): offsets back to 0
    /// for these rows. Used by location choice between shadow-pricing passes.
    pub fn reset_offsets(&mut self, channel: &str, ids: &[i64]) -> Result<(), StreamError> {
        let c = self.channel_mut(channel)?;
        let positions = c.positions(ids, false)?;
        for p in positions {
            c.offsets[p] = 0;
        }
        Ok(())
    }

    /// `get_global_rng` (`core/random.py:864-884`): one stream for the whole
    /// step, seeded with `[base_seed, hash32(step)]`. Successive uses continue
    /// the same stream. `core/simulate.py:87-93` samples rows with it.
    pub fn global_rng(&mut self) -> Result<&mut RandomState, StreamError> {
        self.global_rng.as_mut().ok_or(StreamError::NoStep)
    }

    /// `get_external_rng` (`core/random.py:886-894`): a fresh stream seeded
    /// with `[base_seed, hash32(one_off_step)]`, independent of the step.
    pub fn external_rng(&self, one_off_step: &str) -> RandomState {
        RandomState::from_array(&[self.base_seed, hash32(one_off_step)])
    }

    /// Household sampling as in `abm/tables/households.py:58-77`: when
    /// `total > sample_size > 0`, the positions (in input-file order) of the
    /// households to keep, from `choice(total, sample_size, replace=False)` on
    /// the external stream `sample_households`. Otherwise every position.
    /// The trace-household substitution in that file is not included.
    pub fn sample_households(&self, total: usize, sample_size: usize) -> Vec<usize> {
        if total > sample_size && sample_size > 0 {
            self.external_rng("sample_households")
                .choice_without_replacement(total, sample_size)
                .expect("sample size is below the total")
                .into_iter()
                .map(|i| i as usize)
                .collect()
        } else {
            (0..total).collect()
        }
    }

    /// `random_for_df(df, n)` (`core/random.py:212-251, 896-937`): `n`
    /// uniforms in [0, 1) per row, row-major (`ids.len() * n` values).
    /// Advances each row's offset by `n`.
    pub fn random_for_ids(
        &mut self,
        channel: &str,
        ids: &[i64],
        n: usize,
    ) -> Result<Vec<f64>, StreamError> {
        self.require_step()?;
        let c = self.channel_mut(channel)?;
        let positions = c.positions(ids, true)?;
        let mut out = vec![0.0; ids.len() * n];
        c.for_each_row(&positions, n as u64, |row, prng| {
            prng.random_sample_fill(&mut out[row * n..(row + 1) * n]);
        })?;
        Ok(out)
    }

    /// `random_for_df_stable_alt_positions` (`core/random.py:253-300, 939-989`):
    /// draw `n_total_alts` uniforms per row and keep those at `positions`,
    /// row-major. Advances each row's offset by `n_total_alts`.
    pub fn random_for_ids_stable_alt_positions(
        &mut self,
        channel: &str,
        ids: &[i64],
        positions: &[usize],
        n_total_alts: usize,
    ) -> Result<Vec<f64>, StreamError> {
        if let Some(&bad) = positions.iter().find(|&&p| p >= n_total_alts) {
            return Err(StreamError::AltPositionOutOfRange {
                position: bad,
                n_total_alts,
            });
        }
        self.require_step()?;
        let c = self.channel_mut(channel)?;
        let rows = c.positions(ids, true)?;
        let k = positions.len();
        let mut out = vec![0.0; ids.len() * k];
        let mut buf = vec![0.0; n_total_alts];
        c.for_each_row(&rows, n_total_alts as u64, |row, prng| {
            prng.random_sample_fill(&mut buf);
            for (j, &p) in positions.iter().enumerate() {
                out[row * k + j] = buf[p];
            }
        })?;
        Ok(out)
    }

    /// Non-broadcast `normal_for_df(df, mu, sigma, size)`
    /// (`core/random.py:525-593, 1139-1141`): per row,
    /// `normal(loc=mu[i], scale=sigma[i], size)`. With `size` of `None` there
    /// is one value per row; with `Some(k)`, `k` values per row, row-major.
    /// Advances each row's offset by `size` (or 1), whatever the polar method
    /// actually consumed.
    pub fn normal_for_ids(
        &mut self,
        channel: &str,
        ids: &[i64],
        mu: Param,
        sigma: Param,
        size: Option<usize>,
    ) -> Result<Vec<f64>, StreamError> {
        self.require_step()?;
        mu.check("mu", ids.len())?;
        sigma.check("sigma", ids.len())?;
        for i in 0..ids.len() {
            let s = sigma.at(i);
            if !s.is_nan() && s.is_sign_negative() {
                return Err(NumpyError::NegativeParameter {
                    name: "scale",
                    value: s,
                }
                .into());
            }
        }
        let c = self.channel_mut(channel)?;
        let positions = c.positions(ids, true)?;
        let k = size.unwrap_or(1);
        let mut out = vec![0.0; ids.len() * k];
        c.for_each_row(&positions, k as u64, |row, prng| {
            let (m, s) = (mu.at(row), sigma.at(row));
            for v in &mut out[row * k..(row + 1) * k] {
                *v = m + s * prng.standard_normal();
            }
        })?;
        Ok(out)
    }

    /// Broadcast `normal_for_df(df, mu, sigma, broadcast=True, size)`
    /// (`core/random.py:1127-1137`). `ids` may repeat (for example a chooser
    /// once per sampled alternative). Standard normals are drawn once per
    /// distinct ID, in order of first appearance, then copied to every
    /// occurrence and transformed as `z * sigma + mu`. Offsets advance once
    /// per distinct ID.
    ///
    /// With `size` of `Some(k)` the result has `k` values per entry of `ids`,
    /// row-major, and `mu` and `sigma` must be scalars: pandas would broadcast
    /// a per-row array across the `k` columns, not down the rows.
    pub fn normal_broadcast(
        &mut self,
        channel: &str,
        ids: &[i64],
        mu: Param,
        sigma: Param,
        size: Option<usize>,
    ) -> Result<Vec<f64>, StreamError> {
        self.require_step()?;
        if size.is_some() {
            if matches!(mu, Param::PerRow(_)) {
                return Err(StreamError::ParamNotScalar { name: "mu" });
            }
            if matches!(sigma, Param::PerRow(_)) {
                return Err(StreamError::ParamNotScalar { name: "sigma" });
            }
        }
        mu.check("mu", ids.len())?;
        sigma.check("sigma", ids.len())?;
        let k = size.unwrap_or(1);

        // df.index.unique(): distinct IDs in order of first appearance.
        let mut first: HashMap<i64, usize> = HashMap::with_capacity(ids.len());
        let mut unique = Vec::new();
        let slot: Vec<usize> = ids
            .iter()
            .map(|&id| {
                *first.entry(id).or_insert_with(|| {
                    unique.push(id);
                    unique.len() - 1
                })
            })
            .collect();

        let c = self.channel_mut(channel)?;
        let positions = c.positions(&unique, true)?;
        let mut z = vec![0.0; unique.len() * k];
        // The channel draws normal(loc=0, scale=1): 0 + 1 * gauss.
        c.for_each_row(&positions, k as u64, |row, prng| {
            for v in &mut z[row * k..(row + 1) * k] {
                *v = 0.0 + 1.0 * prng.standard_normal();
            }
        })?;

        let mut out = vec![0.0; ids.len() * k];
        for (i, &u) in slot.iter().enumerate() {
            let (m, s) = (mu.at(i), sigma.at(i));
            for j in 0..k {
                out[i * k + j] = z[u * k + j] * s + m;
            }
        }
        Ok(out)
    }

    /// The block of standard normals that ActivitySim 1.6 draws for an
    /// annotation spec that contains `rng.lognormal_for_df(df, ...)`
    /// expressions (`core/assign.py:310-341`): `normal_for_df(df,
    /// broadcast=True, size=n_randoms)`, one column per rewritten expression,
    /// in spec order. Row-major, `ids.len() * n_randoms` values; column `j` of
    /// row `i` is at `i * n_randoms + j`. Offsets advance by `n_randoms` per
    /// distinct ID. Turn column `j` into lognormal values with
    /// [`lognormal_from_standard`] (after [`lognormal_params_from_moments`]
    /// when the expression says `scale=True`).
    pub fn standard_normal_block(
        &mut self,
        channel: &str,
        ids: &[i64],
        n_randoms: usize,
    ) -> Result<Vec<f64>, StreamError> {
        // ActivitySim passes the defaults mu=0, sigma=1 as Python ints.
        self.normal_broadcast(
            channel,
            ids,
            Param::Scalar(0.0),
            Param::Scalar(1.0),
            Some(n_randoms),
        )
    }

    /// `lognormal_for_df(df, mu, sigma, broadcast, scale)`
    /// (`core/random.py:1145-1204`), called directly rather than through the
    /// `assign.py` rewrite. One value per entry of `ids`.
    ///
    /// - `scale`: `mu` and `sigma` are the lognormal's own mean and standard
    ///   deviation, converted by [`lognormal_params_from_moments`].
    /// - `broadcast`: as [`normal_broadcast`](Self::normal_broadcast), then
    ///   `exp`; `ids` may repeat.
    /// - otherwise: per row `lognormal(mean=mu[i], sigma=sigma[i])`; `ids` must
    ///   be unique and `sigma` non-negative.
    ///
    /// Offsets advance by 1 per (distinct) row.
    pub fn lognormal_for_ids(
        &mut self,
        channel: &str,
        ids: &[i64],
        mu: Param,
        sigma: Param,
        broadcast: bool,
        scale: bool,
    ) -> Result<Vec<f64>, StreamError> {
        mu.check("mu", ids.len())?;
        sigma.check("sigma", ids.len())?;
        let converted: Option<(Vec<f64>, Vec<f64>)> = if scale {
            let n = match (mu, sigma) {
                (Param::Scalar(_), Param::Scalar(_)) => 1,
                _ => ids.len(),
            };
            let (m, s): (Vec<f64>, Vec<f64>) = (0..n)
                .map(|i| lognormal_params_from_moments(mu.at(i), sigma.at(i)))
                .unzip();
            Some((m, s))
        } else {
            None
        };
        let (mu, sigma) = match &converted {
            Some((m, s)) if m.len() == 1 => (Param::Scalar(m[0]), Param::Scalar(s[0])),
            Some((m, s)) => (Param::PerRow(m), Param::PerRow(s)),
            None => (mu, sigma),
        };
        if broadcast {
            let mut v = self.normal_broadcast(channel, ids, mu, sigma, None)?;
            v.iter_mut().for_each(|x| *x = math::exp(*x));
            Ok(v)
        } else {
            self.require_step()?;
            for i in 0..ids.len() {
                let s = sigma.at(i);
                if !s.is_nan() && s.is_sign_negative() {
                    return Err(NumpyError::NegativeParameter {
                        name: "sigma",
                        value: s,
                    }
                    .into());
                }
            }
            let c = self.channel_mut(channel)?;
            let positions = c.positions(ids, true)?;
            let mut out = vec![0.0; ids.len()];
            c.for_each_row(&positions, 1, |row, prng| {
                out[row] = math::exp(mu.at(row) + sigma.at(row) * prng.standard_normal());
            })?;
            Ok(out)
        }
    }

    /// `choice_for_df(df, a, size, replace=False)` (`core/random.py:595-648,
    /// 1206-1256`): per row, `choice(population, size, replace=False)`,
    /// concatenated (`ids.len() * size` positions in `[0, population)`).
    /// ActivitySim passes `a = np.arange(population)` (`core/logit.py:853`),
    /// so positions and values coincide. Advances each row's offset by
    /// `size`, although the shuffle consumed far more of the stream.
    pub fn choice_for_ids(
        &mut self,
        channel: &str,
        ids: &[i64],
        population: usize,
        size: usize,
    ) -> Result<Vec<i64>, StreamError> {
        self.require_step()?;
        if population == 0 && size != 0 {
            return Err(NumpyError::EmptyPopulation.into());
        }
        if size > population {
            return Err(NumpyError::SampleLargerThanPopulation { population, size }.into());
        }
        let c = self.channel_mut(channel)?;
        let positions = c.positions(ids, true)?;
        let mut out = Vec::with_capacity(ids.len() * size);
        c.for_each_row(&positions, size as u64, |_, prng| {
            let sample = prng
                .choice_without_replacement(population, size)
                .expect("sizes checked above");
            out.extend_from_slice(&sample);
        })?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ActivitySim's own unit test vectors, `core/test/test_random.py:37-83`
    /// (printed there to 7 decimals).
    #[test]
    fn activitysim_test_channel_vectors() {
        let mut rng = Random::new();
        rng.begin_step("test_step").unwrap();
        rng.add_channel("persons", &[1, 2, 3, 4, 5]).unwrap();
        rng.add_channel("households", &[1, 2, 3, 4, 5]).unwrap();
        let close = |got: &[f64], want: &[f64]| {
            assert_eq!(got.len(), want.len());
            for (g, w) in got.iter().zip(want) {
                assert!((g - w).abs() < 1.5e-7, "{got:?} vs {want:?}");
            }
        };
        let r = rng.random_for_ids("persons", &[1, 2, 3, 4, 5], 1).unwrap();
        close(&r, &[0.1733218, 0.1255693, 0.7384256, 0.3485183, 0.9012387]);
        let r = rng.random_for_ids("persons", &[1, 2, 3, 4, 5], 1).unwrap();
        close(&r, &[0.9105223, 0.5718418, 0.7222742, 0.9062284, 0.3929369]);
        rng.end_step("test_step").unwrap();
        rng.begin_step("test_step2").unwrap();
        let r = rng
            .random_for_ids("households", &[1, 2, 3, 4, 5], 1)
            .unwrap();
        close(&r, &[0.417278, 0.2994774, 0.8653719, 0.4429748, 0.5101697]);
        rng.end_step("test_step2").unwrap();
    }

    #[test]
    fn global_stream_matches_test_basic() {
        // core/test/test_random.py:14-23.
        let mut rng = Random::new();
        rng.set_base_seed(0).unwrap();
        rng.begin_step("test_step").unwrap();
        let x = rng.global_rng().unwrap().random_sample();
        assert!((x - 0.8994663).abs() < 1.5e-7, "{x}");
        assert_eq!(rng.set_base_seed(1), Err(StreamError::BaseSeedTooLate));
    }

    #[test]
    fn bookkeeping_errors() {
        let mut rng = Random::new();
        rng.add_channel("persons", &[1, 2]).unwrap();
        assert_eq!(
            rng.random_for_ids("persons", &[1], 1),
            Err(StreamError::NoStep)
        );
        rng.begin_step("s").unwrap();
        assert!(matches!(
            rng.begin_step("t"),
            Err(StreamError::StepActive { .. })
        ));
        assert!(matches!(
            rng.random_for_ids("persons", &[1, 1], 1),
            Err(StreamError::DuplicateRow { .. })
        ));
        assert!(matches!(
            rng.random_for_ids("persons", &[3], 1),
            Err(StreamError::UnknownRow { .. })
        ));
        assert!(matches!(
            rng.add_channel("persons", &[2, 3]),
            Err(StreamError::OverlappingDomain { .. })
        ));
        assert!(matches!(
            rng.random_for_ids("tours", &[1], 1),
            Err(StreamError::UnknownChannel(_))
        ));
        assert!(matches!(
            rng.end_step("t"),
            Err(StreamError::StepMismatch { .. })
        ));
        // A failed call leaves offsets alone.
        assert_eq!(rng.channel("persons").unwrap().offset(1), Some(0));
        rng.end_step("s").unwrap();
        rng.end_step("s").unwrap();
    }

    #[test]
    fn lognormal_paths_agree() {
        // Broadcast and non-broadcast lognormal use the same draws and the
        // same arithmetic, so they agree bit for bit on unique IDs.
        let ids = [10, 20, 30];
        let mus = [0.5, -1.0, 2.0];
        let sigmas = [0.25, 1.5, 0.0];
        let mut a = Random::new();
        a.begin_step("s").unwrap();
        a.add_channel("tours", &ids).unwrap();
        let mut b = a.clone();
        let x = a
            .lognormal_for_ids(
                "tours",
                &ids,
                Param::PerRow(&mus),
                Param::PerRow(&sigmas),
                false,
                false,
            )
            .unwrap();
        let y = b
            .lognormal_for_ids(
                "tours",
                &ids,
                Param::PerRow(&mus),
                Param::PerRow(&sigmas),
                true,
                false,
            )
            .unwrap();
        assert_eq!(
            x.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            y.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
    }
}
