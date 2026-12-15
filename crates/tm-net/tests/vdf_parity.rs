//! BPR travel time and derivative against AequilibraE 1.7.2 on a grid of
//! parameters and volume-to-capacity ratios, including zero flow.
//! Criterion: `tolerances::VDF`.

mod common;

use common::{SF, SOURCE, concat_f64, explain};
use tm_net::vdf::{bpr, delta_bpr};
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{compare_f64, tolerances};

#[test]
fn bpr_grid() {
    let t = Table::read(&format!("{SF}/vdf/bpr_grid.csv"));
    let (alpha, beta, cap, t0, flow) = (
        t.f64("alpha"),
        t.f64("beta"),
        t.f64("capacity"),
        t.f64("fftime"),
        t.f64("flow"),
    );
    let n = t.len();
    let mut time = vec![0.0; n];
    let mut deriv = vec![0.0; n];
    bpr(&mut time, &flow, &cap, &t0, &alpha, &beta);
    delta_bpr(&mut deriv, &flow, &cap, &t0, &alpha, &beta);
    let zero_flow_rows = flow.iter().filter(|&&f| f == 0.0).count();
    assert!(zero_flow_rows > 0, "the grid must include zero flow");

    let parts = vec![
        ("time".to_string(), time, t.f64("time")),
        ("derivative".to_string(), deriv, t.f64("derivative")),
    ];
    let (a, e) = concat_f64(&parts);
    let cmp = compare_f64(&a, &e, tolerances::VDF);
    if !cmp.passed() {
        explain(&parts, tolerances::VDF);
    }
    check(
        SOURCE,
        "BPR values and derivatives",
        "Grid: 6 (alpha, beta) pairs x 3 capacities x 3 free-flow times x 16 v/c ratios",
        &cmp,
        &format!(
            "{n} time and {n} derivative values; {zero_flow_rows} zero-flow rows, where the derivative is the free-flow time"
        ),
    );
}
