//! The chooser-by-alternative tables that interaction specs run over, and
//! the column pruning ActivitySim applies before building them.
//!
//! - [`interaction_dataset`], every alternative for every chooser
//!   (`logit.interaction_dataset`, `core/logit.py:807-884`), used by
//!   `interaction_sample`.
//! - [`join_sampled_alternatives`], sampled alternatives joined with their
//!   chooser (`alternatives.join(choosers, how="left", rsuffix="_chooser")`,
//!   `core/interaction_sample_simulate.py:198`), used by
//!   `interaction_sample_simulate`.
//! - [`drop_unused_columns`], `util.drop_unused_columns`
//!   (`core/util.py:677-760`).

use std::collections::BTreeSet;
use std::rc::Rc;

use tm_core::table::Column;
use tm_expr::Value;
use tm_expr::value::{Frame, Index};

use crate::error::{Result, bail};

/// The identifiers `re.findall(r"[a-zA-Z_][a-zA-Z0-9_]*", text)` finds
/// (`core/util.py:692-696`), added to `out`.
pub fn identifiers(text: &str, out: &mut BTreeSet<String>) {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.insert(text[start..i].to_string());
        } else {
            i += 1;
        }
    }
}

/// A string bound in `locals`, if any (`locals_d.get(name, None)`).
fn local_str<'a>(locals: &'a [(String, Value)], name: &str) -> Option<&'a str> {
    locals
        .iter()
        .rev()
        .find(|(k, _)| k == name)
        .and_then(|(_, v)| v.as_str())
}

/// `util.drop_unused_columns(choosers, spec, locals_d, custom_chooser=None,
/// sharrow_enabled=False, additional_columns)` (`core/util.py:677-760`):
/// keep the columns whose names appear as identifiers in a spec expression,
/// `household_id`, the additional columns, and, when `locals` is not empty,
/// the columns named by `orig_col_name`, `dest_col_name`, and
/// `pnr_lot_dest_col_name`, plus `last_outbound_stop` and
/// `last_inbound_stop`. Kept columns stay in their order.
///
/// With `timeframe` bound to `"trip"`, the trip key columns are kept too
/// ([`trip_key_columns`]).
pub fn drop_unused_columns(
    frame: &Frame,
    expressions: &[&str],
    locals: &[(String, Value)],
    additional_columns: &[&str],
) -> Result<Frame> {
    let mut keep = BTreeSet::new();
    for e in expressions {
        identifiers(e, &mut keep);
    }
    keep.extend(additional_columns.iter().map(|s| s.to_string()));
    // core/util.py:701
    keep.insert("household_id".to_string());
    if !locals.is_empty() {
        for name in ["orig_col_name", "dest_col_name", "pnr_lot_dest_col_name"] {
            if let Some(c) = local_str(locals, name) {
                keep.insert(c.to_string());
            }
        }
        if local_str(locals, "timeframe") == Some("trip") {
            keep.extend(trip_key_columns(locals));
        }
        // core/util.py:728-729
        keep.insert("last_outbound_stop".to_string());
        keep.insert("last_inbound_stop".to_string());
    }
    let mut out = Frame::new(frame.index.clone());
    for (n, c) in frame.names.iter().zip(&frame.columns) {
        if keep.contains(n) {
            out.names.push(n.clone());
            out.columns.push(c.clone());
        }
    }
    Ok(out)
}

/// The skim wrapper bound in `locals` under `name`, if any.
fn local_wrapper<'a>(
    locals: &'a [(String, Value)],
    name: &str,
) -> Option<&'a tm_expr::value::SkimWrapper> {
    locals
        .iter()
        .rev()
        .find(|(k, _)| k == name)
        .and_then(|(_, v)| match v {
            Value::Skim(w) => Some(w.as_ref()),
            _ => None,
        })
}

