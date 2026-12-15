//! Volume-delay functions and their derivatives, ported from AequilibraE 1.7.2
//! `paths/vdf.py` and the kernels in `paths/cython/bpr.pyx`, `bpr2.pyx`,
//! `conical.pyx`, `inrets.pyx`, and `akcelik.pyx`.
//!
//! Every kernel fills an output array link by link from the flows, the
//! capacities, the free-flow times, and the function's own parameters, one
//! value per link. With `x = v / c`:
//!
//! - **BPR**: `t0 * (1 + alpha * x^beta)`.
//! - **BPR2**: BPR below capacity, and `t0 * (1 + alpha * x^(2 beta))` above it.
//! - **Conical** (Spiess): `t0 * (2 + sqrt(alpha^2 (1 - x)^2 + beta^2) - alpha (1 - x) - beta)`.
//! - **INRETS**: `t0 * (1.1 - alpha x) / (1.1 - x)` up to capacity, and
//!   `t0 * (1.1 - alpha) / 0.1 * x^2` above it.
//! - **Akcelik**: `t0 + length * alpha * (z + sqrt(z^2 + tau * x / c))` with `z = x - 1`.
//!
//! Upstream quirks reproduced:
//!
//! - At zero or negative flow every derivative kernel returns the free-flow
//!   time, not zero (`bpr.pyx:77-78`, `bpr2.pyx:113-114`, `conical.pyx:75-76`,
//!   `inrets.pyx:113-114`, `akcelik.pyx:94-95`).
//! - The Akcelik derivative leaves out the `length` factor that the value
//!   carries (`akcelik.pyx:88-92`), so it is the true derivative only when
//!   `length` is 1. It feeds the conjugate directions of CFW and BFW.
//! - Akcelik's `tau` is used as given; upstream's docstring says the usual
//!   factor of 8 is absorbed into it (`traffic_assignment.py:398-400`).
//!
//! Expressions keep upstream's order of operations, so the only source of a
//! last-bit difference is `pow` (see [`pow`]). `sqrt` is correctly rounded on
//! every platform.
//!
//! The BPR2 and INRETS kernels derive from code contributed to AequilibraE by
//! Arthur Evrard (`bpr2.pyx:1-30`, `inrets.pyx:1-30`), distributed with this
//! notice:
//!
//! ```text
//! Copyright (c) 2021 Arthur Evrard
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy
//! of this software and associated documentation files (the "Software"), to deal
//! in the Software without restriction, including without limitation the rights
//! to use, copy, modify, merge, publish, distribute and/or sublicense
//! copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in
//! all copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
//! THE SOFTWARE.
//!
//! Additional clause:
//!
//! Reference to the software has to be made in all documentation for
//! work developed with the software.
//! ```

/// The power function used by the BPR, BPR2, INRETS, and Akcelik kernels.
///
/// Upstream calls the C runtime's `pow` (`bpr.pyx:1`). This port calls the
/// software `pow` in `tm_core::math` instead, so the same network gives the
/// same flows on every operating system. The two can differ in the last bit,
/// which the parity tolerances allow.
#[inline]
pub fn pow(x: f64, y: f64) -> f64 {
    tm_core::math::pow(x, y)
}

#[inline]
fn sqrt(x: f64) -> f64 {
    tm_core::math::sqrt(x)
}

/// BPR travel time for every link (`bpr_cython`, `bpr.pyx:36-53`).
pub fn bpr(
    congested_time: &mut [f64],
    link_flows: &[f64],
    capacity: &[f64],
    fftime: &[f64],
    alpha: &[f64],
    beta: &[f64],
) {
    for i in 0..congested_time.len() {
        if link_flows[i] > 0.0 {
            congested_time[i] =
                fftime[i] * (1.0 + alpha[i] * pow(link_flows[i] / capacity[i], beta[i]));
        } else {
            congested_time[i] = fftime[i];
        }
    }
}

/// Derivative of BPR travel time with respect to flow (`dbpr_cython`, `bpr.pyx:59-78`).
pub fn delta_bpr(
    deltaresult: &mut [f64],
    link_flows: &[f64],
    capacity: &[f64],
    fftime: &[f64],
    alpha: &[f64],
    beta: &[f64],
) {
    for i in 0..deltaresult.len() {
        if link_flows[i] > 0.0 {
            deltaresult[i] = fftime[i]
                * (alpha[i] * beta[i] * pow(link_flows[i] / capacity[i], beta[i] - 1.0))
                / capacity[i];
        } else {
            // bpr.pyx:77-78: returns the free-flow time, not zero.
            deltaresult[i] = fftime[i];
        }
    }
}

