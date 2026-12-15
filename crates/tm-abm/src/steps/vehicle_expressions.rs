//! Spec rows of the vehicles option that the expression evaluator
//! (`tm-expr`) does not run, evaluated here with pandas' rules.
//!
//! The vehicle files of ActivitySim's `prototype_mtc_extended` example use
//! pandas constructs the evaluator has no counterpart for: the `.str`
//! accessor (`str.split`, `str.contains`, `str.len`), group means and sums
//! over string or categorical keys, `reindex` with a string key, `astype` to
//! another column's categorical dtype, and `np.where` mixing strings with
//! NaN (an object array). Each such row is recognized here by its exact
//! text, or by a fixed template with named parts, and computed natively.
//! Every other row, including the rows around these, still runs through the
//! evaluator. A row whose text differs from the forms below is not
//! recognized and goes to the evaluator, which refuses the construct by
//! name; nothing is guessed.
//!
//! The forms, with the upstream rows they come from
//! (`activitysim/examples/prototype_mtc_extended/configs/`):
//!
//! | Form | Upstream rows |
//! |---|---|
//! | `persons.groupby('household_id')['C'].sum()` or `.mean()`, then `.reindex(df.household_id).fillna(0)` | `vehicle_type_choice_annotate_choosers_preprocessor.csv:2`, `:4` |
//! | `df[df['C'].str.len() > 0]` or `df[df['C'].str.contains('P', na=False)]`, then `.groupby('household_id').size().reindex(df.household_id).fillna(0)` | `vehicle_type_choice_annotate_choosers_preprocessor.csv:7-14` |
//! | `df.C.astype(str).str.split('_').str[i]`, optionally `.fillna(0).astype(int)` | `vehicle_allocation_annotate_choosers_preprocessor.csv:5-12`, `:17-20` |
//! | `reindex(vehicles.groupby('vehicle_type')['C'].mean(), KEY)`, optionally `if 'G' in df.columns else np.nan` | `vehicle_allocation_annotate_choosers_preprocessor.csv:25-28`; `tour_mode_choice_annotate_choosers_preprocessor.csv:23`, `:25`, `:27`; `trip_mode_choice_annotate_trips_preprocessor.csv:23` |
//! | `reindex(T, K) if 'G' in df.columns else np.nan` with `T` a string column of `tours` or `df` | `tour_mode_choice_annotate_choosers_preprocessor.csv:19`; `annotate_tours_tour_mode_choice.csv:6` |
//! | `reindex(tours.C, df.K).astype(vehicles.vehicle_type.dtype)` | `trip_mode_choice_annotate_trips_preprocessor.csv:22` |
//! | `np.where(X.isna() \| (pd.Series(O, df.index) == 'non_hh_veh'), D, X)` | `tour_mode_choice_annotate_choosers_preprocessor.csv:24`, `:26`, `:28` |
//! | `np.where(c, x, y)` with string or categorical operands (the exact rows in [`OBJECT_WHERE`]) | `tour_mode_choice_annotate_choosers_preprocessor.csv:20-22`; `annotate_tours_tour_mode_choice.csv:3-5`, `:7`, `:9` |
//!
//! Group sums and means follow pandas 2.3's cython kernels (`group_sum`,
//! `group_mean` in `pandas/_libs/groupby.pyx`): Kahan-compensated sums in
//! row order within each group, NaN values skipped, an empty sum 0 and an
//! empty mean NaN. The mean of identical values is therefore not always
//! that value (three 0.1 values give 0.10000000000000002), and the result
//! here is the same bits as pandas'.

use std::collections::HashMap;
use std::rc::Rc;

use tm_core::table::Column;
use tm_expr::eval::Interp;
use tm_expr::value::Frame;
use tm_expr::{EvalError, Series, Value};

type R<T> = std::result::Result<T, EvalError>;

/// `np.where` rows whose operands are strings, categoricals, or NaN, by
/// exact text. The first three are `tour_mode_choice_annotate_choosers_
/// preprocessor.csv:20-22`; the rest are `annotate_tours_tour_mode_choice.csv:3-5`,
/// `:7`, and `:9`.
pub const OBJECT_WHERE: [&str; 8] = [
    "np.where(is_atwork_subtour, parent_tour_veh, df.get('vehicle_occup_1', np.nan))",
    "np.where(is_atwork_subtour, parent_tour_veh, df.get('vehicle_occup_2', np.nan))",
    "np.where(is_atwork_subtour, parent_tour_veh, df.get('vehicle_occup_3.5', np.nan))",
    "np.where(df.tour_mode.isin(['DRIVEALONEFREE','DRIVEALONEPAY','DRIVE_LOC','DRIVE_LRF','DRIVE_EXP','DRIVE_HVY','DRIVE_COM']), df.vehicle_occup_1, selected_vehicle)",
    "np.where(df.tour_mode.isin(['SHARED2FREE','SHARED2PAY']), df.vehicle_occup_2, selected_vehicle)",
    "np.where(df.tour_mode.isin(['SHARED3FREE','SHARED3PAY']), df['vehicle_occup_3.5'], selected_vehicle)",
    "np.where(df.tour_category == 'atwork', _parent_selected_vehicle, selected_vehicle)",
    "np.where(~_is_non_driving_tour & (df.tour_category == 'atwork') & pd.isna(selected_vehicle),'non_hh_veh', selected_vehicle)",
];

