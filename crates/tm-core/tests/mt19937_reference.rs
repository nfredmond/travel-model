//! MT19937 against the published reference output.
//!
//! `tests/data/mt19937ar.out` is the output of `mt19937ar.c` (Matsumoto and
//! Nishimura, 2002/1/26), downloaded from
//! http://www.math.sci.hiroshima-u.ac.jp/m-mat/MT/MT2002/CODES/mt19937ar.out
//! and distributed under the notice in `licenses/MT19937-BSD-3-Clause.txt`.
//! The program seeds with `init_by_array({0x123, 0x234, 0x345, 0x456})` and
//! prints 1000 `genrand_int32()` values, then 1000 `genrand_real2()` values
//! (`genrand_int32() / 2^32`) to 8 decimals.

use tm_core::rng::Mt19937;

fn reference() -> (Vec<u32>, Vec<String>) {
    let text = include_str!("data/mt19937ar.out");
    let (ints, reals) = text
        .split_once("1000 outputs of genrand_real2()")
        .expect("two sections");
    let ints: Vec<u32> = ints
        .lines()
        .skip(1)
        .flat_map(str::split_whitespace)
        .map(|s| s.parse().expect("integer"))
        .collect();
    let reals: Vec<String> = reals.split_whitespace().map(str::to_string).collect();
    (ints, reals)
}

#[test]
fn init_by_array_matches_mt19937ar_out() {
    let (ints, reals) = reference();
    assert_eq!(ints.len(), 1000);
    assert_eq!(reals.len(), 1000);
    let mut mt = Mt19937::from_array(&[0x123, 0x234, 0x345, 0x456]);
    let got: Vec<u32> = (0..1000).map(|_| mt.next_u32()).collect();
    let first_diff = got.iter().zip(&ints).position(|(a, b)| a != b);
    assert_eq!(first_diff, None, "first differing genrand_int32 output");
    for (k, expected) in reals.iter().enumerate() {
        let x = f64::from(mt.next_u32()) * (1.0 / 4_294_967_296.0);
        assert_eq!(&format!("{x:.8}"), expected, "genrand_real2 output {k}");
    }
}