/// BPR2 travel time (`bpr2_cython`, `bpr2.pyx:65-86`): the exponent doubles
/// above capacity (`v > c`, strictly; `bpr2.pyx:79`).
pub fn bpr2(
    congested_time: &mut [f64],
    link_flows: &[f64],
    capacity: &[f64],
    fftime: &[f64],
    alpha: &[f64],
    beta: &[f64],
) {
    for i in 0..congested_time.len() {
        if link_flows[i] > 0.0 {
            if link_flows[i] > capacity[i] {
                // bpr2.pyx:80-81
                congested_time[i] =
                    fftime[i] * (1.0 + alpha[i] * pow(link_flows[i] / capacity[i], 2.0 * beta[i]));
            } else {
                // bpr2.pyx:83-84
                congested_time[i] =
                    fftime[i] * (1.0 + alpha[i] * pow(link_flows[i] / capacity[i], beta[i]));
            }
        } else {
            congested_time[i] = fftime[i];
        }
    }
}

/// Derivative of BPR2 travel time (`dbpr2_cython`, `bpr2.pyx:92-114`).
pub fn delta_bpr2(
    deltaresult: &mut [f64],
    link_flows: &[f64],
    capacity: &[f64],
    fftime: &[f64],
    alpha: &[f64],
    beta: &[f64],
) {
    for i in 0..deltaresult.len() {
        if link_flows[i] > 0.0 {
            if link_flows[i] > capacity[i] {
                // bpr2.pyx:107-109: fftime * (alpha * 2 * beta * x^(2 beta - 1)) / capacity
                deltaresult[i] = fftime[i]
                    * (alpha[i]
                        * 2.0
                        * beta[i]
                        * pow(link_flows[i] / capacity[i], (2.0 * beta[i]) - 1.0))
                    / capacity[i];
            } else {
                // bpr2.pyx:111-112
                deltaresult[i] = fftime[i]
                    * (alpha[i] * beta[i] * pow(link_flows[i] / capacity[i], beta[i] - 1.0))
                    / capacity[i];
            }
        } else {
            // bpr2.pyx:113-114: returns the free-flow time, not zero.
            deltaresult[i] = fftime[i];
        }
    }
}

/// Conical travel time (`conical_cython`, `conical.pyx:34-55`).
pub fn conical(
    congested_time: &mut [f64],
    link_flows: &[f64],
    capacity: &[f64],
    fftime: &[f64],
    alpha: &[f64],
    beta: &[f64],
) {
    for i in 0..congested_time.len() {
        if link_flows[i] <= 0.0 {
            congested_time[i] = fftime[i];
        } else {
            // conical.pyx:52-55
            let reserve = 1.0 - link_flows[i] / capacity[i];
            let alpha_reserve = alpha[i] * reserve;
            let radical = sqrt(alpha_reserve * alpha_reserve + beta[i] * beta[i]);
            congested_time[i] = fftime[i] * (2.0 + radical - alpha_reserve - beta[i]);
        }
    }
}

/// Derivative of conical travel time (`dconical_cython`, `conical.pyx:61-81`).
pub fn delta_conical(
    deltaresult: &mut [f64],
    link_flows: &[f64],
    capacity: &[f64],
    fftime: &[f64],
    alpha: &[f64],
    beta: &[f64],
) {
    for i in 0..deltaresult.len() {
        if link_flows[i] <= 0.0 {
            // conical.pyx:75-76: returns the free-flow time, not zero.
            deltaresult[i] = fftime[i];
        } else {
            // conical.pyx:78-81
            let reserve = 1.0 - link_flows[i] / capacity[i];
            let alpha_reserve = alpha[i] * reserve;
            let radical = sqrt(alpha_reserve * alpha_reserve + beta[i] * beta[i]);
            deltaresult[i] = fftime[i] * alpha[i] * (1.0 - alpha_reserve / radical) / capacity[i];
        }
    }
}