/// The columns the `timeframe == "trip"` branch of `drop_unused_columns`
/// keeps (`core/util.py:707-726`): `ORIGIN` (else `od_skims`' origin key),
/// `DESTINATION` (else `od_skims`' destination key), `PARKING`, the
/// destination key of `dnt_skims` (the primary origin), the destination key
/// of `dp_skims` (the stop's onward destination), and `trip_period`.
pub fn trip_key_columns(locals: &[(String, Value)]) -> Vec<String> {
    let orig = local_str(locals, "ORIGIN")
        .map(str::to_string)
        .or_else(|| local_wrapper(locals, "od_skims").map(|w| w.orig_key.clone()));
    let dest = local_str(locals, "DESTINATION")
        .map(str::to_string)
        .or_else(|| local_wrapper(locals, "od_skims").map(|w| w.dest_key.clone()));
    let stop = local_wrapper(locals, "dp_skims").map(|w| w.dest_key.clone());
    let parking = local_str(locals, "PARKING").map(str::to_string);
    let primary_origin = local_wrapper(locals, "dnt_skims").map(|w| w.dest_key.clone());
    let mut out: Vec<String> = [orig, dest, parking, primary_origin, stop]
        .into_iter()
        .flatten()
        .collect();
    out.push("trip_period".to_string());
    out
}

/// Whether index values never decrease (`Index.is_monotonic_increasing`).
pub fn is_monotonic_increasing(ids: &[i64]) -> bool {
    ids.windows(2).all(|w| w[0] <= w[1])
}

fn is_unique(ids: &[i64]) -> bool {
    let mut v = ids.to_vec();
    v.sort_unstable();
    v.windows(2).all(|w| w[0] != w[1])
}

/// `logit.interaction_dataset(choosers, alternatives, sample_size=None)`
/// (`core/logit.py:807-884`) when every alternative is kept: the
/// alternatives tiled once per chooser (`np.tile`, `:857`), keeping their
/// index (`alternatives.take(sample)`, `:859`), followed by each chooser
/// column repeated once per alternative (`np.repeat`, `:873-875`). A chooser
/// column whose name the alternatives already use gets `_chooser` appended
/// (`:874`). Rows are chooser-major.
pub fn interaction_dataset(choosers: &Frame, alternatives: &Frame) -> Result<Frame> {
    // core/logit.py:836-843
    if !is_unique(&choosers.index.values) {
        bail!("ERROR: choosers index is not unique, sample will not work correctly");
    }
    if !is_unique(&alternatives.index.values) {
        bail!("ERROR: alternatives index is not unique, sample will not work correctly");
    }
    let nc = choosers.len();
    let na = alternatives.len();
    let tile: Vec<usize> = (0..nc).flat_map(|_| 0..na).collect();
    let mut out = alternatives.take(&tile);
    let repeat: Vec<usize> = (0..nc).flat_map(|c| std::iter::repeat_n(c, na)).collect();
    for (n, c) in choosers.names.iter().zip(&choosers.columns) {
        let name = if alternatives.has(n) {
            format!("{n}_chooser")
        } else {
            n.clone()
        };
        out.set(&name, c.take(&repeat));
    }
    Ok(out)
}

/// `alternatives.join(choosers, how="left", rsuffix="_chooser")`
/// (`core/interaction_sample_simulate.py:198`): each alternative row gets
/// the columns of the chooser with the same index value. A chooser column
/// whose name the alternatives already use gets `_chooser` appended. Every
/// alternative row must have its chooser (pandas would fill NaN).
pub fn join_sampled_alternatives(alternatives: &Frame, choosers: &Frame) -> Result<Frame> {
    let mut by_id = std::collections::HashMap::with_capacity(choosers.len());
    for (i, &id) in choosers.index.values.iter().enumerate() {
        if by_id.insert(id, i).is_some() {
            bail!("choosers index is not unique (id {id})");
        }
    }
    let mut rows = Vec::with_capacity(alternatives.len());
    for &id in &alternatives.index.values {
        match by_id.get(&id) {
            Some(&r) => rows.push(r),
            None => bail!("sampled alternative for chooser {id}, who is not among the choosers"),
        }
    }
    let mut out = alternatives.clone();
    for (n, c) in choosers.names.iter().zip(&choosers.columns) {
        let name = if alternatives.has(n) {
            format!("{n}_chooser")
        } else {
            n.clone()
        };
        out.set(&name, c.take(&rows));
    }
    Ok(out)
}