/// Utility rows that pandas evaluates with `DataFrame.eval` and that call a
/// method (`isna`, `clip`), which the evaluator's pandas dialect does not
/// take. pandas computes the call eagerly and the rest elementwise, so each
/// equals the `@` (Python) form beside it, with every name a column of the
/// frame: none of them is a local, and every operator is inside
/// parentheses, so pandas' changed precedence of `&` and `|` does not
/// apply. The first nine are `vehicle_type_choice_op4.csv:14`, `:19`, and
/// `:65-71` (interaction rows); the last four are
/// `vehicle_allocation.csv:3-6` (simple simulate rows).
pub const PANDAS_CALL_ROWS: [(&str, &str); 13] = [
    (
        "((income < 0) | income.isna()) * NewPrice",
        "@((df.income < 0) | df.income.isna()) * df.NewPrice",
    ),
    (
        "((income < 0) | income.isna()) * age",
        "@((df.income < 0) | df.income.isna()) * df.age",
    ),
    (
        "num_children.clip(upper=3) * (body_type == 'Van')",
        "@df.num_children.clip(upper=3) * (df.body_type == 'Van')",
    ),
    (
        "num_children.clip(upper=3) * (body_type == 'SUV')",
        "@df.num_children.clip(upper=3) * (df.body_type == 'SUV')",
    ),
    (
        "num_children.clip(upper=3) * (body_type == 'Pickup')",
        "@df.num_children.clip(upper=3) * (df.body_type == 'Pickup')",
    ),
    (
        "num_children.clip(upper=3) * (body_type == 'Motorcycle')",
        "@df.num_children.clip(upper=3) * (df.body_type == 'Motorcycle')",
    ),
    (
        "num_children.clip(upper=3) * (fuel_type == 'Hybrid')",
        "@df.num_children.clip(upper=3) * (df.fuel_type == 'Hybrid')",
    ),
    (
        "num_children.clip(upper=3) * ((fuel_type=='PEV') | (fuel_type=='BEV'))",
        "@df.num_children.clip(upper=3) * ((df.fuel_type=='PEV') | (df.fuel_type=='BEV'))",
    ),
    (
        "num_children.clip(upper=3) * age",
        "@df.num_children.clip(upper=3) * df.age",
    ),
    (
        "veh_num1.isna() | (veh_num1 == '')",
        "@df.veh_num1.isna() | (df.veh_num1 == '')",
    ),
    (
        "veh_num2.isna() | (veh_num2 == '')",
        "@df.veh_num2.isna() | (df.veh_num2 == '')",
    ),
    (
        "veh_num3.isna() | (veh_num3 == '')",
        "@df.veh_num3.isna() | (df.veh_num3 == '')",
    ),
    (
        "veh_num4.isna() | (veh_num4 == '')",
        "@df.veh_num4.isna() | (df.veh_num4 == '')",
    ),
];

/// A utility row's expression as the evaluator takes it: the `@` form of
/// one of [`PANDAS_CALL_ROWS`], or the row unchanged.
pub fn utility_expression(expression: &str) -> &str {
    PANDAS_CALL_ROWS
        .iter()
        .find(|(upstream, _)| *upstream == expression.trim())
        .map_or(expression, |(_, python)| python)
}

/// A recognized row.
#[derive(Clone, Debug, PartialEq)]
pub enum Native {
    /// `persons.groupby('household_id')[column].sum()` (or `.mean()`)
    /// `.reindex(df.household_id).fillna(0)`.
    PersonsByHousehold { column: String, mean: bool },
    /// `df[mask].groupby('household_id').size().reindex(df.household_id)
    /// .fillna(0)`, the mask being `df[column].str.len() > 0` (`contains`
    /// `None`) or `df[column].str.contains(pattern, na=False)`.
    CountByHousehold {
        column: String,
        contains: Option<String>,
    },
    /// `df.<column>.astype(str).str.split('_').str[part]`, with
    /// `.fillna(0).astype(int)` when `as_int`.
    SplitPart {
        column: String,
        part: usize,
        as_int: bool,
    },
    /// `reindex(vehicles.groupby('vehicle_type')[column].mean(), key)`, or
    /// NaN when `guard` names a column `df` lacks.
    VehicleMean {
        column: String,
        key: Key,
        guard: Option<String>,
    },
    /// `reindex(<table>[column], df[key])`, or NaN when `guard` names a
    /// column `df` lacks; `table` is `tours` or `df`. With `astype_vehicle`,
    /// `.astype(vehicles.vehicle_type.dtype)` follows.
    Lookup {
        table: String,
        column: String,
        key: String,
        guard: Option<String>,
        astype_vehicle: bool,
    },
    /// `np.where(cost.isna() | (pd.Series(option, df.index) ==
    /// 'non_hh_veh'), default, cost)`.
    CostOrDefault {
        cost: String,
        option: String,
        default: String,
    },
    /// One of [`OBJECT_WHERE`]: `np.where(cond, x, y)`.
    ObjectWhere { cond: String, x: String, y: String },
}

