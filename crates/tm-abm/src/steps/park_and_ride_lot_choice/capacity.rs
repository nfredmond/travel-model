//! Single-process rules from ActivitySim 1.6.0
//! `abm/models/util/park_and_ride_capacity.py:25-101,252-476`.

use std::collections::{BTreeMap, BTreeSet};

use tm_choice::MatrixRef;
use tm_choice::logit::draw_and_make_choices;
use tm_core::table::Table;

use crate::config::ModelSettings;
use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;

use super::{integer, numeric};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResampleStrategy {
    Latest,
    Random,
}

impl ResampleStrategy {
    pub fn from_settings(settings: &ModelSettings) -> Result<Self> {
        match settings
            .opt_str("RESAMPLE_STRATEGY")?
            .as_deref()
            .unwrap_or("latest")
        {
            "latest" => Ok(Self::Latest),
            "random" => Ok(Self::Random),
            other => bail!("RESAMPLE_STRATEGY {other:?} must be latest or random"),
        }
    }
}

/// Snapshot before resampled tours leave lots. No last-pass tally is implied.
#[derive(Clone, Debug)]
pub struct CapacitySnapshot {
    pub zone_ids: Vec<i64>,
    pub capacities: Vec<i64>,
    pub occupancies: Vec<i64>,
    pub capacitated: Vec<bool>,
}

/// Capacity state preserves land-use order. Occupancy counts only newly
/// simulated park-and-ride modes, retaining occupants from earlier passes.
#[derive(Clone, Debug)]
pub struct Capacity {
    pub zone_ids: Vec<i64>,
    pub capacities: Vec<i64>,
    pub occupancies: Vec<i64>,
    pub capacitated_zones: BTreeSet<i64>,
    pub tolerance: f64,
    pub strategy: ResampleStrategy,
    pub modes: Vec<String>,
    pub snapshots: Vec<CapacitySnapshot>,
    modes_configured: bool,
    choices: Vec<(i64, i64, i64)>,
}

impl Capacity {
    /// `scale_pnr_capacity`: mode of household sample rates, smallest mode
    /// on ties; ceil, clip lower=0, NaN=0. Infinite capacity is an error.
    pub fn new(land: &Table, households: &Table, settings: &ModelSettings) -> Result<Self> {
        let rates = numeric(households, "sample_rate")?;
        let mut rates: Vec<_> = rates.into_iter().filter(|x| !x.is_nan()).collect();
        rates.sort_by(f64::total_cmp);
        let mut mode = None;
        let mut best = 0;
        let mut i = 0;
        while i < rates.len() {
            let mut j = i + 1;
            while j < rates.len() && rates[j] == rates[i] {
                j += 1;
            }
            if j - i > best {
                mode = Some(rates[i]);
                best = j - i;
            }
            i = j;
        }
        let rate = mode.ok_or_else(|| Error::new("sample_rate has no mode"))?;
        let spaces = numeric(land, &settings.req_str("LANDUSE_PNR_SPACES_COLUMN")?)?;
        let capacities = spaces
            .iter()
            .map(|s| {
                let value = (s * rate).ceil();
                if value.is_nan() || value <= 0.0 {
                    return Ok(0);
                }
                if !value.is_finite() || value >= i64::MAX as f64 {
                    bail!("scaled lot capacity is outside int64");
                }
                Ok(value as i64)
            })
            .collect::<Result<Vec<_>>>()?;
        let tolerance = settings.opt_f64("ACCEPTED_TOLERANCE")?.unwrap_or(0.95);
        if !tolerance.is_finite() {
            bail!("ACCEPTED_TOLERANCE must be finite");
        }
        // Upstream :77-80 checks this only when tallying choices. An enabled
        // single-pass loop scales capacity but never needs a mode filter.
        let modes_configured = settings
            .get("PARK_AND_RIDE_MODES")
            .is_some_and(|v| !v.is_null());
        Ok(Self {
            zone_ids: land.index().to_vec(),
            capacities,
            occupancies: vec![0; land.len()],
            capacitated_zones: BTreeSet::new(),
            tolerance,
            strategy: ResampleStrategy::from_settings(settings)?,
            modes: settings.str_list("PARK_AND_RIDE_MODES")?,
            snapshots: Vec::new(),
            modes_configured,
            choices: Vec::new(),
        })
    }

