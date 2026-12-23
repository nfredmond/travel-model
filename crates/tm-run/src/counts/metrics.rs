//! FHWA Travel Model Validation and Reasonableness Checking Manual (2010),
//! section 9.1.2, pp. 9-8 and 9-9. Each observation has equal weight.
//! Directional counts and whole-link counts have different sampling units.

use super::{Direction, Role, Row};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    Directional,
    TwoWay,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub role: Role,
    pub basis: Basis,
    pub road_class: Option<String>,
    pub submitted: usize,
    pub matched: usize,
    /// Otherwise eligible movements where the model cannot assign trips.
    pub unassignable_observations: usize,
    /// Two directions on a single counted link contribute one link.
    pub unassignable_links: usize,
    pub mean_observed: Option<f64>,
    pub mean_modeled: Option<f64>,
    pub mean_bias: Option<f64>,
    pub percent_bias: Option<f64>,
    pub mae: Option<f64>,
    pub rmse: Option<f64>,
    pub percent_rmse: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Screenline {
    pub name: String,
    pub role: Role,
    pub date: String,
    pub submitted: usize,
    pub matched: usize,
    pub observed: Option<f64>,
    pub modeled: Option<f64>,
    pub difference: Option<f64>,
    pub percent_difference: Option<f64>,
}

#[derive(Default)]
struct Sums {
    submitted: usize,
    matched: usize,
    unassignable_observations: usize,
    unassignable_links: BTreeSet<i64>,
    observed: f64,
    modeled: f64,
    residual: f64,
    absolute: f64,
    squared: f64,
}

impl Sums {
    fn add(&mut self, row: &Row) {
        self.submitted += 1;
        if row.excluded == Some(super::UNASSIGNABLE) {
            self.unassignable_observations += 1;
            self.unassignable_links.insert(row.count.link_id);
        }
        if let Some(model) = row.modeled {
            let obs = f64::from(row.count.weekday_vehicles);
            let e = model - obs;
            self.matched += 1;
            self.observed += obs;
            self.modeled += model;
            self.residual += e;
            self.absolute += e.abs();
            self.squared += e * e;
        }
    }

    fn summary(&self, role: Role, basis: Basis, road_class: Option<String>) -> Summary {
        let n = self.matched as f64;
        let average = |x: f64| (self.matched > 0).then(|| x / n);
        let rmse = average(self.squared).map(f64::sqrt);
        let mean_observed = average(self.observed);
        Summary {
            role,
            basis,
            road_class,
            submitted: self.submitted,
            matched: self.matched,
            unassignable_observations: self.unassignable_observations,
            unassignable_links: self.unassignable_links.len(),
            mean_observed,
            mean_modeled: average(self.modeled),
            mean_bias: average(self.residual),
            percent_bias: (self.observed > 0.0).then(|| 100.0 * self.residual / self.observed),
            mae: average(self.absolute),
            rmse,
            percent_rmse: rmse
                .zip(mean_observed)
                .filter(|(_, m)| *m > 0.0)
                .map(|(r, m)| 100.0 * r / m),
        }
    }
}

pub(super) fn summarize(rows: &[Row]) -> (Vec<Summary>, Vec<Screenline>) {
    let mut groups = BTreeMap::<_, Sums>::new();
    let mut lines = BTreeMap::<_, Sums>::new();
    for row in rows {
        let c = &row.count;
        let basis = match c.direction {
            Direction::Total => Basis::TwoWay,
            _ => Basis::Directional,
        };
        groups.entry((c.role, basis, None)).or_default().add(row);
        if let Some(class) = &row.road_class {
            groups
                .entry((c.role, basis, Some(class.clone())))
                .or_default()
                .add(row);
        }
        if !c.screenline.is_empty() {
            lines
                .entry((c.role, &c.screenline, &c.date))
                .or_default()
                .add(row);
        }
    }
    let metrics = groups
        .into_iter()
        .map(|((role, basis, class), s)| s.summary(role, basis, class))
        .collect();
    let lines = lines
        .into_iter()
        .map(|((role, name, date), s)| {
            // Withhold both totals if any declared crossing is missing. A partial
            // total can look plausible even when the busiest link was excluded.
            let complete = s.submitted == s.matched;
            Screenline {
                role,
                name: name.clone(),
                date: date.clone(),
                submitted: s.submitted,
                matched: s.matched,
                observed: complete.then_some(s.observed),
                modeled: complete.then_some(s.modeled),
                difference: complete.then_some(s.residual),
                percent_difference: (complete && s.observed > 0.0)
                    .then(|| 100.0 * s.residual / s.observed),
            }
        })
        .collect();
    (metrics, lines)
}
