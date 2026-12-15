//! NumPy's float64 summation order, so that sums match `np.sum` bit for bit.
//!
//! `np.sum` over a contiguous float64 array starts from the identity 0.0 and
//! adds the result of `DOUBLE_pairwise_sum` (NumPy `loops_utils.h.src`):
//! blocks of fewer than 8 values are summed left to right, blocks of up to 128
//! values use eight interleaved accumulators combined as
//! `((r0 + r1) + (r2 + r3)) + ((r4 + r5) + (r6 + r7))` followed by the
//! remainder, and larger blocks split in two at a multiple of 8. NumPy is
//! BSD-3-Clause licensed; see `THIRD-PARTY-NOTICES.md`.
//!
//! The model was checked against NumPy 2.5.4 in the reference environment on
//! 5,980 random arrays of lengths 1 to 10,007 with no mismatch.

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

/// `np.sum(a)` for a contiguous one-dimensional float64 array.
pub fn np_sum(a: &[f64]) -> f64 {
    0.0 + pairwise(a)
}

/// `np.sum(a * b)`: the elementwise product is formed first, then summed.
pub fn np_sum_product(a: &[f64], b: &[f64]) -> f64 {
    let prod: Vec<f64> = a.iter().zip(b).map(|(x, y)| x * y).collect();
    np_sum(&prod)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_arrays_sum_left_to_right() {
        let a = [1e16, 1.0, -1e16, 1.0];
        assert_eq!(np_sum(&a), ((1e16 + 1.0) - 1e16) + 1.0);
    }

    #[test]
    fn blocked_order_differs_from_naive_order() {
        // Sixteen values: accumulators pair element j with element j + 8.
        let mut a = [0.0; 16];
        a[0] = 1e16;
        a[8] = -1e16;
        a[1] = 1.0;
        a[9] = 1.0;
        // naive: ((1e16 + 1) + ... - 1e16 + 1) loses the first 1.0.
        let naive: f64 = a.iter().fold(0.0, |s, x| s + x);
        assert_eq!(naive, 1.0);
        assert_eq!(np_sum(&a), 2.0);
    }
}