/// The lookup key of [`Native::VehicleMean`].
#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    /// `df.<name>` or `df['<name>']`.
    Column(String),
    /// `pd.Series(<name>, df.index)`: a name bound by an earlier row.
    Local(String),
}

/// Match `text` against `pattern`, where each `{}` captures a non-empty
/// piece. Literal parts must appear in order; each capture is the shortest
/// that lets the next literal part follow, and the text must end with the
/// last literal part.
fn template<'a>(pattern: &str, text: &'a str) -> Option<Vec<&'a str>> {
    let parts: Vec<&str> = pattern.split("{}").collect();
    let mut rest = text.strip_prefix(parts[0])?;
    let mut caps = Vec::new();
    for (k, lit) in parts.iter().enumerate().skip(1) {
        if k == parts.len() - 1 {
            let cap = rest.strip_suffix(lit)?;
            if cap.is_empty() {
                return None;
            }
            caps.push(cap);
            rest = "";
        } else {
            let at = rest.get(1..)?.find(lit)? + 1;
            caps.push(&rest[..at]);
            rest = &rest[at + lit.len()..];
        }
    }
    rest.is_empty().then_some(caps)
}

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// A column name as written in `df['...']` or `'...' in df.columns`:
/// letters, digits, `_`, and `.` (for `vehicle_occup_3.5`).
fn is_column_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|x| x.is_ascii_alphanumeric() || x == '_' || x == '.')
}

/// `df.<name>` or `df['<name>']`.
fn df_column(s: &str) -> Option<String> {
    if let Some(n) = s.strip_prefix("df.")
        && is_ident(n)
    {
        return Some(n.to_string());
    }
    if let Some(n) = s.strip_prefix("df['").and_then(|r| r.strip_suffix("']"))
        && is_column_name(n)
    {
        return Some(n.to_string());
    }
    None
}

/// `<table>.<name>` or `<table>['<name>']` for `tours` or `df`.
fn table_column(s: &str) -> Option<(String, String)> {
    for table in ["tours", "df"] {
        if let Some(n) = s.strip_prefix(&format!("{table}.")[..])
            && is_ident(n)
        {
            return Some((table.to_string(), n.to_string()));
        }
        if let Some(n) = s
            .strip_prefix(&format!("{table}['")[..])
            .and_then(|r| r.strip_suffix("']"))
            && is_column_name(n)
        {
            return Some((table.to_string(), n.to_string()));
        }
    }
    None
}

/// The row's native form, if it has one.
pub fn recognize(expression: &str) -> Option<Native> {
    let e = expression.trim();
    if let Some(i) = OBJECT_WHERE.iter().position(|w| *w == e) {
        let inner = &OBJECT_WHERE[i]["np.where(".len()..OBJECT_WHERE[i].len() - 1];
        let args = split_args(inner)?;
        let [cond, x, y] = <[String; 3]>::try_from(args).ok()?;
        return Some(Native::ObjectWhere { cond, x, y });
    }
    // vehicle_type_choice_annotate_choosers_preprocessor.csv:2, :4
    if let Some(c) = template(
        "persons.groupby('household_id')['{}'].{}().reindex(df.household_id).fillna(0)",
        e,
    ) && is_ident(c[0])
        && (c[1] == "sum" || c[1] == "mean")
    {
        return Some(Native::PersonsByHousehold {
            column: c[0].to_string(),
            mean: c[1] == "mean",
        });
    }
    // vehicle_type_choice_annotate_choosers_preprocessor.csv:7
    if let Some(c) = template(
        "df[df['{}'].str.len() > 0].groupby('household_id').size().reindex(df.household_id).fillna(0)",
        e,
    ) && is_column_name(c[0])
    {
        return Some(Native::CountByHousehold {
            column: c[0].to_string(),
            contains: None,
        });
    }
    // vehicle_type_choice_annotate_choosers_preprocessor.csv:8-14. The
    // pattern is a regular expression upstream (regex=True); only letters
    // and digits, which match themselves, are taken.
    if let Some(c) = template(
        "df[df['{}'].str.contains('{}', na=False)].groupby('household_id').size().reindex(df.household_id).fillna(0)",
        e,
    ) && is_column_name(c[0])
        && c[1].chars().all(|x| x.is_ascii_alphanumeric())
    {
        return Some(Native::CountByHousehold {
            column: c[0].to_string(),
            contains: Some(c[1].to_string()),
        });
    }
    // vehicle_allocation_annotate_choosers_preprocessor.csv:5-8
    if let Some(c) = template(
        "df.{}.astype(str).str.split('_').str[{}].fillna(0).astype(int)",
        e,
    ) && is_ident(c[0])
        && let Ok(part) = c[1].parse::<usize>()
    {
        return Some(Native::SplitPart {
            column: c[0].to_string(),
            part,
            as_int: true,
        });
    }
    // vehicle_allocation_annotate_choosers_preprocessor.csv:9-12, :17-20
    if let Some(c) = template("df.{}.astype(str).str.split('_').str[{}]", e)
        && is_ident(c[0])
        && let Ok(part) = c[1].parse::<usize>()
    {
        return Some(Native::SplitPart {
            column: c[0].to_string(),
            part,
            as_int: false,
        });
    }
    // tour_mode_choice_annotate_choosers_preprocessor.csv:23, :25, :27
    if let Some(c) = template(
        "reindex(vehicles.groupby('vehicle_type')['{}'].mean(), {}) if '{}' in df.columns else np.nan",
        e,
    ) && is_column_name(c[0])
        && is_column_name(c[2])
        && let Some(key) = vehicle_key(c[1])
    {
        return Some(Native::VehicleMean {
            column: c[0].to_string(),
            key,
            guard: Some(c[2].to_string()),
        });
    }
    // vehicle_allocation_annotate_choosers_preprocessor.csv:25-28,
    // trip_mode_choice_annotate_trips_preprocessor.csv:23
    if let Some(c) = template(
        "reindex(vehicles.groupby('vehicle_type')['{}'].mean(), {})",
        e,
    ) && is_column_name(c[0])
        && let Some(key) = vehicle_key(c[1])
    {
        return Some(Native::VehicleMean {
            column: c[0].to_string(),
            key,
            guard: None,
        });
    }
    // tour_mode_choice_annotate_choosers_preprocessor.csv:19,
    // annotate_tours_tour_mode_choice.csv:6
    if let Some(c) = template("reindex({}, {}) if '{}' in df.columns else np.nan", e)
        && let Some((table, column)) = table_column(c[0])
        && let Some(key) = df_column(c[1])
        && is_column_name(c[2])
    {
        return Some(Native::Lookup {
            table,
            column,
            key,
            guard: Some(c[2].to_string()),
            astype_vehicle: false,
        });
    }
    // trip_mode_choice_annotate_trips_preprocessor.csv:22
    if let Some(c) = template("reindex({}, {}).astype(vehicles.vehicle_type.dtype)", e)
        && let Some((table, column)) = table_column(c[0])
        && table == "tours"
        && let Some(key) = df_column(c[1])
    {
        return Some(Native::Lookup {
            table,
            column,
            key,
            guard: None,
            astype_vehicle: true,
        });
    }
    // tour_mode_choice_annotate_choosers_preprocessor.csv:24, :26, :28
    if let Some(c) = template(
        "np.where({}.isna() | (pd.Series({}, df.index) == 'non_hh_veh'), {}, {})",
        e,
    ) && is_ident(c[0])
        && is_ident(c[1])
        && is_ident(c[2])
        && c[3] == c[0]
    {
        return Some(Native::CostOrDefault {
            cost: c[0].to_string(),
            option: c[1].to_string(),
            default: c[2].to_string(),
        });
    }
    None
}

