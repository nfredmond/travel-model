//! What the caller supplies to expressions.
//!
//! ActivitySim evaluates spec rows with a dictionary of locals: the table
//! bound to `df`, other tables (`persons`, `land_use`), constants from
//! `constants.yaml` and the model settings, skim wrappers, and helper
//! functions (`core/assign.py:170-190`, `core/simulate.py:700-703`). A
//! [`Host`] supplies the same things. The evaluator implements the
//! ActivitySim helpers whose behavior is fixed (`reindex`, `reindex_i`,
//! `other_than`, `setting`, skim wrappers, the lognormal rewrite); the host
//! decides which names they are bound to and supplies the data behind them.

use crate::error::{EvalError, Result};
use crate::value::{Index, Value};

/// A skim key: a matrix name, and for time-period skims the period label
/// (`'DIST'` or `('SOV_TIME', 'MD')` in specs).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SkimKey {
    pub name: String,
    pub period: Option<String>,
}

impl SkimKey {
    pub fn new(name: &str, period: Option<&str>) -> Self {
        SkimKey {
            name: name.to_string(),
            period: period.map(str::to_string),
        }
    }
}

impl std::fmt::Display for SkimKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.period {
            Some(p) => write!(f, "('{}', '{}')", self.name, p),
            None => write!(f, "'{}'", self.name),
        }
    }
}

/// Zone-to-zone skim lookups. ActivitySim holds skims as float32
/// (`core/los.py:72`), so values come back as `f32`.
///
/// Zone IDs arrive already truncated to integers. A zone ID of -1
/// (`NOT_IN_SKIM_ZONE_ID`) gives NaN (`core/skim_dictionary.py:333-345`); any
/// other ID outside the skim is an error.
pub trait SkimSource {
    /// Values of one matrix at `(orig[i], dest[i])`.
    fn lookup(&self, key: &SkimKey, orig: &[i64], dest: &[i64]) -> Result<Vec<f32>>;

    /// Values of a time-period matrix family at `(orig[i], dest[i])` in
    /// period `periods[i]` (`SkimDict.lookup_3d`).
    fn lookup_3d(
        &self,
        name: &str,
        orig: &[i64],
        dest: &[i64],
        periods: &[String],
    ) -> Result<Vec<f32>>;
}

/// The caller's side of expression evaluation.
pub trait Host {
    /// The value bound to `name`, or `None` when the host does not bind it.
    /// Names the spec itself assigns (targets and temporaries) are looked up
    /// before the host.
    fn resolve(&self, name: &str) -> Option<Value>;

    /// `setting(name)` (`state.settings._get_attr`). `None` when unset.
    fn setting(&self, name: &str) -> Option<Value> {
        let _ = name;
        None
    }

    /// The skims behind `skim_dict` and the skim wrappers.
    fn skims(&self) -> Option<&dyn SkimSource> {
        None
    }

    /// Standard normal draws for the lognormal rewrite in `assign_variables`
    /// (`core/assign.py:310-329`): `normal_for_df(df, broadcast=True,
    /// size=n)`, row-major, `index.len() * n` values. The channel follows from
    /// the index name (`household_id` is `households`, and so on).
    fn normal_draws(&mut self, index: &Index, n: usize) -> Result<Vec<f64>> {
        let _ = (index, n);
        Err(EvalError::host("this host supplies no random draws"))
    }

    /// Call a function the host bound with [`Value::host_fn`].
    fn call(
        &mut self,
        name: &str,
        args: Vec<Value>,
        kwargs: Vec<(String, Value)>,
    ) -> Result<Value> {
        let _ = (args, kwargs);
        Err(EvalError::unsupported(format!("host function {name}")))
    }

    /// Call a method of a host object ([`Value::Host`]), for example
    /// `tt.previous_tour_ends(...)` or
    /// `network_los.skim_time_period_label(...)`.
    fn call_method(
        &mut self,
        object: &str,
        method: &str,
        args: Vec<Value>,
        kwargs: Vec<(String, Value)>,
    ) -> Result<Value> {
        let _ = (args, kwargs);
        Err(EvalError::unsupported(format!("method {object}.{method}")))
    }

    /// An attribute of a host object that is not a method call.
    fn get_attr(&mut self, object: &str, attr: &str) -> Result<Value> {
        Err(EvalError::unsupported(format!("attribute {object}.{attr}")))
    }
}

/// A host with nothing bound: only literals and built-ins resolve.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmptyHost;

impl Host for EmptyHost {
    fn resolve(&self, _name: &str) -> Option<Value> {
        None
    }
}
