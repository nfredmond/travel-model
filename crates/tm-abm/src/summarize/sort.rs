//! Scalar simulation of the four-lane argsort used by NumPy 2.2.6
//! on AVX2. Fixed lane order makes the result independent of Rust's CPU.
//! Behavioral reference: Intel x86-simd-sort, commit
//! 9a1b616d5cd4eaf49f7664fb86ccc1d18bad2b8d,
//! src/xss-network-keyvaluesort.hpp:254-287,328-351,398-552;
//! src/xss-common-argsort.h:292-502,579-605;
//! src/avx2-emu-funcs.hpp:114-139,376-397.
//! https://github.com/intel/x86-simd-sort/tree/9a1b616d5cd4eaf49f7664fb86ccc1d18bad2b8d/src
//! NumPy v2.2.6 numpy/_core/src/npysort/x86_simd_argsort.dispatch.cpp:9-15
//! dispatches to that implementation. The private fallback module simulates
//! the reference wheel's MSVC std::sort when the Intel depth budget expires.
//!
//! BSD 3-Clause License
//!
//! Copyright (c) 2022, Intel. All rights reserved.
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions are met:
//!
//! 1. Redistributions of source code must retain the above copyright notice,
//!    this list of conditions and the following disclaimer.
//! 2. Redistributions in binary form must reproduce the above copyright notice,
//!    this list of conditions and the following disclaimer in the documentation
//!    and/or other materials provided with the distribution.
//! 3. Neither the name of the copyright holder nor the names of its contributors
//!    may be used to endorse or promote products derived from this software
//!    without specific prior written permission.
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

mod fallback;

use super::Cell;
use crate::{Error, Result};

#[derive(Clone, Copy)]
struct Lane {
    position: usize,
}
type Register = [Lane; 4];

/// Sort finite numeric positions through the pinned AVX2 argsort, then append
/// missing rows in input order, as pandas core/sorting.py:nargsort does.
pub(super) fn positions(values: &[Cell]) -> Result<Vec<usize>> {
    for v in values {
        if matches!(v, Cell::Bool(_)) {
            return Err(Error::new(
                "summary quantile boolean values require NumPy boolean-sort parity",
            ));
        }
        let n = v.number()?;
        if n.is_infinite() {
            return Err(Error::new(
                "summary quantile infinite values require sorting parity",
            ));
        }
    }
    let present: Vec<usize> = (0..values.len())
        .filter(|&i| !values[i].missing())
        .collect();
    let mut missing: Vec<usize> = (0..values.len()).filter(|&i| values[i].missing()).collect();
    let mut positions = present;
    if !positions.is_empty() {
        let budget = 2 * positions.len().ilog2();
        argsort(values, &mut positions, budget)?;
    }
    positions.append(&mut missing);
    Ok(positions)
}

/// Intel xss-common-argsort.h:471-502,604-605, pinned commit above.
/// The reference wheel uses MSVC 19.29 when the SIMD depth budget expires.
fn argsort(values: &[Cell], positions: &mut [usize], budget: u32) -> Result<()> {
    if positions.len() <= 1 {
        return Ok(());
    }
    if budget == 0 {
        fallback::sort(values, positions);
        return Ok(());
    }
    if positions.len() <= 256 {
        network(values, positions);
        return Ok(());
    }
    // get_pivot_64bit:451-461 uses the upper median of four spaced keys.
    let stride = (positions.len() - 1) / 4;
    let mut sample = [1, 2, 3, 4].map(|i| positions[i * stride]);
    sample.sort_by(|&a, &b| values[a].cmp(&values[b]));
    let pivot = sample[2];
    let (split, smallest, biggest) = partition(values, positions, pivot);
    let (low, high) = positions.split_at_mut(split);
    if values[pivot] != values[smallest] {
        argsort(values, low, budget - 1)?;
    }
    if values[pivot] != values[biggest] {
        argsort(values, high, budget - 1)?;
    }
    Ok(())
}

/// Intel xss-common-argsort.h:292-420 (num_unroll=4). All callers have
/// more than 256 keys, above its 128-key non-unrolled partition threshold.
fn partition(values: &[Cell], positions: &mut [usize], pivot: usize) -> (usize, usize, usize) {
    let mut left = 0;
    let mut right = positions.len();
    let mut smallest = pivot;
    let mut biggest = pivot;
    for _ in 0..positions.len() % 16 {
        let key = positions[left];
        extrema(values, key, &mut smallest, &mut biggest);
        if values[key].cmp(&values[pivot]).is_lt() {
            left += 1;
        } else {
            right -= 1;
            positions.swap(left, right);
        }
    }
    let first: [usize; 16] = positions[left..left + 16].try_into().unwrap();
    let last: [usize; 16] = positions[right - 16..right].try_into().unwrap();
    let mut l_store = left;
    let mut r_end = right;
    left += 16;
    right -= 16;
    while left != right {
        let batch: [usize; 16] = if r_end - right < left - l_store {
            right -= 16;
            positions[right..right + 16].try_into().unwrap()
        } else {
            let batch = positions[left..left + 16].try_into().unwrap();
            left += 16;
            batch
        };
        store_batch(
            values,
            positions,
            &batch,
            pivot,
            &mut l_store,
            &mut r_end,
            &mut smallest,
            &mut biggest,
        );
    }
    store_batch(
        values,
        positions,
        &first,
        pivot,
        &mut l_store,
        &mut r_end,
        &mut smallest,
        &mut biggest,
    );
    store_batch(
        values,
        positions,
        &last,
        pivot,
        &mut l_store,
        &mut r_end,
        &mut smallest,
        &mut biggest,
    );
    debug_assert_eq!(l_store, r_end);
    (l_store, smallest, biggest)
}