/// INRETS travel time (`inrets_cython`, `inrets.pyx:63-85`). Above capacity
/// means `v > c`, strictly (`inrets.pyx:76`).
pub fn inrets(
    congested_time: &mut [f64],
    link_flows: &[f64],
    capacity: &[f64],
    fftime: &[f64],
    alpha: &[f64],
) {
    for i in 0..congested_time.len() {
        if link_flows[i] > 0.0 {
            if link_flows[i] > capacity[i] {
                // inrets.pyx:77-79: fftime * ((1.1 - alpha) / 0.1) * x^2
                congested_time[i] =
                    fftime[i] * ((1.1 - alpha[i]) / 0.1) * pow(link_flows[i] / capacity[i], 2.0);
            } else {
                // inrets.pyx:81-83
                congested_time[i] = fftime[i] * (1.1 - (alpha[i] * (link_flows[i] / capacity[i])))
                    / (1.1 - (link_flows[i] / capacity[i]));
            }
        } else {
            congested_time[i] = fftime[i];
        }
    }
}

/// Derivative of INRETS travel time (`dinrets_cython`, `inrets.pyx:91-114`).
pub fn delta_inrets(
    deltaresult: &mut [f64],
    link_flows: &[f64],
    capacity: &[f64],
    fftime: &[f64],
    alpha: &[f64],
) {
    for i in 0..deltaresult.len() {
        if link_flows[i] > 0.0 {
            if link_flows[i] > capacity[i] {
                // inrets.pyx:105-107: fftime * (-20 * (alpha - 1.1) * v) / c^2
                deltaresult[i] = fftime[i] * ((-20.0) * (alpha[i] - 1.1) * link_flows[i])
                    / pow(capacity[i], 2.0);
            } else {
                // inrets.pyx:109-111: fftime * (-110 * (alpha - 1) * c) / (11 c - 10 v)^2
                deltaresult[i] = fftime[i] * ((-110.0) * (alpha[i] - 1.0) * capacity[i])
                    / pow((11.0 * capacity[i]) - (10.0 * link_flows[i]), 2.0);
            }
        } else {
            // inrets.pyx:113-114: returns the free-flow time, not zero.
            deltaresult[i] = fftime[i];
        }
    }
}

/// Akcelik travel time (`akcelik_cython`, `akcelik.pyx:35-68`).
pub fn akcelik(
    congested_time: &mut [f64],
    link_flows: &[f64],
    capacity: &[f64],
    fftime: &[f64],
    alpha: &[f64],
    tau: &[f64],
    length: &[f64],
) {
    for i in 0..congested_time.len() {
        if link_flows[i] > 0.0 {
            // akcelik.pyx:55-66
            let voc = link_flows[i] / capacity[i];
            let z = voc - 1.0;
            congested_time[i] =
                fftime[i] + length[i] * alpha[i] * (z + sqrt(z * z + tau[i] * voc / capacity[i]));
        } else {
            congested_time[i] = fftime[i];
        }
    }
}

/// Derivative of Akcelik travel time as upstream computes it
/// (`dakcelik_cython`, `akcelik.pyx:74-95`): without the `length` factor.
pub fn delta_akcelik(
    deltaresult: &mut [f64],
    link_flows: &[f64],
    capacity: &[f64],
    fftime: &[f64],
    alpha: &[f64],
    tau: &[f64],
) {
    for i in 0..deltaresult.len() {
        if link_flows[i] > 0.0 {
            // akcelik.pyx:88-92
            deltaresult[i] = alpha[i] * (0.5 * tau[i] - capacity[i] + link_flows[i])
                / (capacity[i]
                    * sqrt(pow(capacity[i] - link_flows[i], 2.0) + tau[i] * link_flows[i]))
                + (alpha[i] / capacity[i]);
        } else {
            // akcelik.pyx:94-95: returns the free-flow time, not zero.
            deltaresult[i] = fftime[i];
        }
    }
}

/// The volume-delay functions upstream offers (`VDF_KERNELS`, `vdf.py:15-21`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VdfFunction {
    #[default]
    Bpr,
    Bpr2,
    Conical,
    Inrets,
    Akcelik,
}

impl VdfFunction {
    /// Parse an upstream function name, ignoring case (`vdf.py:48-52`).
    pub fn from_name(name: &str) -> Option<VdfFunction> {
        match name.to_uppercase().as_str() {
            "BPR" => Some(VdfFunction::Bpr),
            "BPR2" => Some(VdfFunction::Bpr2),
            "CONICAL" => Some(VdfFunction::Conical),
            "INRETS" => Some(VdfFunction::Inrets),
            "AKCELIK" => Some(VdfFunction::Akcelik),
            _ => None,
        }
    }

