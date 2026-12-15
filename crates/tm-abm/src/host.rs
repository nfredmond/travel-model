//! What model expressions can see, bound to the run state.
//!
//! ActivitySim evaluates every spec row with a dictionary of locals built in
//! layers, each later layer overriding the one before:
//!
//! 1. `local_utilities` (`core/assign.py:170-190`): `np`, `pd`, `reindex`,
//!    `reindex_i`, `setting`, `other_than`, `rng`, then every entry of
//!    `constants.yaml`;
//! 2. the caller's `locals_d`: model `CONSTANTS`, helper tables from
//!    `TABLES`, skim wrappers, `network_los`, and functions such as `exp`;
//! 3. the frame under its alias and as `df` (bound by the evaluator).
//!
//! [`ModelHost`] holds layers 1 and 2 in one map, filled in that order so a
//! later binding replaces an earlier one, and supplies settings, skims, and
//! random draws from the run state. The evaluator binds `np`, `pd`, and the
//! `local_utilities` functions itself; `rng` is reached only through the
//! lognormal rewrite (`core/assign.py:310-341`), which calls
//! [`Host::normal_draws`].

use std::collections::BTreeMap;
use std::rc::Rc;

use tm_core::rng::Random;
use tm_core::table::Column;
use tm_expr::error::{EvalError, Result as EvalResult};
use tm_expr::value::{Builtin, Dict, Frame, Index, Series, SkimWrapper};
use tm_expr::{Host, Value};

use crate::los::{SkimKey, SkimStore, TimePeriods};
use crate::yaml;

/// A YAML value as the Python object PyYAML would build: `None`, `bool`,
/// `int`, `float`, `str`, `list`, `dict`.
pub fn yaml_to_value(v: &yaml::Value) -> Value {
    match v {
        yaml::Value::Null => Value::None,
        yaml::Value::Bool(b) => Value::Bool(*b),
        yaml::Value::Int(i) => Value::Int(*i),
        yaml::Value::Float(f) => Value::Float(*f),
        yaml::Value::Str(s) => Value::str(s),
        yaml::Value::Seq(items) => Value::list(items.iter().map(yaml_to_value).collect()),
        yaml::Value::Map(m) => {
            let mut d = Dict::default();
            for (k, val) in m.iter() {
                d.insert(yaml_to_value(k), yaml_to_value(val));
            }
            Value::Dict(Rc::new(d))
        }
    }
}

/// The string-keyed entries of a mapping as expression names, as
/// `dict.update(mapping)` would bind them. Entries with other key types
/// cannot be names in an expression and are left out.
pub fn mapping_names(m: &yaml::Mapping) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for (k, v) in m.iter() {
        if let yaml::Value::Str(name) = k {
            out.insert(name.clone(), yaml_to_value(v));
        }
    }
    out
}

/// A skim wrapper (`SkimDict.wrap(orig_key, dest_key)`, or
/// `wrap_3d(orig_key, dest_key, dim3_key)` when `dim3_key` is set), bound
/// with `set_df(frame)`. With `frame` of `None` the wrapper reads the frame
/// bound to `df` in the call that uses it.
pub fn skim_wrapper(
    orig_key: &str,
    dest_key: &str,
    dim3_key: Option<&str>,
    frame: Option<Rc<Frame>>,
) -> Value {
    Value::Skim(Rc::new(SkimWrapper {
        orig_key: orig_key.to_string(),
        dest_key: dest_key.to_string(),
        dim3_key: dim3_key.map(str::to_string),
        frame,
    }))
}

/// The skim store as the evaluator sees it (`SkimDict.lookup` and
/// `lookup_3d`).
pub struct StoreSkims<'a>(pub &'a SkimStore);

impl tm_expr::SkimSource for StoreSkims<'_> {
    fn lookup(&self, key: &tm_expr::SkimKey, orig: &[i64], dest: &[i64]) -> EvalResult<Vec<f32>> {
        let k = match &key.period {
            Some(p) => SkimKey::period(&key.name, p),
            None => SkimKey::plain(&key.name),
        };
        self.0
            .lookup(orig, dest, &k)
            .map_err(|e| EvalError::host(e.message))
    }

    fn lookup_3d(
        &self,
        name: &str,
        orig: &[i64],
        dest: &[i64],
        periods: &[String],
    ) -> EvalResult<Vec<f32>> {
        let p: Vec<&str> = periods.iter().map(String::as_str).collect();
        self.0
            .lookup_3d(orig, dest, &p, name)
            .map_err(|e| EvalError::host(e.message))
    }
}