/// A frame with this index and these columns, in order.
pub fn frame_with(index: Rc<Index>, columns: Vec<(&str, Column)>) -> Frame {
    let mut f = Frame::new(index);
    for (n, c) in columns {
        f.set(n, c);
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_follow_the_regex() {
        let mut s = BTreeSet::new();
        identifiers("@np.minimum(np.log(df.pick_count/df.prob), 60)", &mut s);
        identifiers("@(_DIST-15.0).clip(0)", &mut s);
        identifiers("1e5 + x2", &mut s);
        let got: Vec<&str> = s.iter().map(String::as_str).collect();
        assert_eq!(
            got,
            [
                "_DIST",
                "clip",
                "df",
                "e5",
                "log",
                "minimum",
                "np",
                "pick_count",
                "prob",
                "x2"
            ]
        );
    }

    #[test]
    fn cross_join_tiles_alternatives_and_suffixes_clashes() {
        let mut ch = Frame::new(Index::new(Some("person_id"), vec![7, 9]));
        ch.set("zone_id", Column::I64(vec![1, 2]));
        ch.set("age", Column::I64(vec![30, 40]));
        let mut alts = Frame::new(Index::new(Some("zone_id"), vec![10, 20, 30]));
        alts.set("zone_id", Column::I64(vec![10, 20, 30]));
        let df = interaction_dataset(&ch, &alts).unwrap();
        assert_eq!(df.index.values, vec![10, 20, 30, 10, 20, 30]);
        assert_eq!(df.names, ["zone_id", "zone_id_chooser", "age"]);
        assert_eq!(
            df.column("age"),
            Some(&Column::I64(vec![30, 30, 30, 40, 40, 40]))
        );
    }

    #[test]
    fn pruning_keeps_spec_names_and_ids() {
        let mut f = Frame::new(Index::new(Some("person_id"), vec![1]));
        for n in ["a", "b", "household_id", "home_zone_id", "tdd"] {
            f.set(n, Column::I64(vec![0]));
        }
        let locals = vec![("orig_col_name".to_string(), Value::str("home_zone_id"))];
        let g = drop_unused_columns(&f, &["@df.b * 2"], &locals, &["tdd"]).unwrap();
        assert_eq!(g.names, ["b", "household_id", "home_zone_id", "tdd"]);
    }

    /// The trip branch (`core/util.py:707-726`) keeps the skim wrappers' key
    /// columns and `trip_period`, as trip destination's sample locals give
    /// them.
    #[test]
    fn trip_pruning_keeps_skim_keys() {
        let mut f = Frame::new(Index::new(Some("trip_id"), vec![1]));
        for n in [
            "origin",
            "tour_leg_dest",
            "trip_period",
            "purpose",
            "trip_num",
            "household_id",
        ] {
            f.set(n, Column::I64(vec![0]));
        }
        let w = |o: &str, d: &str| crate::host::skim_wrapper(o, d, None, None);
        let locals = vec![
            ("timeframe".to_string(), Value::str("trip")),
            ("od_skims".to_string(), w("origin", "dest_taz")),
            ("dp_skims".to_string(), w("dest_taz", "tour_leg_dest")),
            ("dnt_skims".to_string(), w("dest_taz", "origin")),
        ];
        let g = drop_unused_columns(&f, &["@df.purpose"], &locals, &[]).unwrap();
        assert_eq!(
            g.names,
            [
                "origin",
                "tour_leg_dest",
                "trip_period",
                "purpose",
                "household_id"
            ]
        );
        // ORIGIN and DESTINATION, when bound, name the columns instead.
        let mut l2 = locals.clone();
        l2.push(("ORIGIN".to_string(), Value::str("trip_num")));
        let g = drop_unused_columns(&f, &[], &l2, &[]).unwrap();
        assert!(g.has("trip_num"));
    }
}