    /// Upstream's lower-case name (`all_vdf_functions`, `vdf.py:23`).
    pub fn name(self) -> &'static str {
        match self {
            VdfFunction::Bpr => "bpr",
            VdfFunction::Bpr2 => "bpr2",
            VdfFunction::Conical => "conical",
            VdfFunction::Inrets => "inrets",
            VdfFunction::Akcelik => "akcelik",
        }
    }

    /// The parameters the function takes, in kernel order, with upstream's
    /// bounds `(name, minimum, maximum)` (`traffic_assignment.py:418-425`).
    pub fn parameter_bounds(self) -> &'static [(&'static str, f64, f64)] {
        match self {
            VdfFunction::Bpr | VdfFunction::Bpr2 | VdfFunction::Conical => {
                &[("alpha", 0.0, f64::INFINITY), ("beta", 1.0, f64::INFINITY)]
            }
            VdfFunction::Inrets => &[("alpha", 0.0, 1.0)],
            VdfFunction::Akcelik => &[
                ("alpha", 0.0, f64::INFINITY),
                ("tau", 0.0, f64::INFINITY),
                ("length", 0.0, f64::INFINITY),
            ],
        }
    }

    /// Travel time for every link. `params` holds one array per parameter in
    /// the order of [`VdfFunction::parameter_bounds`].
    pub fn apply(
        self,
        out: &mut [f64],
        link_flows: &[f64],
        capacity: &[f64],
        fftime: &[f64],
        params: &[Vec<f64>],
    ) {
        let p = |k: usize| params[k].as_slice();
        match self {
            VdfFunction::Bpr => bpr(out, link_flows, capacity, fftime, p(0), p(1)),
            VdfFunction::Bpr2 => bpr2(out, link_flows, capacity, fftime, p(0), p(1)),
            VdfFunction::Conical => conical(out, link_flows, capacity, fftime, p(0), p(1)),
            VdfFunction::Inrets => inrets(out, link_flows, capacity, fftime, p(0)),
            VdfFunction::Akcelik => akcelik(out, link_flows, capacity, fftime, p(0), p(1), p(2)),
        }
    }

    /// Derivative of travel time with respect to flow for every link.
    pub fn apply_derivative(
        self,
        out: &mut [f64],
        link_flows: &[f64],
        capacity: &[f64],
        fftime: &[f64],
        params: &[Vec<f64>],
    ) {
        let p = |k: usize| params[k].as_slice();
        match self {
            VdfFunction::Bpr => delta_bpr(out, link_flows, capacity, fftime, p(0), p(1)),
            VdfFunction::Bpr2 => delta_bpr2(out, link_flows, capacity, fftime, p(0), p(1)),
            VdfFunction::Conical => delta_conical(out, link_flows, capacity, fftime, p(0), p(1)),
            VdfFunction::Inrets => delta_inrets(out, link_flows, capacity, fftime, p(0)),
            // akcelik.pyx:19-29: the wrapper takes `length` and ignores it.
            VdfFunction::Akcelik => delta_akcelik(out, link_flows, capacity, fftime, p(0), p(1)),
        }
    }
}

impl VdfFunction {
    /// Every function, in [`VdfFunction::code`] order.
    pub const ALL: [VdfFunction; 5] = [
        VdfFunction::Bpr,
        VdfFunction::Bpr2,
        VdfFunction::Conical,
        VdfFunction::Inrets,
        VdfFunction::Akcelik,
    ];

    /// This port's number for the function in a per-link function field
    /// (see [`LinkVdf`]): 0 BPR, 1 BPR2, 2 conical, 3 INRETS, 4 Akcelik.
    /// AequilibraE has no such field; the numbers are this project's.
    pub fn code(self) -> u8 {
        match self {
            VdfFunction::Bpr => 0,
            VdfFunction::Bpr2 => 1,
            VdfFunction::Conical => 2,
            VdfFunction::Inrets => 3,
            VdfFunction::Akcelik => 4,
        }
    }

    /// The function for a code read from a graph field, which stores numbers
    /// as floats. `None` unless the value is exactly 0, 1, 2, 3, or 4.
    pub fn from_code(code: f64) -> Option<VdfFunction> {
        VdfFunction::ALL
            .into_iter()
            .find(|f| f64::from(f.code()) == code)
    }
}