fn vehicle_key(s: &str) -> Option<Key> {
    if let Some(n) = df_column(s) {
        return Some(Key::Column(n));
    }
    let n = template("pd.Series({}, df.index)", s)?;
    is_ident(n[0]).then(|| Key::Local(n[0].to_string()))
}

/// The arguments of a call, split at top-level commas (outside brackets
/// and quotes), trimmed.
fn split_args(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut start = 0;
    for (i, ch) in s.char_indices() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                ',' if depth == 0 => {
                    out.push(s[start..i].trim().to_string());
                    start = i + 1;
                }
                _ => {}
            },
        }
        if depth < 0 {
            return None;
        }
    }
    if quote.is_some() || depth != 0 {
        return None;
    }
    out.push(s[start..].trim().to_string());
    Some(out)
}

/// What a native row can read besides the spec's own names: the frame the
/// spec runs over, and the tables the preprocessor setting lists.
pub struct Context<'a> {
    pub df: &'a Rc<Frame>,
    pub tables: &'a [(String, Rc<Frame>)],
}

impl Context<'_> {
    fn table(&self, name: &str) -> R<&Rc<Frame>> {
        if name == "df" {
            return Ok(self.df);
        }
        self.tables
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, f)| f)
            .ok_or_else(|| EvalError::name(name))
    }
}

fn column<'a>(f: &'a Frame, name: &str, what: &str) -> R<&'a Column> {
    f.column(name).ok_or_else(|| {
        EvalError::type_error(format!("KeyError: '{name}' is not a column of {what}"))
    })
}

fn ints(c: &Column, what: &str) -> R<Vec<i64>> {
    c.to_i64()
        .ok_or_else(|| EvalError::type_error(format!("{what} is not an integer column")))
}

/// Labels of a string or categorical column (`None` for NaN).
fn labels(c: &Column, what: &str) -> R<Vec<Option<String>>> {
    tm_expr::array::labels(c).map_err(|e| EvalError::type_error(format!("{what}: {}", e.message)))
}

/// One Kahan-compensated accumulator per group, as pandas' `group_sum`
/// and `group_mean` keep them.
#[derive(Clone, Copy, Default)]
struct Kahan {
    sum: f64,
    compensation: f64,
    nobs: u64,
}

impl Kahan {
    /// One value (`groupby.pyx`, `group_sum` / `group_mean` inner loop).
    fn add(&mut self, val: f64) {
        if val.is_nan() {
            return;
        }
        self.nobs += 1;
        let y = val - self.compensation;
        let t = self.sum + y;
        self.compensation = t - self.sum - y;
        if self.compensation.is_nan() {
            // GH#53606: an infinite value makes the compensation NaN.
            self.compensation = 0.0;
        }
        self.sum = t;
    }

