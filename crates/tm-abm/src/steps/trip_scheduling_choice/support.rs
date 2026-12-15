//! Shared mechanics for the two ActivitySim 1.6.0 trip timing choices.
//! ActivitySim, Copyright (c) Zephyr Foundation, BSD-3-Clause.
use crate::config::{ModelSettings, Preprocessor};
use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;
use std::rc::Rc;
use tm_core::table::{Column, Table};
use tm_expr::{Frame, Value};

pub fn ints(t: &Table, name: &str) -> Result<Vec<i64>> {
    t.column(name)?
        .to_i64()
        .ok_or_else(|| Error::new(format!("{name} must be numeric")))
}
pub fn flags(t: &Table, name: &str) -> Result<Vec<bool>> {
    match t.column(name)? {
        Column::Bool(v) => Ok(v.clone()),
        _ => Ok(ints(t, name)?.iter().map(|&v| v != 0).collect()),
    }
}
pub fn validate_keys(raw: &ModelSettings, departure: bool) -> Result<()> {
    let keys = if departure {
        vec![
            "source_file_paths",
            "compute_settings",
            "PREPROCESSOR",
            "alts_preprocessor",
            "SPECIFICATION",
            "CONSTANTS",
        ]
    } else {
        vec![
            "source_file_paths",
            "compute_settings",
            "sharrow_skip",
            "SPEC",
            "COEFFICIENTS",
            "CONSTANTS",
            "LOGIT_TYPE",
            "NESTS",
            "preprocessor",
            "annotate_households",
            "annotate_persons",
            "annotate_tours",
            "annotate_trips",
            "annotate_vehicles",
            "explicit_chunk",
        ]
    };
    for (key, _) in raw.values.iter() {
        if !keys.contains(&key.as_str().unwrap_or_default()) {
            bail!("{}: unknown setting {key:?}", raw.file_name);
        }
    }
    raw.constants()?;
    if !departure
        && let Some(kind) = raw.opt_str("LOGIT_TYPE")?
        && !["MNL", "NL"].contains(&kind.as_str())
    {
        bail!("{}: invalid LOGIT_TYPE {kind}", raw.file_name);
    }
    Ok(())
}
/// Lexicographic weak compositions, matching np.unique(..., axis=1).
pub fn compositions(total: i64, count: usize) -> Vec<Vec<i64>> {
    if count == 0 || total < 0 {
        return Vec::new();
    }
    if count == 1 {
        return vec![vec![total]];
    }
    let mut result = Vec::new();
    for first in 0..=total {
        for tail in compositions(total - first, count - 1) {
            let mut row = vec![first];
            row.extend(tail);
            result.push(row);
        }
    }
    result
}
/// These workflows read numeric specs directly, without eval_coefficients.
/// Keep binary64 coefficients, unlike the usual float32 model-spec path.
pub fn utility(
    p: &mut Pipeline,
    file: &str,
    segment: &str,
    df: &Table,
    locals: &[(String, Value)],
) -> Result<Vec<f64>> {
    let spec = p.config().spec(file)?;
    let col = spec
        .columns
        .iter()
        .position(|s| s == segment)
        .ok_or_else(|| Error::new(format!("{file}: missing segment {segment}")))?;
    let mut rows = Vec::new();
    let mut trig = Vec::new();
    for (row, cells) in spec.rows.iter().zip(&spec.cells) {
        let coef = match &cells[col] {
            crate::pandas_csv::Cell::Float(v) => *v,
            crate::pandas_csv::Cell::Int(v) => *v as f64,
            _ => bail!("{file}: numeric coefficients required by upstream timing workflow"),
        };
        if coef != 0.0 {
            let mut expr = row.expression.replace(
                "np.absolute(df['main_leg_duration'] - 4.5)",
                "np.maximum(df['main_leg_duration'] - 4.5, -(df['main_leg_duration'] - 4.5))",
            );
            // Exact ARC Fourier forms, trip_scheduling_choice.csv:54-57,99-102.
            for (name, factor, cosine) in [
                ("__timing_sin2", 2.0, false),
                ("__timing_cos2", 2.0, true),
                ("__timing_sin4", 4.0, false),
                ("__timing_cos4", 4.0, true),
            ] {
                let call = format!(
                    "np.{}({} * np.pi * (df['start']/48))",
                    if cosine { "cos" } else { "sin" },
                    factor as i32
                );
                if expr.contains(&call) {
                    let start = df
                        .column("start")?
                        .to_f64()
                        .ok_or_else(|| Error::new("start is not numeric"))?;
                    let values = start
                        .iter()
                        .map(|&s| {
                            let x = (factor * std::f64::consts::PI) * (s / 48.0);
                            if cosine {
                                tm_core::math::cos(x)
                            } else {
                                tm_core::math::sin(x)
                            }
                        })
                        .collect();
                    trig.push((name, Value::array(Column::F64(values))));
                    expr = expr.replace(&call, name);
                }
            }
            rows.push((expr, coef));
        }
    }
    if rows.is_empty() {
        bail!("{file}: segment {segment} has no nonzero rows");
    }
    let mut host = p.host();
    for (key, value) in locals {
        host.bind(key, value.clone());
    }
    for (key, value) in trig {
        host.bind(key, value);
    }
    tm_expr::interaction::eval_interaction_utilities(
        &mut host,
        &rows,
        Rc::new(Frame::from_table(df)),
    )
    .map(|(_, u)| u)
    .map_err(|e| Error::new(e.to_string()).context(file))
}
pub fn validate_segment(p: &Pipeline, file: &str, segment: &str) -> Result<()> {
    let spec = p.config().spec(file)?;
    let col = spec
        .columns
        .iter()
        .position(|s| s == segment)
        .ok_or_else(|| Error::new(format!("{file}: missing segment {segment}")))?;
    let mut nonzero = false;
    for cells in &spec.cells {
        nonzero |= match cells[col] {
            crate::pandas_csv::Cell::Int(v) => v != 0,
            crate::pandas_csv::Cell::Float(v) => v != 0.0,
            _ => bail!("{file}: numeric coefficients required"),
        };
    }
    if !nonzero {
        bail!("{file}: segment {segment} has no nonzero rows");
    }
    Ok(())
}