/// The parameters a per-link run can give, in the order [`LinkVdf::new`]
/// takes them.
pub const LINK_VDF_PARAMETERS: [&str; 4] = ["alpha", "beta", "tau", "length"];

/// Volume-delay functions chosen link by link.
///
/// **This is not an AequilibraE feature and has no upstream reference.**
/// AequilibraE 1.7.2 applies one function to every link of an assignment
/// (`traffic_assignment.py:378-447`). Here each link names its own function
/// and carries its own parameters, and each link's time and derivative come
/// from that function's ported kernel, unchanged, evaluated on that link
/// alone. The kernels work link by link with no term shared between links,
/// so a link's value is the same bits whether the kernel runs over the whole
/// network or over the links of one function. When every link names the
/// same function, the results equal the single-function path bit for bit
/// (`tests/vdf_per_link_parity.rs` proves it on Sioux Falls for all five).
///
/// Links are grouped by function, in [`VdfFunction::code`] order, and each
/// group keeps its links in ascending order; values are gathered, passed to
/// the kernel, and scattered back. Nothing is summed, so the order cannot
/// change a result.
///
/// The Akcelik derivative leaves out `length`, as upstream's does
/// (`akcelik.pyx:88-92`); give Akcelik links `length` 1 for a true derivative.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkVdf {
    functions: Vec<VdfFunction>,
    /// One group per function present: its links, and each of its kernel
    /// parameters gathered in that order.
    groups: Vec<VdfGroup>,
}

#[derive(Clone, Debug, PartialEq)]
struct VdfGroup {
    function: VdfFunction,
    links: Vec<usize>,
    params: Vec<Vec<f64>>,
}

impl LinkVdf {
    /// A per-link choice of function. Each parameter array has one value per
    /// link and is read only on links whose function uses it, in kernel
    /// order (see [`VdfFunction::parameter_bounds`]); an array no link uses
    /// may be empty. Each value a link uses is checked against upstream's
    /// bounds for its function (`traffic_assignment.py:418-445`).
    pub fn new(
        functions: Vec<VdfFunction>,
        alpha: &[f64],
        beta: &[f64],
        tau: &[f64],
        length: &[f64],
    ) -> Result<LinkVdf, String> {
        let n = functions.len();
        let arrays = [alpha, beta, tau, length];
        let mut groups = Vec::new();
        for f in VdfFunction::ALL {
            let links: Vec<usize> = (0..n).filter(|&i| functions[i] == f).collect();
            if links.is_empty() {
                continue;
            }
            let mut params = Vec::new();
            for &(name, minimum, maximum) in f.parameter_bounds() {
                let k = LINK_VDF_PARAMETERS
                    .iter()
                    .position(|p| *p == name)
                    .expect("every kernel parameter is a per-link parameter");
                let all = arrays[k];
                if all.len() != n {
                    return Err(format!(
                        "{name} has {} values for {n} links, and {} links use the {} function",
                        all.len(),
                        links.len(),
                        f.name()
                    ));
                }
                let gathered: Vec<f64> = links.iter().map(|&i| all[i]).collect();
                let what = format!("{name} on a link using the {} function", f.name());
                if gathered.iter().any(|x| x.is_nan()) {
                    return Err(format!("At least one {what} is NaN"));
                }
                if gathered.iter().any(|&x| x < minimum) {
                    return Err(format!("At least one {what} is less than {minimum}"));
                }
                if gathered.iter().any(|&x| x > maximum) {
                    return Err(format!("At least one {what} is greater than {maximum}"));
                }
                params.push(gathered);
            }
            groups.push(VdfGroup {
                function: f,
                links,
                params,
            });
        }
        Ok(LinkVdf { functions, groups })
    }

    /// The function of each link.
    pub fn functions(&self) -> &[VdfFunction] {
        &self.functions
    }

    /// Number of links using each function, in [`VdfFunction::ALL`] order.
    pub fn counts(&self) -> [usize; 5] {
        let mut out = [0; 5];
        for g in &self.groups {
            out[g.function.code() as usize] = g.links.len();
        }
        out
    }