    fn mean(&self) -> f64 {
        if self.nobs == 0 {
            f64::NAN
        } else {
            self.sum / self.nobs as f64
        }
    }
}

fn float_values(c: &Column, what: &str) -> R<Vec<f64>> {
    match c {
        Column::F64(v) => Ok(v.clone()),
        Column::F32(v) => Ok(v.iter().map(|&x| f64::from(x)).collect()),
        other if other.dtype().is_integer() => Ok(other.to_f64().expect("integer columns convert")),
        other => Err(EvalError::unsupported(format!(
            "a group sum or mean of {what}, a {} column",
            other.dtype()
        ))),
    }
}

/// Evaluate a recognized row. `interp` holds the names earlier rows bound
/// and resolves the call's locals (constants, skims) for parts that are
/// plain expressions.
pub fn eval(n: &Native, ctx: &Context<'_>, interp: &mut Interp<'_>) -> R<Value> {
    let df = ctx.df;
    let index = df.index.clone();
    let series = |c: Column| Value::Array(Series::new(c, Some(index.clone())));
    match n {
        Native::PersonsByHousehold { column: col, mean } => {
            let persons = ctx.table("persons")?;
            let keys = ints(
                column(persons, "household_id", "persons")?,
                "persons.household_id",
            )?;
            if matches!(
                column(persons, col, "persons")?,
                Column::Str(_) | Column::Cat { .. }
            ) {
                return Err(EvalError::type_error(format!(
                    "persons.{col} holds strings; pandas cannot sum or average it"
                )));
            }
            // pandas sums an integer column as integers; only floats here.
            let values = match column(persons, col, "persons")? {
                c @ (Column::F64(_) | Column::F32(_)) => float_values(c, col)?,
                other => {
                    return Err(EvalError::unsupported(format!(
                        "groupby sum or mean of a {} column",
                        other.dtype()
                    )));
                }
            };
            let mut groups: HashMap<i64, Kahan> = HashMap::new();
            for (k, v) in keys.iter().zip(&values) {
                groups.entry(*k).or_default().add(*v);
            }
            let hh = ints(column(df, "household_id", "df")?, "df.household_id")?;
            let out: Vec<f64> = hh
                .iter()
                .map(|k| match groups.get(k) {
                    // group_sum with min_count=0: a group of NaN sums to 0.
                    Some(g) if !*mean => g.sum,
                    Some(g) => g.mean(),
                    None => f64::NAN,
                })
                // fillna(0)
                .map(|x| if x.is_nan() { 0.0 } else { x })
                .collect();
            Ok(series(Column::F64(out)))
        }
        Native::CountByHousehold {
            column: col,
            contains,
        } => {
            let l = labels(column(df, col, "df")?, col)?;
            let hh = ints(column(df, "household_id", "df")?, "df.household_id")?;
            let mut counts: HashMap<i64, i64> = HashMap::new();
            for (k, label) in hh.iter().zip(&l) {
                let hit = match (label, contains) {
                    // str.len() > 0; NaN gives NaN, which is not > 0.
                    (Some(s), None) => s.chars().count() > 0,
                    // str.contains(p, na=False)
                    (Some(s), Some(p)) => s.contains(p.as_str()),
                    (None, _) => false,
                };
                if hit {
                    *counts.entry(*k).or_default() += 1;
                }
            }
            // reindex keeps int64 when every key is found, else float64 with
            // NaN; fillna(0) then leaves the dtype as it is.
            if hh.iter().all(|k| counts.contains_key(k)) {
                Ok(series(Column::I64(hh.iter().map(|k| counts[k]).collect())))
            } else {
                Ok(series(Column::F64(
                    hh.iter()
                        .map(|k| counts.get(k).map_or(0.0, |&c| c as f64))
                        .collect(),
                )))
            }
        }
        Native::SplitPart {
            column: col,
            part,
            as_int,
        } => {
            let c = column(df, col, "df")?;
            if !matches!(c, Column::Str(_) | Column::Cat { .. }) {
                return Err(EvalError::unsupported(format!(
                    "astype(str).str.split of a {} column",
                    c.dtype()
                )));
            }
            // astype(str): NaN becomes 'nan'.
            let l = labels(c, col)?;
            let parts: Vec<Option<String>> = l
                .iter()
                .map(|x| {
                    let s = x.as_deref().unwrap_or("nan");
                    s.split('_').nth(*part).map(str::to_string)
                })
                .collect();
            if !*as_int {
                return Ok(series(Column::Str(parts)));
            }
            // fillna(0).astype(int)
            let mut out = Vec::with_capacity(parts.len());
            for x in &parts {
                match x {
                    None => out.push(0),
                    Some(s) => out.push(s.parse::<i64>().map_err(|_| {
                        EvalError::type_error(format!(
                            "ValueError: invalid literal for int() with base 10: '{s}'"
                        ))
                    })?),
                }
            }
            Ok(series(Column::I64(out)))
        }
        Native::VehicleMean {
            column: col,
            key,
            guard,
        } => {
            if let Some(g) = guard
                && !df.has(g)
            {
                return Ok(Value::Float(f64::NAN));
            }
            let vehicles = ctx.table("vehicles")?;
            let types = labels(
                column(vehicles, "vehicle_type", "vehicles")?,
                "vehicle_type",
            )?;
            let values = float_values(column(vehicles, col, "vehicles")?, col)?;
            let mut groups: HashMap<&str, Kahan> = HashMap::new();
            for (t, v) in types.iter().zip(&values) {
                if let Some(t) = t {
                    groups.entry(t.as_str()).or_default().add(*v);
                }
            }
            let keys: Vec<Option<String>> = match key {
                Key::Column(c) => labels(column(df, c, "df")?, c)?,
                Key::Local(name) => match interp.lookup(name)? {
                    Value::Array(s) => match &s.data {
                        Column::Str(_) | Column::Cat { .. } => labels(&s.data, name)?,
                        other if other.dtype().is_float() => {
                            let v = other.to_f64().expect("float");
                            if v.iter().any(|x| !x.is_nan()) {
                                return Err(EvalError::unsupported(format!(
                                    "a vehicle type key '{name}' holding numbers"
                                )));
                            }
                            vec![None; v.len()]
                        }
                        other => {
                            return Err(EvalError::unsupported(format!(
                                "a vehicle type key '{name}' of dtype {}",
                                other.dtype()
                            )));
                        }
                    },
                    other => {
                        return Err(EvalError::type_error(format!(
                            "pd.Series({name}, df.index): {name} is a {}",
                            other.type_name()
                        )));
                    }
                },
            };
            if keys.len() != df.len() {
                return Err(EvalError::type_error(format!(
                    "the key has {} values for {} rows",
                    keys.len(),
                    df.len()
                )));
            }
            let out: Vec<f64> = keys
                .iter()
                .map(|k| {
                    k.as_deref()
                        .and_then(|k| groups.get(k))
                        .map_or(f64::NAN, Kahan::mean)
                })
                .collect();
            Ok(series(Column::F64(out)))
        }
        Native::Lookup {
            table,
            column: col,
            key,
            guard,
            astype_vehicle,
        } => {
            if let Some(g) = guard
                && !df.has(g)
            {
                return Ok(Value::Float(f64::NAN));
            }
            let t = ctx.table(table)?;
            let values = labels(column(t, col, table)?, col)?;
            let mut by_id: HashMap<i64, usize> = HashMap::with_capacity(t.len());
            for (i, id) in t.index.values.iter().enumerate() {
                if by_id.insert(*id, i).is_some() {
                    return Err(EvalError::type_error(format!(
                        "cannot reindex on an axis with duplicate labels ({table} id {id})"
                    )));
                }
            }
            let k = column(df, key, "df")?;
            let ids: Vec<Option<i64>> = match k {
                Column::F64(_) | Column::F32(_) => k
                    .to_f64()
                    .expect("float")
                    .iter()
                    .map(|&x| (x.fract() == 0.0 && x.is_finite()).then_some(x as i64))
                    .collect(),
                other if other.dtype().is_integer() => other
                    .to_i64()
                    .expect("integer")
                    .into_iter()
                    .map(Some)
                    .collect(),
                other => {
                    return Err(EvalError::unsupported(format!(
                        "reindex by a {} key",
                        other.dtype()
                    )));
                }
            };
            let looked: Vec<Option<String>> = ids
                .iter()
                .map(|id| {
                    id.and_then(|id| by_id.get(&id))
                        .and_then(|&i| values[i].clone())
                })
                .collect();
            if !*astype_vehicle {
                return Ok(series(Column::Str(looked)));
            }
            let vehicles = ctx.table("vehicles")?;
            let Column::Cat { categories, .. } = column(vehicles, "vehicle_type", "vehicles")?
            else {
                return Err(EvalError::unsupported(
                    "astype(vehicles.vehicle_type.dtype) when vehicle_type is not categorical",
                ));
            };
            // astype(CategoricalDtype): a label outside the categories is NaN.
            let pos: HashMap<&str, i32> = categories
                .iter()
                .enumerate()
                .map(|(i, c)| (c.as_str(), i as i32))
                .collect();
            let codes = looked
                .iter()
                .map(|l| l.as_deref().and_then(|s| pos.get(s).copied()).unwrap_or(-1))
                .collect();
            Ok(series(Column::Cat {
                codes,
                categories: categories.clone(),
                ordered: false,
            }))
        }
        Native::CostOrDefault {
            cost,
            option,
            default,
        } => {
            let n = df.len();
            let costs: Vec<f64> = match interp.lookup(cost)? {
                Value::Array(s) if s.dtype().is_float() => s.data.to_f64().expect("float"),
                Value::Float(x) => vec![x; n],
                other => {
                    return Err(EvalError::type_error(format!(
                        "{cost}.isna() on a {}",
                        other.type_name()
                    )));
                }
            };
            let options: Vec<Option<String>> = match interp.lookup(option)? {
                Value::Array(s) => match &s.data {
                    Column::Str(_) | Column::Cat { .. } => labels(&s.data, option)?,
                    // Numbers never equal the string.
                    other if other.dtype().is_float() || other.dtype().is_integer() => {
                        vec![None; other.len()]
                    }
                    other => {
                        return Err(EvalError::unsupported(format!(
                            "pd.Series({option}) of dtype {}",
                            other.dtype()
                        )));
                    }
                },
                other => {
                    return Err(EvalError::type_error(format!(
                        "pd.Series({option}, df.index): {option} is a {}",
                        other.type_name()
                    )));
                }
            };
            let d = match interp.lookup(default)? {
                Value::Float(x) => x,
                Value::Int(i) => i as f64,
                other => {
                    return Err(EvalError::type_error(format!(
                        "{default} is a {}, not a number",
                        other.type_name()
                    )));
                }
            };
            if costs.len() != n || options.len() != n {
                return Err(EvalError::type_error("operands differ in length"));
            }
            let out = costs
                .iter()
                .zip(&options)
                .map(|(&c, o)| {
                    if c.is_nan() || o.as_deref() == Some("non_hh_veh") {
                        d
                    } else {
                        c
                    }
                })
                .collect();
            // np.where returns an ndarray.
            Ok(Value::array(Column::F64(out)))
        }
        Native::ObjectWhere { cond, x, y } => object_where(interp, df, cond, x, y),
    }
}