/// The run state's side of expression evaluation.
///
/// Build one with [`crate::pipeline::Pipeline::host`], add the call's own
/// names with [`ModelHost::bind`] and friends, and pass it to the
/// `tm_expr` evaluators.
pub struct ModelHost<'a> {
    names: BTreeMap<String, Value>,
    settings: &'a BTreeMap<String, Value>,
    skims: Option<StoreSkims<'a>>,
    time_periods: &'a TimePeriods,
    rng: &'a mut Random,
    /// Index name to random channel (`Random.index_to_channel`).
    channels: &'a BTreeMap<String, String>,
    /// The timetable behind `tt` and the overlap helpers, if any.
    timetable: Option<&'a tm_timetable::TimeTable>,
    /// Size term matrices bound by name (`size_terms`), see
    /// [`ModelHost::bind_size_terms`].
    size_terms: BTreeMap<String, Rc<crate::size_terms::DataFrameMatrix>>,
}

impl<'a> ModelHost<'a> {
    /// A host whose names start as the global constants.
    pub fn new(
        globals: &BTreeMap<String, Value>,
        settings: &'a BTreeMap<String, Value>,
        skims: Option<&'a SkimStore>,
        time_periods: &'a TimePeriods,
        rng: &'a mut Random,
        channels: &'a BTreeMap<String, String>,
    ) -> ModelHost<'a> {
        ModelHost {
            names: globals.clone(),
            settings,
            skims: skims.map(StoreSkims),
            time_periods,
            rng,
            channels,
            timetable: None,
            size_terms: BTreeMap::new(),
        }
    }

    /// Bind a size term matrix under `name` (`locals_dict["size_terms"] =
    /// DataFrameMatrix(...)`, `abm/models/trip_destination.py:1428-1452`):
    /// `name.get(...)`, `name.get_cols(...)`, and `name.get_rows(...)` in a
    /// spec row call [`crate::size_terms::DataFrameMatrix::call_method`].
    pub fn bind_size_terms(
        &mut self,
        name: &str,
        matrix: Rc<crate::size_terms::DataFrameMatrix>,
    ) -> &mut Self {
        self.size_terms.insert(name.to_string(), matrix);
        self.bind(name, Value::Host(Rc::from(name)))
    }

    /// Give expressions a timetable: `tt.<method>(...)` and the overlap
    /// helpers bound with [`crate::scheduling::expressions::overlap_locals`]
    /// read it.
    pub fn with_timetable(mut self, timetable: Option<&'a tm_timetable::TimeTable>) -> Self {
        self.timetable = timetable;
        self
    }

    /// Bind one name, replacing any earlier binding (`dict[name] = value`).
    pub fn bind(&mut self, name: &str, value: Value) -> &mut Self {
        self.names.insert(name.to_string(), value);
        self
    }

    /// Bind every string key of a mapping (`dict.update(constants)`), for
    /// model `CONSTANTS`.
    pub fn bind_mapping(&mut self, m: &yaml::Mapping) -> &mut Self {
        for (k, v) in mapping_names(m) {
            self.names.insert(k, v);
        }
        self
    }

    /// Bind a table under its name.
    pub fn bind_frame(&mut self, name: &str, frame: Rc<Frame>) -> &mut Self {
        self.bind(name, Value::Frame(frame))
    }

    /// Bind `network_los`, whose `skim_time_period_label` the evaluator
    /// calls through [`Host::call_method`].
    pub fn bind_network_los(&mut self) -> &mut Self {
        self.bind("network_los", Value::Host(Rc::from("network_los")))
    }

    /// The value bound to a name, if any.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.names.get(name)
    }

    /// The random streams, for draws a step makes outside expressions.
    pub fn rng(&mut self) -> &mut Random {
        self.rng
    }

    /// `skim_time_period_label` (`core/los.py:603-676`).
    fn skim_time_period_label(
        &self,
        args: &[Value],
        kwargs: &[(String, Value)],
    ) -> EvalResult<Value> {
        let mut as_cat = false;
        for (k, v) in kwargs {
            match (k.as_str(), v) {
                ("as_cat", v) => as_cat = v.truthy()?,
                ("fillna", Value::None) | ("broadcast_to", Value::None) => {}
                (other, _) => {
                    return Err(EvalError::unsupported(format!(
                        "network_los.skim_time_period_label({other}=...)"
                    )));
                }
            }
        }
        let tp = self.time_periods;
        match args {
            [v] if v.as_py_number().is_some() => {
                let t = v.as_py_number().expect("number");
                tp.label_scalar(t)
                    .map(Value::str)
                    .map_err(|e| EvalError::type_error(e.message))
            }
            [Value::Array(s)] if s.is_series() => {
                let t = s
                    .data
                    .to_f64()
                    .ok_or_else(|| EvalError::type_error("time periods must be numbers"))?;
                let data = if as_cat {
                    Column::Cat {
                        codes: tp.label_codes(&t),
                        categories: tp.categories().iter().map(|c| c.to_string()).collect(),
                        ordered: false,
                    }
                } else {
                    // pd.cut(...).astype(str): a missing label prints as "nan".
                    Column::Str(
                        tp.label_series(&t)
                            .into_iter()
                            .map(|l| Some(l.unwrap_or("nan").to_string()))
                            .collect(),
                    )
                };
                Ok(Value::Array(Series::new(data, s.index.clone())))
            }
            // For an ndarray (trip_destination's `_tod`), pd.cut returns a
            // Categorical and astype(str) a NumPy fixed-width unicode array
            // ('<U2'), held here as an ndarray of strings; a missing label
            // prints as "nan" (core/los.py:663-675). With as_cat the result
            // would stay a Categorical, which no shipped spec asks for.
            [Value::Array(s)] if !as_cat => {
                let t = s
                    .data
                    .to_f64()
                    .ok_or_else(|| EvalError::type_error("time periods must be numbers"))?;
                Ok(Value::array(Column::Str(
                    tp.label_series(&t)
                        .into_iter()
                        .map(|l| Some(l.unwrap_or("nan").to_string()))
                        .collect(),
                )))
            }
            _ => Err(EvalError::unsupported(
                "network_los.skim_time_period_label of anything but a number or a Series",
            )),
        }
    }
}