    fn run(
        &self,
        out: &mut [f64],
        link_flows: &[f64],
        capacity: &[f64],
        fftime: &[f64],
        derivative: bool,
    ) {
        let n = self.functions.len();
        assert!(
            out.len() == n && link_flows.len() == n && capacity.len() == n && fftime.len() == n,
            "every array must have one value per link"
        );
        for g in &self.groups {
            let gather = |a: &[f64]| g.links.iter().map(|&i| a[i]).collect::<Vec<f64>>();
            let (v, c, t) = (gather(link_flows), gather(capacity), gather(fftime));
            let mut res = vec![0.0; g.links.len()];
            if derivative {
                g.function.apply_derivative(&mut res, &v, &c, &t, &g.params);
            } else {
                g.function.apply(&mut res, &v, &c, &t, &g.params);
            }
            for (&i, r) in g.links.iter().zip(res) {
                out[i] = r;
            }
        }
    }

    /// Travel time of every link, each by its own function.
    pub fn apply(&self, out: &mut [f64], link_flows: &[f64], capacity: &[f64], fftime: &[f64]) {
        self.run(out, link_flows, capacity, fftime, false);
    }

    /// Derivative of travel time with respect to flow for every link, each
    /// by its own function, with the upstream quirks of each kernel.
    pub fn apply_derivative(
        &self,
        out: &mut [f64],
        link_flows: &[f64],
        capacity: &[f64],
        fftime: &[f64],
    ) {
        self.run(out, link_flows, capacity, fftime, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip_and_reject_other_values() {
        for f in VdfFunction::ALL {
            assert_eq!(VdfFunction::from_code(f64::from(f.code())), Some(f));
        }
        for x in [-1.0, 0.5, 5.0, f64::NAN] {
            assert_eq!(VdfFunction::from_code(x), None);
        }
    }

    /// Each link's value equals its own kernel on that link alone.
    #[test]
    fn link_vdf_matches_each_kernel_link_by_link() {
        let functions: Vec<VdfFunction> = (0..20).map(|i| VdfFunction::ALL[i % 5]).collect();
        let n = functions.len();
        let alpha: Vec<f64> = (0..n)
            .map(|i| match functions[i] {
                VdfFunction::Inrets => 0.9,
                VdfFunction::Akcelik => 15.0,
                _ => 0.15 + 0.01 * i as f64,
            })
            .collect();
        let beta: Vec<f64> = (0..n).map(|i| 4.0 + 0.1 * i as f64).collect();
        let tau: Vec<f64> = (0..n).map(|i| 3.0 * i as f64).collect();
        let length = vec![1.0; n];
        let lv = LinkVdf::new(functions.clone(), &alpha, &beta, &tau, &length).unwrap();
        assert_eq!(lv.counts(), [4; 5]);
        let flow: Vec<f64> = (0..n).map(|i| [0.0, 50.0, 100.0, 180.0][i % 4]).collect();
        let cap = vec![100.0; n];
        let t0: Vec<f64> = (0..n).map(|i| 1.0 + i as f64).collect();
        let mut t = vec![0.0; n];
        let mut d = vec![0.0; n];
        lv.apply(&mut t, &flow, &cap, &t0);
        lv.apply_derivative(&mut d, &flow, &cap, &t0);
        for i in 0..n {
            let f = functions[i];
            let p: Vec<Vec<f64>> = f
                .parameter_bounds()
                .iter()
                .map(|(name, _, _)| {
                    vec![match *name {
                        "alpha" => alpha[i],
                        "beta" => beta[i],
                        "tau" => tau[i],
                        _ => length[i],
                    }]
                })
                .collect();
            let (mut ti, mut di) = ([0.0], [0.0]);
            f.apply(&mut ti, &[flow[i]], &[cap[i]], &[t0[i]], &p);
            f.apply_derivative(&mut di, &[flow[i]], &[cap[i]], &[t0[i]], &p);
            assert_eq!(t[i].to_bits(), ti[0].to_bits(), "time, link {i}");
            assert_eq!(d[i].to_bits(), di[0].to_bits(), "derivative, link {i}");
        }
    }

    #[test]
    fn link_vdf_checks_bounds_only_where_used() {
        let f = vec![VdfFunction::Bpr, VdfFunction::Inrets];
        // Beta 0 is below BPR's bound but only INRETS's link carries it.
        assert!(LinkVdf::new(f.clone(), &[0.15, 0.9], &[4.0, 0.0], &[], &[]).is_ok());
        let e = LinkVdf::new(f.clone(), &[0.15, 1.5], &[4.0, 0.0], &[], &[]).unwrap_err();
        assert_eq!(
            e,
            "At least one alpha on a link using the inrets function is greater than 1"
        );
        let e = LinkVdf::new(vec![VdfFunction::Akcelik], &[0.25], &[], &[], &[]).unwrap_err();
        assert!(e.starts_with("tau has 0 values for 1 links"), "{e}");
    }

    #[test]
    fn zero_flow_returns_free_flow_time_for_both_kernels() {
        let mut t = [0.0];
        let mut d = [0.0];
        bpr(&mut t, &[0.0], &[100.0], &[6.0], &[0.15], &[4.0]);
        delta_bpr(&mut d, &[0.0], &[100.0], &[6.0], &[0.15], &[4.0]);
        assert_eq!(t[0], 6.0);
        assert_eq!(d[0], 6.0);
    }

    #[test]
    fn at_capacity() {
        let mut t = [0.0];
        let mut d = [0.0];
        bpr(&mut t, &[100.0], &[100.0], &[6.0], &[0.15], &[4.0]);
        delta_bpr(&mut d, &[100.0], &[100.0], &[6.0], &[0.15], &[4.0]);
        assert_eq!(t[0], 6.0 * 1.15);
        assert_eq!(d[0], 6.0 * (0.15 * 4.0) / 100.0);
    }

    /// Every kernel's zero-flow derivative is the free-flow time.
    #[test]
    fn every_derivative_returns_free_flow_time_at_zero_flow() {
        for f in [
            VdfFunction::Bpr,
            VdfFunction::Bpr2,
            VdfFunction::Conical,
            VdfFunction::Inrets,
            VdfFunction::Akcelik,
        ] {
            let params: Vec<Vec<f64>> = f
                .parameter_bounds()
                .iter()
                .map(|(_, lo, _)| vec![lo.max(0.5)])
                .collect();
            let mut t = [0.0];
            let mut d = [0.0];
            f.apply(&mut t, &[0.0], &[100.0], &[6.0], &params);
            f.apply_derivative(&mut d, &[0.0], &[100.0], &[6.0], &params);
            assert_eq!((t[0], d[0]), (6.0, 6.0), "{}", f.name());
        }
    }

    /// The analytic derivatives agree with a centred difference, except
    /// Akcelik's, which leaves out `length` as upstream does.
    #[test]
    fn derivatives_match_finite_differences() {
        let cases: [(VdfFunction, Vec<f64>); 5] = [
            (VdfFunction::Bpr, vec![0.15, 4.0]),
            (VdfFunction::Bpr2, vec![0.15, 4.0]),
            (VdfFunction::Conical, vec![4.0, 7.0 / 6.0]),
            (VdfFunction::Inrets, vec![0.9]),
            (VdfFunction::Akcelik, vec![0.25, 8.0, 1.0]),
        ];
        for (f, p) in cases {
            let params: Vec<Vec<f64>> = p.iter().map(|&v| vec![v]).collect();
            for v in [30.0, 80.0, 99.0, 101.0, 150.0, 300.0] {
                let h = 1e-4;
                let mut lo = [0.0];
                let mut hi = [0.0];
                let mut d = [0.0];
                f.apply(&mut lo, &[v - h], &[100.0], &[6.0], &params);
                f.apply(&mut hi, &[v + h], &[100.0], &[6.0], &params);
                f.apply_derivative(&mut d, &[v], &[100.0], &[6.0], &params);
                let fd = (hi[0] - lo[0]) / (2.0 * h);
                assert!(
                    (fd - d[0]).abs() <= 1e-6 * fd.abs().max(1e-3),
                    "{} at v = {v}: analytic {} against difference {fd}",
                    f.name(),
                    d[0]
                );
            }
        }
    }

    #[test]
    fn akcelik_derivative_leaves_out_length() {
        let mut d1 = [0.0];
        let mut d3 = [0.0];
        let p1 = vec![vec![0.25], vec![8.0], vec![1.0]];
        let p3 = vec![vec![0.25], vec![8.0], vec![3.0]];
        VdfFunction::Akcelik.apply_derivative(&mut d1, &[120.0], &[100.0], &[6.0], &p1);
        VdfFunction::Akcelik.apply_derivative(&mut d3, &[120.0], &[100.0], &[6.0], &p3);
        assert_eq!(d1, d3);
    }
}