/// One operand of an object `np.where`, row by row.
enum Operand {
    /// Strings (or categorical labels), `None` for NaN.
    Labels(Vec<Option<String>>),
    /// Float values; only NaN may meet strings.
    Floats(Vec<f64>),
}

fn operand(interp: &mut Interp<'_>, df: &Frame, src: &str, n: usize) -> R<Operand> {
    if let Some(s) = src
        .strip_prefix('\'')
        .and_then(|r| r.strip_suffix('\''))
        .filter(|s| !s.contains('\''))
    {
        return Ok(Operand::Labels(vec![Some(s.to_string()); n]));
    }
    // df.get('<column>', np.nan): the column, or NaN when df lacks it.
    if let Some(c) = template("df.get('{}', np.nan)", src)
        && is_column_name(c[0])
    {
        return match df.column(c[0]) {
            None => Ok(Operand::Floats(vec![f64::NAN; n])),
            Some(col @ (Column::Str(_) | Column::Cat { .. })) => {
                Ok(Operand::Labels(labels(col, c[0])?))
            }
            Some(col) if col.dtype().is_float() => {
                Ok(Operand::Floats(col.to_f64().expect("float")))
            }
            Some(col) => Err(EvalError::unsupported(format!(
                "np.where of a {} operand among strings",
                col.dtype()
            ))),
        };
    }
    let v = interp.eval_str(src)?;
    let broadcast = |len: usize| -> R<()> {
        if len == n {
            Ok(())
        } else {
            Err(EvalError::type_error(format!(
                "np.where operand '{src}' has {len} values for {n} rows"
            )))
        }
    };
    match v {
        Value::Float(f) => Ok(Operand::Floats(vec![f; n])),
        Value::Str(s) => Ok(Operand::Labels(vec![Some(s.to_string()); n])),
        Value::Array(s) => {
            broadcast(s.len())?;
            match &s.data {
                Column::Str(_) | Column::Cat { .. } => Ok(Operand::Labels(labels(&s.data, src)?)),
                c if c.dtype().is_float() => Ok(Operand::Floats(c.to_f64().expect("float"))),
                c => Err(EvalError::unsupported(format!(
                    "np.where of a {} operand among strings",
                    c.dtype()
                ))),
            }
        }
        other => Err(EvalError::unsupported(format!(
            "np.where of a {} operand among strings",
            other.type_name()
        ))),
    }
}