/// `exp` and `log` as the accessibility step binds them (`np.exp`, `np.log`,
/// `abm/models/accessibility.py:145-149`).
pub fn numpy_function(name: &'static str) -> Value {
    Value::builtin(Builtin::Np(name))
}

impl Host for ModelHost<'_> {
    fn resolve(&self, name: &str) -> Option<Value> {
        self.names.get(name).cloned()
    }

    fn setting(&self, name: &str) -> Option<Value> {
        self.settings.get(name).cloned()
    }

    fn skims(&self) -> Option<&dyn tm_expr::SkimSource> {
        self.skims.as_ref().map(|s| s as &dyn tm_expr::SkimSource)
    }

    /// `rng.normal_for_df(df, broadcast=True, size=n)`: the channel follows
    /// from the frame's index name (`Random.get_channel_for_df`,
    /// `core/random.py:520`).
    fn normal_draws(&mut self, index: &Index, n: usize) -> EvalResult<Vec<f64>> {
        let name = index.name.as_deref().unwrap_or("");
        let channel = self.channels.get(name).ok_or_else(|| {
            EvalError::host(format!(
                "no random channel for a frame indexed by '{name}' (known: {:?})",
                self.channels.keys().collect::<Vec<_>>()
            ))
        })?;
        self.rng
            .standard_normal_block(channel, &index.values, n)
            .map_err(|e| EvalError::host(e.to_string()))
    }

    fn call_method(
        &mut self,
        object: &str,
        method: &str,
        args: Vec<Value>,
        kwargs: Vec<(String, Value)>,
    ) -> EvalResult<Value> {
        match (object, method) {
            ("network_los", "skim_time_period_label") => {
                self.skim_time_period_label(&args, &kwargs)
            }
            (crate::scheduling::expressions::TT, m) => {
                crate::scheduling::expressions::call_tt_method(self.timetable, m, &args, &kwargs)
            }
            (name, m) if self.size_terms.contains_key(name) => {
                self.size_terms[name].call_method(m, &args, &kwargs)
            }
            _ => Err(EvalError::unsupported(format!("method {object}.{method}"))),
        }
    }

    /// The overlap helpers (`hh_time_window_overlap` and the like), bound by
    /// a step as host functions.
    fn call(
        &mut self,
        name: &str,
        args: Vec<Value>,
        kwargs: Vec<(String, Value)>,
    ) -> EvalResult<Value> {
        if crate::scheduling::expressions::OVERLAP_FUNCTIONS.contains(&name) && kwargs.is_empty() {
            return crate::scheduling::expressions::call_overlap(self.timetable, name, &args);
        }
        Err(EvalError::unsupported(format!("host function {name}")))
    }
}
