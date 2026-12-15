//! Parking sample simulation, including ragged samples and alternative-ID EET.
//! ActivitySim, Copyright (c) Zephyr Foundation, BSD-3-Clause.
//! Sources: core/interaction_sample_simulate.py:104-467, core/logit.py:609-748.

use crate::config::CoefficientMatrix;
use crate::error::{Error, Result, bail};
use crate::location::frames::{
    drop_unused_columns, is_monotonic_increasing, join_sampled_alternatives,
};
use crate::location::sample::{eval_interaction_utilities, record_failed_rows, spec_expressions};
use crate::pipeline::Pipeline;
use std::rc::Rc;
use tm_expr::{Frame, Value};

#[derive(Clone, Debug, Default)]
pub struct ParkingSimulation {
    pub chooser_ids: Vec<i64>,
    pub sample_chooser_ids: Vec<i64>,
    pub alternative_ids: Vec<i64>,
    pub choices: Vec<i64>,
    pub utilities: Vec<f64>,
    /// After the zero-probability patch. EET does not calculate probabilities.
    pub probabilities: Vec<f64>,
    /// EET exposes zeros, matching upstream's compatibility return value.
    pub uniforms: Vec<f64>,
}

/// Low-level upstream parking simulation for caller-provided sparse samples.
/// The active pipeline step sets the RNG name. `land_ids` defines the complete
/// EET alternative universe, including zones filtered from the sample.
pub fn parking_destination_simulate(
    p: &mut Pipeline,
    choosers: &Frame,
    sample: &Frame,
    spec: &CoefficientMatrix,
    choice_column: &str,
    locals: &[(String, Value)],
    land_ids: &[i64],
) -> Result<ParkingSimulation> {
    let ids = &choosers.index.values;
    let sample_ids = &sample.index.values;
    if ids.is_empty() || sample.is_empty() {
        bail!("parking_location: empty interaction sample");
    }
    if !is_monotonic_increasing(ids) || !is_monotonic_increasing(sample_ids) {
        bail!("parking_location: sample and choosers must be sorted by chooser");
    }
    let mut distinct = sample_ids.clone();
    distinct.dedup();
    if &distinct != ids {
        bail!("parking_location: sample does not cover exactly the choosers");
    }
    let alts = sample
        .column(choice_column)
        .and_then(|c| c.to_i64())
        .ok_or_else(|| Error::new("parking choice column must be integer"))?;
    let expressions = spec_expressions(spec);
    let chooser_frame = drop_unused_columns(choosers, &expressions, locals, &[])?;
    let alt_frame = drop_unused_columns(sample, &expressions, locals, &["tdd"])?;
    let frame = Rc::new(join_sampled_alternatives(&alt_frame, &chooser_frame)?);
    let utilities = eval_interaction_utilities(p, spec, frame, locals)?;
    let channel = p
        .channel_for_index(choosers.index.name.as_deref().unwrap_or(""))?
        .to_string();
    let mut out = ParkingSimulation {
        chooser_ids: ids.clone(),
        sample_chooser_ids: sample_ids.clone(),
        alternative_ids: alts.clone(),
        utilities,
        ..Default::default()
    };
    use crate::eet;
    let counts = tm_choice::sampled_choice::sample_counts(sample_ids)
        .map_err(|e| Error::new(e.to_string()))?;
    let k = *counts.iter().max().unwrap();
    let mut padded = vec![-999.; ids.len() * k];
    let mut numbers = vec![eet::MASKED_ALT_ID; ids.len() * k];
    let mut offsets = Vec::new();
    let mut at = 0;
    for (r, &n) in counts.iter().enumerate() {
        offsets.push(at);
        padded[r * k..r * k + n].copy_from_slice(&out.utilities[at..at + n]);
        numbers[r * k..r * k + n].copy_from_slice(&alts[at..at + n]);
        at += n;
    }
    if eet::enabled(p)? {
        let failed = eet::validate_utils(&mut padded, k, true);
        let zero: Vec<_> = (0..ids.len())
            .filter(|&r| {
                tm_choice::numsum::np_row_sum(&padded[r * k..(r + 1) * k])
                    <= k as f64 * eet::util_unavailable()
            })
            .collect();
        for &r in &zero {
            padded[r * k] = eet::UTIL_LARGE_ENOUGH;
        }
        let context = eet::AltsContext::from_ids(land_ids)
            .ok_or_else(|| Error::new("parking EET requires land-use IDs"))?;
        let made = eet::make_choices_utility_based_mnl(
            p,
            &channel,
            ids,
            &padded,
            k,
            Some(eet::AltNumbers {
                numbers: &numbers,
                n_rands: context.n_alts_to_cover_max_id(),
            }),
            false,
            vec![failed],
            "parking_location",
        )?;
        eet::record_failed(p, "parking_location", &made.failed, choosers)?;
        for (r, &pos) in made.positions.iter().enumerate() {
            if pos >= counts[r] {
                bail!("parking_location: selected sparse padding");
            }
            out.choices.push(alts[offsets[r] + pos]);
        }
        for r in zero {
            out.choices[r] = -1;
        }
        out.uniforms = vec![0.; ids.len()];
    } else {
        use tm_choice::logit::{ProbsOptions, draw_and_make_choices, utils_to_probs};
        use tm_choice::matrix::{MatrixRef, pandas_row_sum};
        let skip = p.skip_failed_choices()?;
        // core/interaction_sample_simulate.py:381-434: validate probabilities
        // BEFORE consuming the chooser's uniform, including on error paths.
        let result = utils_to_probs(
            MatrixRef::new(&padded, ids.len(), k).map_err(|e| Error::new(e.to_string()))?,
            ProbsOptions {
                allow_zero_probs: true,
                overflow_protection: false,
                ..Default::default()
            },
            skip,
        )
        .map_err(|e| Error::new(e.to_string()))?;
        record_failed_rows(p, "parking_location", &result.failed, choosers)?;
        out.probabilities = result.probs;
        let zero: Vec<_> = (0..ids.len())
            .filter(|&r| pandas_row_sum(&out.probabilities[r * k..(r + 1) * k]) == 0.0)
            .collect();
        for &r in &zero {
            out.probabilities[r * k] = 1.;
        }
        let (made, rands) = draw_and_make_choices(
            p.rng_mut(),
            &channel,
            ids,
            MatrixRef::new(&out.probabilities, ids.len(), k)
                .map_err(|e| Error::new(e.to_string()))?,
            false,
            skip,
        )
        .map_err(|e| Error::new(e.to_string()))?;
        record_failed_rows(p, "parking_location", &made.failed, choosers)?;
        out.uniforms = rands;
        for (r, &pos) in made.choices.iter().enumerate() {
            let pos = if skip { pos.max(0) } else { pos } as usize;
            if pos >= counts[r] {
                bail!("parking_location: selected sparse padding");
            }
            out.choices.push(alts[offsets[r] + pos]);
        }
        for r in zero {
            out.choices[r] = -1;
        }
    }
    Ok(out)
}