/// `np.where(cond, x, y)` where `x` or `y` may be strings, categoricals,
/// or NaN. NumPy turns a categorical into an object array and promotes
/// strings with floats to object, so the result holds strings and NaN
/// (`Column::Str`, `None` for NaN). With two float operands the result is
/// float64. A string beside a number other than NaN is refused: the
/// object array would hold both.
fn object_where(interp: &mut Interp<'_>, df: &Frame, cond: &str, x: &str, y: &str) -> R<Value> {
    let n = df.len();
    let c: Vec<bool> = match interp.eval_str(cond)? {
        Value::Bool(b) => vec![b; n],
        Value::Array(s) => match &s.data {
            Column::Bool(v) if v.len() == n => v.clone(),
            other => {
                return Err(EvalError::unsupported(format!(
                    "np.where condition '{cond}' of dtype {} and length {}",
                    other.dtype(),
                    other.len()
                )));
            }
        },
        other => {
            return Err(EvalError::unsupported(format!(
                "np.where condition '{cond}' that is a {}",
                other.type_name()
            )));
        }
    };
    let a = operand(interp, df, x, n)?;
    let b = operand(interp, df, y, n)?;
    if let (Operand::Floats(p), Operand::Floats(q)) = (&a, &b) {
        let out = (0..n).map(|i| if c[i] { p[i] } else { q[i] }).collect();
        return Ok(Value::array(Column::F64(out)));
    }
    let as_labels = |o: &Operand, src: &str| -> R<Vec<Option<String>>> {
        match o {
            Operand::Labels(l) => Ok(l.clone()),
            Operand::Floats(f) => {
                if f.iter().any(|x| !x.is_nan()) {
                    return Err(EvalError::unsupported(format!(
                        "np.where mixing strings with the numbers of '{src}'"
                    )));
                }
                Ok(vec![None; f.len()])
            }
        }
    };
    let (p, q) = (as_labels(&a, x)?, as_labels(&b, y)?);
    let out = (0..n)
        .map(|i| if c[i] { p[i].clone() } else { q[i].clone() })
        .collect();
    Ok(Value::array(Column::Str(out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_capture_parts() {
        assert_eq!(template("a{}b{}c", "axxbyyc"), Some(vec!["xx", "yy"]));
        assert_eq!(template("a{}b", "ab"), None);
        assert_eq!(template("a{}b", "axbz"), None);
    }

    #[test]
    fn upstream_rows_are_recognized() {
        let pre = "persons.groupby('household_id')['distance_to_work'].mean().reindex(df.household_id).fillna(0)";
        assert_eq!(
            recognize(pre),
            Some(Native::PersonsByHousehold {
                column: "distance_to_work".into(),
                mean: true
            })
        );
        let van = "df[df['already_owned_veh'].str.contains('Van', na=False)].groupby('household_id').size().reindex(df.household_id).fillna(0)";
        assert_eq!(
            recognize(van),
            Some(Native::CountByHousehold {
                column: "already_owned_veh".into(),
                contains: Some("Van".into())
            })
        );
        let age = "df.veh_num3.astype(str).str.split('_').str[1].fillna(0).astype(int)";
        assert_eq!(
            recognize(age),
            Some(Native::SplitPart {
                column: "veh_num3".into(),
                part: 1,
                as_int: true
            })
        );
        let cost = "reindex(vehicles.groupby('vehicle_type')['auto_operating_cost'].mean(), pd.Series(sr3p_veh_option, df.index)) if 'vehicle_occup_3.5' in df.columns else np.nan";
        assert_eq!(
            recognize(cost),
            Some(Native::VehicleMean {
                column: "auto_operating_cost".into(),
                key: Key::Local("sr3p_veh_option".into()),
                guard: Some("vehicle_occup_3.5".into()),
            })
        );
        let range = "reindex(vehicles.groupby('vehicle_type')['Range'].mean(), df.veh_num2)";
        assert_eq!(
            recognize(range),
            Some(Native::VehicleMean {
                column: "Range".into(),
                key: Key::Column("veh_num2".into()),
                guard: None,
            })
        );
        let parent = "reindex(tours['selected_vehicle'], df['parent_tour_id']) if 'selected_vehicle' in df.columns else np.nan";
        assert_eq!(
            recognize(parent),
            Some(Native::Lookup {
                table: "tours".into(),
                column: "selected_vehicle".into(),
                key: "parent_tour_id".into(),
                guard: Some("selected_vehicle".into()),
                astype_vehicle: false,
            })
        );
        let trip =
            "reindex(tours.selected_vehicle, df.tour_id).astype(vehicles.vehicle_type.dtype)";
        assert!(matches!(
            recognize(trip),
            Some(Native::Lookup {
                astype_vehicle: true,
                ..
            })
        ));
        let default = "np.where(sov_auto_op_cost.isna() | (pd.Series(sov_veh_option, df.index) == 'non_hh_veh'), costPerMile, sov_auto_op_cost)";
        assert_eq!(
            recognize(default),
            Some(Native::CostOrDefault {
                cost: "sov_auto_op_cost".into(),
                option: "sov_veh_option".into(),
                default: "costPerMile".into(),
            })
        );
        for w in OBJECT_WHERE {
            assert!(
                matches!(recognize(w), Some(Native::ObjectWhere { .. })),
                "{w}"
            );
        }
        let Some(Native::ObjectWhere { cond, x, y }) = recognize(OBJECT_WHERE[7]) else {
            panic!()
        };
        assert_eq!(
            cond,
            "~_is_non_driving_tour & (df.tour_category == 'atwork') & pd.isna(selected_vehicle)"
        );
        assert_eq!(x, "'non_hh_veh'");
        assert_eq!(y, "selected_vehicle");
        // Rows the evaluator runs are not taken.
        for other in [
            "np.nan",
            "np.where(pd.isna(auto_op_cost), costPerMile, auto_op_cost)",
            "_str_body_type_1.map({'Car': 1, 'Motorcycle': 2, 'Pickup': 3, 'SUV': 4, 'Van': 5}).fillna(-1).astype(int)",
            "num_hh_BEV + num_hh_PEV",
            "df[df['already_owned_veh'].str.contains('V.n', na=False)].groupby('household_id').size().reindex(df.household_id).fillna(0)",
        ] {
            assert_eq!(recognize(other), None, "{other}");
        }
    }

    #[test]
    fn kahan_matches_pandas() {
        // pandas 2.3.2: Series([1e16, 1, 1, -1e16, nan]).groupby(k).sum() is
        // 2.0 and .mean() 0.5; three 0.1 average to 0.10000000000000002.
        let mut k = Kahan::default();
        for v in [1e16, 1.0, 1.0, -1e16, f64::NAN] {
            k.add(v);
        }
        assert_eq!(k.sum, 2.0);
        assert_eq!(k.mean(), 0.5);
        let mut t = Kahan::default();
        for _ in 0..3 {
            t.add(0.1);
        }
        assert_eq!(t.mean(), 0.10000000000000002);
        assert!(Kahan::default().mean().is_nan());
    }
}
