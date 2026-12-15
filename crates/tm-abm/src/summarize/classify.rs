//! ActivitySim 1.6.0 `abm/models/summarize.py:64-230`, BSD-3-Clause.
//! Native classifications. Interval construction follows pandas 2.3.2
//! `core/reshape/tile.py:_nbins_to_bins,_format_labels,_round_frac`.
//!
//! pandas BSD 3-Clause License
//!
//! Copyright (c) 2008-2011, AQR Capital Management, LLC, Lambda Foundry, Inc.
//! and PyData Development Team. All rights reserved.
//! Copyright (c) 2011-2023, Open source contributors.
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions are met:
//! * Redistributions of source code must retain the above copyright notice,
//!   this list of conditions and the following disclaimer.
//! * Redistributions in binary form must reproduce the above copyright notice,
//!   this list of conditions and the following disclaimer in the documentation
//!   and/or other materials provided with the distribution.
//! * Neither the name of the copyright holder nor the names of its contributors
//!   may be used to endorse or promote products derived from this software
//!   without specific prior written permission.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
//! AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
//! IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
//! ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE
//! LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
//! CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
//! SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
//! INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
//! CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
//! ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
//! POSSIBILITY OF SUCH DAMAGE.
use super::{Cell, SummaryTable as Data, operations::series};
use crate::{Error, Result};

pub(super) const DEFAULT: &str = "{left:,.2f} - {right:,.2f}";
pub(super) const MONEY: &str = "${left:,.2f} - ${right:,.2f}";
const MAX_BINS: usize = 100_000;

fn numbers(d: &Data) -> Result<Vec<f64>> {
    if !d.series {
        return Err(Error::new(
            "summary classification requires a numeric Series",
        ));
    }
    let v = d
        .rows
        .iter()
        .map(|r| r[0].number())
        .collect::<Result<Vec<_>>>()?;
    if v.iter().any(|x| x.is_infinite()) {
        return Err(Error::new(
            "summary classification cannot classify infinite values",
        ));
    }
    Ok(v)
}

pub(super) fn minimum(d: &Data) -> Result<f64> {
    numbers(d)?
        .into_iter()
        .filter(|x| x.is_finite())
        .reduce(f64::min)
        .ok_or_else(|| Error::new("summary classification needs finite values"))
}

pub(super) fn format_supported(format: &str) -> Result<()> {
    if ![DEFAULT, MONEY, "{rank}"].contains(&format) {
        return Err(Error::new(format!(
            "unsupported summary label_format {format:?}"
        )));
    }
    Ok(())
}

// NumPy around uses ties-to-even after scaling. pandas _round_frac uses
// significant decimal digits below 1, decimal places above 1.
fn rounded(x: f64, precision: i32) -> f64 {
    if x == 0. || !x.is_finite() {
        return x;
    }
    let digits = if x.trunc() == 0. {
        let mut a = x.abs();
        let mut exponent = 0;
        while a < 1. && exponent > -324 {
            a *= 10.;
            exponent -= 1;
        }
        -exponent - 1 + precision
    } else {
        precision
    };
    let factor = 10_f64.powi(digits);
    if !factor.is_finite() || !(x * factor).is_finite() {
        return x;
    }
    (x * factor).round_ties_even() / factor
}

fn interval_bounds(breaks: &[f64]) -> Result<Vec<f64>> {
    if breaks.is_empty()
        || breaks.len() > MAX_BINS + 1
        || breaks.iter().any(|x| !x.is_finite())
        || breaks.windows(2).any(|w| w[0] >= w[1])
    {
        return Err(Error::new(
            "summary classification requires bounded strictly increasing finite breaks",
        ));
    }
    // pandas accepts one break, yielding zero intervals and all missing codes.
    if breaks.len() == 1 {
        return Ok(breaks.to_vec());
    }
    for precision in 3..20 {
        let mut b = breaks
            .iter()
            .map(|&x| rounded(x, precision))
            .collect::<Vec<_>>();
        if b.windows(2).all(|w| w[0] < w[1]) {
            b[0] -= 10_f64.powi(-precision);
            return Ok(b);
        }
    }
    Err(Error::new(
        "summary classification interval precision is unsupported",
    ))
}

fn bound(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    let s = format!("{x:.2}");
    let (whole, fraction) = s.split_once('.').expect("fixed decimal");
    let (sign, digits) = whole.strip_prefix('-').map_or(("", whole), |d| ("-", d));
    let mut out = sign.to_string();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    format!("{out}.{fraction}")
}

