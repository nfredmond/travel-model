//! NumPy's float64 summation order, so that row sums match NumPy bit for bit.
//!
//! Ported from NumPy v2.2.6, `DOUBLE_pairwise_sum` in
//! `numpy/_core/src/umath/loops_utils.h.src`.
//! Copyright (c) 2005-2024, NumPy Developers. BSD 3-Clause license; the text
//! is in `licenses/NumPy-BSD-3-Clause.txt`. The same routine is ported in
//! `crates/tm-net/src/numsum.rs`; this crate keeps its own copy because it
//! depends only on `tm-core`.
//!
//! `arr.sum(axis=1)` on a row-contiguous (C-order) float64 array reduces each
//! row with the pairwise sum: blocks of fewer than 8 values left to right,
//! blocks of up to 128 values in eight interleaved accumulators combined as
//! `((r0 + r1) + (r2 + r3)) + ((r4 + r5) + (r6 + r7))` and then the
//! remainder, larger blocks split in two at a multiple of 8. A column-major
//! array is summed left to right instead. In the reference run every one of
//! the 315 `utils_to_probs` calls reproduces bit for bit under NumPy with the
//! C-order reduction and only 46,170 of 88,093 probabilities with the
//! column-major one, so the row-contiguous order is the one to match.

const PW_BLOCKSIZE: usize = 128;

fn pairwise(a: &[f64]) -> f64 {
    let n = a.len();
    if n < 8 {
        let mut res = 0.0;
        for &x in a {
            res += x;
        }
        res
    } else if n <= PW_BLOCKSIZE {
        let mut r = [a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7]];
        let mut i = 8;
        while i < n - (n % 8) {
            for (j, rj) in r.iter_mut().enumerate() {
                *rj += a[i + j];
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        while i < n {
            res += a[i];
            i += 1;
        }
        res
    } else {
        let mut n2 = n / 2;
        n2 -= n2 % 8;
        pairwise(&a[..n2]) + pairwise(&a[n2..])
    }
}

/// NumPy's sum of one contiguous float64 row: the identity 0.0 plus the
/// pairwise sum. NaN propagates.
pub fn np_row_sum(row: &[f64]) -> f64 {
    0.0 + pairwise(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_rows_sum_left_to_right() {
        let a = [1e16, 1.0, -1e16, 1.0];
        assert_eq!(np_row_sum(&a), ((1e16 + 1.0) - 1e16) + 1.0);
    }

    #[test]
    fn blocked_order_differs_from_left_to_right() {
        let mut a = [0.0; 16];
        a[0] = 1e16;
        a[8] = -1e16;
        a[1] = 1.0;
        a[9] = 1.0;
        let naive: f64 = a.iter().fold(0.0, |s, x| s + x);
        assert_eq!(naive, 1.0);
        assert_eq!(np_row_sum(&a), 2.0);
    }
}