    /// `set_choices`: tally park-and-ride modes only. Unknown lot IDs,
    /// including -1, are absent from the land-use tally, matching reindex.
    pub fn set_choices(&mut self, choices: &Table) -> Result<()> {
        if !self.modes_configured {
            bail!("PARK_AND_RIDE_MODES must be set in model settings");
        }
        let modes = crate::tours::table::labels(choices.column("tour_mode")?, "tour_mode")?;
        let lots = integer(choices, "pnr_zone_id")?;
        let starts = integer(choices, "start")?;
        self.choices.clear();
        for (row, mode) in modes.iter().enumerate() {
            if mode.as_ref().is_some_and(|m| self.modes.contains(m)) {
                let id = lots[row];
                if let Some(z) = self.zone_ids.iter().position(|&zone| zone == id) {
                    self.occupancies[z] += 1;
                }
                self.choices.push((choices.index()[row], id, starts[row]));
            }
        }
        Ok(())
    }

    /// `determine_capacitated_pnr_zones`: zero-capacity zones are ignored;
    /// `occupancy >= ceil(capacity * tolerance)` marks full lots.
    pub fn determine_capacitated_zones(&mut self) -> CapacitySnapshot {
        let flags = self
            .capacities
            .iter()
            .zip(&self.occupancies)
            .map(|(&cap, &occ)| cap > 0 && occ as f64 >= (cap as f64 * self.tolerance).ceil())
            .collect::<Vec<_>>();
        self.capacitated_zones = self
            .zone_ids
            .iter()
            .zip(&flags)
            .filter_map(|(&id, &full)| full.then_some(id))
            .collect();
        let snapshot = CapacitySnapshot {
            zone_ids: self.zone_ids.clone(),
            capacities: self.capacities.clone(),
            occupancies: self.occupancies.clone(),
            capacitated: flags,
        };
        self.snapshots.push(snapshot.clone());
        snapshot
    }

    /// `select_new_choosers`: latest uses descending start and ascending ID
    /// ties. Random draws for every current occupant of a flagged lot,
    /// including probability-zero rows, in the previous mode-result order.
    /// Returns selected choosers in original chooser order and removes them
    /// from occupancy. Full flags retain the pre-removal snapshot.
    pub fn select_new_choosers(&mut self, p: &mut Pipeline, choosers: &Table) -> Result<Table> {
        self.determine_capacitated_zones();
        let local: BTreeSet<_> = choosers.index().iter().copied().collect();
        let mut candidates = self
            .choices
            .iter()
            .copied()
            .filter(|(id, lot, _)| local.contains(id) && self.capacitated_zones.contains(lot))
            .collect::<Vec<_>>();
        let by_zone: BTreeMap<_, _> = self
            .zone_ids
            .iter()
            .enumerate()
            .map(|(i, &id)| (id, i))
            .collect();
        let mut selected = BTreeSet::new();
        match self.strategy {
            ResampleStrategy::Latest => {
                candidates.sort_by_key(|&(id, lot, start)| (lot, std::cmp::Reverse(start), id));
                let mut ranks = BTreeMap::<i64, i64>::new();
                for (id, lot, _) in candidates {
                    let rank = ranks.entry(lot).or_default();
                    *rank += 1;
                    let z = by_zone[&lot];
                    if *rank <= self.occupancies[z] - self.capacities[z] {
                        selected.insert(id);
                    }
                }
            }
            ResampleStrategy::Random => {
                if !candidates.is_empty() {
                    let ids = candidates.iter().map(|r| r.0).collect::<Vec<_>>();
                    let probabilities = candidates
                        .iter()
                        .flat_map(|&(_, lot, _)| {
                            let z = by_zone[&lot];
                            let rate = ((self.occupancies[z] - self.capacities[z]) as f64
                                / self.occupancies[z] as f64)
                                .clamp(0.0, 1.0);
                            [1.0 - rate, rate]
                        })
                        .collect::<Vec<_>>();
                    let channel = p.channel_for_index(choosers.index_name())?.to_string();
                    let probs = MatrixRef::new(&probabilities, ids.len(), 2)
                        .map_err(|e| Error::new(e.to_string()))?;
                    let (result, _) =
                        draw_and_make_choices(p.rng_mut(), &channel, &ids, probs, false, false)
                            .map_err(|e| Error::new(e.to_string()))?;
                    for (&id, &choice) in ids.iter().zip(&result.choices) {
                        if choice == 1 {
                            selected.insert(id);
                        }
                    }
                }
            }
        }
        for &(id, lot, _) in &self.choices {
            if selected.contains(&id) {
                self.occupancies[by_zone[&lot]] -= 1;
            }
        }
        Ok(choosers.take(
            &choosers
                .index()
                .iter()
                .enumerate()
                .filter_map(|(i, id)| selected.contains(id).then_some(i))
                .collect::<Vec<_>>(),
        ))
    }
}