pub(super) fn cut(d: &Data, breaks: &[f64], labels: Option<&[Cell]>, format: &str) -> Result<Data> {
    let v = numbers(d)?;
    format_supported(format)?;
    let bounds = interval_bounds(breaks)?;
    let unique_labels = labels.map(|labels| {
        labels
            .iter()
            .cloned()
            .map(|c| super::operations::Key(vec![c]))
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    });
    if let Some(labels) = labels
        && (labels.len() + 1 != breaks.len()
            || labels.iter().any(Cell::missing)
            || unique_labels != Some(labels.len()))
    {
        return Err(Error::new(
            "summary manual breaks needs one unique nonmissing label per interval",
        ));
    }
    let codes = v
        .iter()
        .map(|&x| {
            if breaks.len() == 1 || x.is_nan() || x < breaks[0] || x > breaks[breaks.len() - 1] {
                return None;
            }
            Some(breaks.partition_point(|&b| b < x).saturating_sub(1))
        })
        .collect::<Vec<_>>();
    let mut observed = codes.iter().flatten().copied().collect::<Vec<_>>();
    observed.sort_unstable();
    observed.dedup();
    let missing = codes.iter().any(Option::is_none);
    let values = codes
        .into_iter()
        .map(|code| {
            if let Some(labels) = labels {
                return code.map_or(Cell::Null, |i| labels[i].clone());
            }
            if format == "{rank}" {
                return code.map_or_else(
                    || Cell::Text("nan".into()),
                    |i| {
                        let rank = observed.binary_search(&i).expect("observed interval") + 1;
                        if missing {
                            Cell::Text(format!("{rank}.0"))
                        } else {
                            Cell::Int(rank as i64)
                        }
                    },
                );
            }
            let (left, right) = code.map_or((f64::NAN, f64::NAN), |i| (bounds[i], bounds[i + 1]));
            let dollar = if format == MONEY { "$" } else { "" };
            Cell::Text(format!(
                "{dollar}{} - {dollar}{}",
                bound(left),
                bound(right)
            ))
        })
        .collect();
    let mut out = series(
        d.index.clone(),
        d.index_names.clone(),
        values,
        d.name.clone(),
    );
    if let Some(labels) = labels {
        out.categories.insert(0, labels.to_vec());
    }
    // construct_bin_labels builds a fresh unnamed Series, while manual labels
    // return pd.cut directly and preserve the source name and categorical dtype.
    if labels.is_none() {
        out.name = None;
    }
    Ok(out)
}

pub(super) fn spaced(d: &Data, lower: f64, interval: f64, format: &str) -> Result<Data> {
    if format == "{rank}" {
        return Err(Error::new(
            "unsupported summary spaced_intervals rank labels",
        ));
    }
    let v = numbers(d)?;
    let max = v
        .into_iter()
        .filter(|x| x.is_finite())
        .reduce(f64::max)
        .ok_or_else(|| Error::new("summary spaced_intervals needs finite values"))?;
    let end = max + interval;
    let count = ((end - lower) / interval).ceil();
    if !lower.is_finite()
        || !interval.is_finite()
        || interval <= 0.
        || !end.is_finite()
        || !count.is_finite()
        || !(1. ..=(MAX_BINS + 1) as f64).contains(&count)
    {
        return Err(Error::new(
            "summary spaced_intervals has invalid or excessive breaks",
        ));
    }
    // np.arange computes its effective floating step as (start + step)-start.
    let delta = (lower + interval) - lower;
    if delta <= 0. {
        return Err(Error::new(
            "summary spaced_intervals step is not representable",
        ));
    }
    let breaks = (0..count as usize)
        .map(|i| lower + i as f64 * delta)
        .collect::<Vec<_>>();
    cut(d, &breaks, None, format)
}

pub(super) fn equal(d: &Data, bins: usize, format: &str) -> Result<Data> {
    if format == "{rank}" {
        return Err(Error::new(
            "unsupported summary equal_intervals rank labels",
        ));
    }
    if bins == 0 || bins > MAX_BINS {
        return Err(Error::new("summary equal_intervals bins outside 1..100000"));
    }
    let v = numbers(d)?;
    let mut min = v
        .iter()
        .copied()
        .filter(|x| x.is_finite())
        .reduce(f64::min)
        .ok_or_else(|| Error::new("summary equal_intervals needs finite values"))?;
    let mut max = v
        .iter()
        .copied()
        .filter(|x| x.is_finite())
        .reduce(f64::max)
        .unwrap();
    let constant = min == max;
    if constant {
        let adjustment = if min == 0. { 0.001 } else { min.abs() * 0.001 };
        min -= adjustment;
        max += adjustment;
    }
    let step = (max - min) / bins as f64;
    let mut breaks = (0..=bins)
        .map(|i| min + i as f64 * step)
        .collect::<Vec<_>>();
    breaks[bins] = max;
    if !constant {
        breaks[0] -= (max - min) * 0.001;
    }
    cut(d, &breaks, None, format)
}

pub(super) fn quantiles(d: &Data, bins: usize, format: &str) -> Result<Data> {
    format_supported(format)?;
    if bins == 0 || bins > 10000 {
        return Err(Error::new("summary quantiles bins outside 1..10000"));
    }
    numbers(d)?;
    let positions =
        super::sort::positions(&d.rows.iter().map(|r| r[0].clone()).collect::<Vec<_>>())?;
    let n = positions
        .iter()
        .filter(|&&i| !d.rows[i][0].missing())
        .count();
    if n < 2 {
        return Err(Error::new(
            "summary quantiles requires at least two nonmissing values",
        ));
    }
    let ranks = series(
        positions.iter().map(|&i| d.index[i].clone()).collect(),
        d.index_names.clone(),
        (0..positions.len())
            .map(|i| {
                if i < n {
                    Cell::Float(i as f64 + 1.)
                } else {
                    Cell::Null
                }
            })
            .collect(),
        None,
    );
    // qcut operates on rank(method='first'), not on the income boundaries.
    let step = 1. / bins as f64;
    let breaks = (0..=bins)
        .map(|i| {
            let q = if i == bins { 1. } else { i as f64 * step };
            // pandas quantile uses NumPy's linear interpolation with its alternate
            // upper-end formulation for fractions >= 0.5.
            let virtual_index = (n as f64 - 1.) * q;
            let lo = virtual_index.floor();
            let fraction = virtual_index - lo;
            if fraction >= 0.5 {
                lo + 2. - (1. - fraction)
            } else {
                lo + 1. + fraction
            }
        })
        .collect::<Vec<_>>();
    cut(&ranks, &breaks, None, format)
}