fn extrema(values: &[Cell], key: usize, smallest: &mut usize, biggest: &mut usize) {
    if values[key].cmp(&values[*smallest]).is_lt() {
        *smallest = key;
    }
    if values[key].cmp(&values[*biggest]).is_gt() {
        *biggest = key;
    }
}

#[allow(clippy::too_many_arguments)] // Mirrors the partition's two stores and extrema.
fn store_batch(
    values: &[Cell],
    positions: &mut [usize],
    batch: &[usize; 16],
    pivot: usize,
    l_store: &mut usize,
    r_end: &mut usize,
    smallest: &mut usize,
    biggest: &mut usize,
) {
    for reg in batch.as_chunks::<4>().0 {
        let mut permuted = [0; 4];
        let mut low = 0;
        let mut high = 4;
        for &key in reg {
            extrema(values, key, smallest, biggest);
            // avx2-emu-funcs.hpp:114-139 packs low lanes forward and high
            // lanes backward; :376-397 stores the entire register twice.
            if values[key].cmp(&values[pivot]).is_lt() {
                permuted[low] = key;
                low += 1;
            } else {
                high -= 1;
                permuted[high] = key;
            }
        }
        positions[*l_store..*l_store + 4].copy_from_slice(&permuted);
        positions[*r_end - 4..*r_end].copy_from_slice(&permuted);
        *l_store += low;
        *r_end -= 4 - low;
    }
}

fn network(values: &[Cell], positions: &mut [usize]) {
    let size = positions.len().div_ceil(4).next_power_of_two();
    let max = Lane {
        position: usize::MAX,
    };
    let cmp = |a: Lane, b: Lane| match (a.position, b.position) {
        (usize::MAX, usize::MAX) => std::cmp::Ordering::Equal,
        (usize::MAX, _) => std::cmp::Ordering::Greater,
        (_, usize::MAX) => std::cmp::Ordering::Less,
        (a, b) => values[a].cmp(&values[b]),
    };
    let shuffle = |reg: &mut Register, p: [usize; 4], mask: [bool; 4]| {
        let original = *reg;
        for i in 0..4 {
            let other = original[p[i]];
            let order = cmp(original[i], other);
            if (!mask[i] && order.is_gt()) || (mask[i] && order.is_lt()) {
                reg[i] = other;
            }
        }
    };
    let coex = |regs: &mut Vec<Register>, a: usize, b: usize| {
        for j in 0..4 {
            if cmp(regs[a][j], regs[b][j]).is_gt() {
                let tmp = regs[a][j];
                regs[a][j] = regs[b][j];
                regs[b][j] = tmp;
            }
        }
    };
    let aa = [false, true, false, true];
    let cc = [false, false, true, true];
    let mut regs = vec![[max; 4]; size];
    for (j, &p) in positions.iter().enumerate() {
        regs[j / 4][j % 4] = Lane { position: p };
    }
    for r in &mut regs {
        shuffle(r, [1, 0, 3, 2], aa);
        shuffle(r, [3, 2, 1, 0], cc);
        shuffle(r, [1, 0, 3, 2], aa);
    }
    let mut width = 2;
    while width <= size {
        for start in (0..size).step_by(width) {
            for i in 0..width / 2 {
                let high = start + width - i - 1;
                regs[high].reverse();
                coex(&mut regs, start + i, high);
                regs[high].reverse();
            }
            let mut n = width / 2;
            while n >= 2 {
                for j in (start..start + width).step_by(n) {
                    for i in 0..n / 2 {
                        coex(&mut regs, j + i, j + i + n / 2);
                    }
                }
                n /= 2;
            }
            for r in &mut regs[start..start + width] {
                shuffle(r, [2, 3, 0, 1], cc);
                shuffle(r, [1, 0, 3, 2], aa);
            }
        }
        width *= 2;
    }
    let sorted: Vec<usize> = regs
        .into_iter()
        .flatten()
        .take(positions.len())
        .map(|l| l.position)
        .collect();
    positions.copy_from_slice(&sorted);
}