/// Native support for ARC's exact _STOP_COUNT lambda, in assignment order.
/// All other expressions use the existing interpreter and fail if unsupported.
pub fn preprocess(
    p: &mut Pipeline,
    df: &mut Table,
    pre: &Preprocessor,
    locals: &[(String, Value)],
) -> Result<()> {
    const LAMBDA: &str = "lambda exp, trips, tours: (trips.query(exp).groupby('tour_id').size() - 1).reindex(tours.index).fillna(0).astype(np.int8)";
    let rows = crate::steps::expressions::assignment_rows(p, &pre.spec)?;
    let mut tables = Vec::new();
    for name in &pre.tables {
        tables.push((name.clone(), p.frame(name)?));
    }
    let trips = if rows.iter().any(|r| r.expression == LAMBDA) {
        Some(p.dataframe("trips")?)
    } else {
        None
    };
    let mut stop_counts = std::collections::BTreeMap::<(i64, bool, String), i64>::new();
    if let Some(trips) = &trips {
        let tids = ints(trips, "tour_id")?;
        let outbound = flags(trips, "outbound")?;
        let purposes = crate::tours::table::labels(trips.column("purpose")?, "purpose")?;
        for i in 0..trips.len() {
            if let Some(purpose) = &purposes[i] {
                *stop_counts
                    .entry((tids[i], outbound[i], purpose.clone()))
                    .or_default() += 1;
            }
        }
    }
    let has_skims = p.skims().is_some();
    let frame = Rc::new(Frame::from_table(df));
    let mut host = p.host();
    if has_skims {
        host.bind("skim_dict", Value::SkimDict);
    }
    for (k, v) in locals {
        host.bind(k, v.clone());
    }
    for (k, v) in tables {
        host.bind_frame(&k, v);
    }
    host.bind_frame(&pre.df, frame.clone());
    let mut assign = tm_expr::assign::Assigner::new(&mut host, &rows, frame.clone(), None)
        .map_err(|e| Error::new(e.to_string()))?;
    let mut lambda_seen = false;
    for (i, row) in rows.iter().enumerate() {
        let raw = if row.target == "_STOP_COUNT" && row.expression == LAMBDA {
            lambda_seen = true;
            Value::None
        } else if row.expression.starts_with("_STOP_COUNT('") && lambda_seen {
            let Some(query) = row
                .expression
                .strip_prefix("_STOP_COUNT('")
                .and_then(|s| s.strip_suffix("', trips, tours)"))
            else {
                bail!("unsupported _STOP_COUNT call {}", row.expression)
            };
            let Some((direction, purpose)) = query.split_once(" & purpose==\"") else {
                bail!("unsupported stop-count query {query}")
            };
            let direction = match direction {
                "(outbound==True" => true,
                "(outbound==False" => false,
                _ => bail!("unsupported stop-count direction"),
            };
            let Some(purpose) = purpose.strip_suffix("\")") else {
                bail!("unsupported stop-count purpose")
            };
            let values = frame
                .index
                .values
                .iter()
                .map(|id| {
                    let n = stop_counts
                        .get(&(*id, direction, purpose.to_string()))
                        .copied()
                        .unwrap_or(0);
                    if n == 0 { 0 } else { (n - 1) as i8 }
                })
                .collect();
            Value::series(Column::I8(values), frame.index.clone())
        } else {
            assign
                .eval_row(i)
                .map_err(|e| Error::new(e.to_string()).context(&row.expression))?
        };
        assign
            .store(i, raw)
            .map_err(|e| Error::new(e.to_string()))?;
    }
    let result = assign.finish().map_err(|e| Error::new(e.to_string()))?;
    crate::steps::expressions::assign_in_place(df, &result)
}
pub fn preprocess_key(
    p: &mut Pipeline,
    df: &mut Table,
    raw: &ModelSettings,
    key: &str,
    locals: &[(String, Value)],
) -> Result<()> {
    for pre in raw.preprocessors(key)? {
        preprocess(p, df, &pre, locals)?;
    }
    Ok(())
}
/// A diagnostic batch in actual draw order; padding is included in math arrays.
#[derive(Clone, Debug, Default)]
pub struct TimingBatch {
    pub ids: Vec<i64>,
    pub utilities: Vec<f64>,
    pub probabilities: Vec<f64>,
    pub uniforms: Vec<f64>,
    pub choices: Vec<usize>,
}
pub fn choose(
    p: &mut Pipeline,
    ids: &[i64],
    groups: &[Vec<f64>],
    index: &str,
    trace: &str,
) -> Result<TimingBatch> {
    use tm_choice::MatrixRef;
    use tm_choice::logit::{ProbsOptions, draw_and_make_choices, utils_to_probs};
    let width = groups.iter().map(Vec::len).max().unwrap_or(0);
    if width == 0 {
        bail!("{trace}: empty alternatives");
    }
    let mut utility = vec![-999.0; ids.len() * width];
    for (r, g) in groups.iter().enumerate() {
        utility[r * width..r * width + g.len()].copy_from_slice(g);
    }
    let channel = p.channel_for_index(index)?.to_string();
    let (probabilities, uniforms, choices) = if crate::eet::enabled(p)? {
        let zero = crate::eet::validate_utils(&mut utility, width, false);
        let result = crate::eet::make_choices_utility_based_mnl(
            p,
            &channel,
            ids,
            &utility,
            width,
            None,
            false,
            vec![zero],
            trace,
        )?;
        if !result.failed.is_empty() {
            bail!("{trace}: skipped-household reporting for failed timing EET rows is not ported");
        }
        (Vec::new(), vec![0.0; ids.len()], result.positions)
    } else {
        let skip = p.skip_failed_choices()?;
        let probs = utils_to_probs(
            MatrixRef::new(&utility, ids.len(), width).map_err(|e| Error::new(e.to_string()))?,
            ProbsOptions::default(),
            skip,
        )
        .map_err(|e| Error::new(e.to_string()))?;
        if !probs.failed.is_empty() {
            bail!(
                "{trace}: skipped-household reporting for failed timing probability rows is not ported"
            );
        }
        let (choice, rand) = draw_and_make_choices(
            p.rng_mut(),
            &channel,
            ids,
            MatrixRef::new(&probs.probs, ids.len(), width)
                .map_err(|e| Error::new(e.to_string()))?,
            false,
            skip,
        )
        .map_err(|e| Error::new(e.to_string()))?;
        if !choice.failed.is_empty() {
            bail!(
                "{trace}: skipped-household reporting for failed timing choice rows is not ported"
            );
        }
        (
            probs.probs,
            rand,
            choice
                .choices
                .iter()
                .map(|&v| if v < 0 { 0 } else { v as usize })
                .collect(),
        )
    };
    for (i, &pos) in choices.iter().enumerate() {
        if pos >= groups[i].len() {
            bail!("{trace}: selected padded alternative");
        }
    }
    Ok(TimingBatch {
        ids: ids.to_vec(),
        utilities: utility,
        probabilities,
        uniforms,
        choices,
    })
}
pub fn annotations(
    p: &mut Pipeline,
    raw: &ModelSettings,
    locals: &[(String, Value)],
) -> Result<()> {
    for name in ["trips", "tours", "vehicles", "persons", "households"] {
        if let Some(pre) = raw.preprocessor(&format!("annotate_{name}"))? {
            let mut df = p.dataframe(name)?;
            preprocess(p, &mut df, &pre, locals)?;
            p.add_table(df)?;
        }
    }
    Ok(())
}
