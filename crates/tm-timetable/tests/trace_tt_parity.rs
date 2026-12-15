//! The timetable and the time-window overlap helpers against every call a
//! real ActivitySim 1.6.0 run made (`fixtures/prototype_mtc/trace_tt`,
//! written by `reference/activitysim/build_timetable_fixtures.py`).
//!
//! Each recorded call is replayed from the window array recorded just
//! before it, with the recorded arguments, and its result (and for calls
//! that change windows, the window array after it) is compared exactly,
//! dtype included. The person windows after each scheduling step are
//! compared with the main trace's `person_windows` checkpoint, starting from
//! the checkpoint before the step and replaying the step's recorded
//! assignments.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{CASE, SOURCE, Step, Table, grid_i64, ints};
use serde_json::Value as Json;
use tm_core::table::Column;
use tm_parity::{Comparison, ledger};
use tm_timetable::{Grid, TimeTable, Windows, create_timetable_windows, overlap};

const CRITERION: &str = "exact, values and NumPy dtype";

/// Totals for one ledger piece.
#[derive(Default)]
struct Piece {
    calls: usize,
    values: usize,
    failures: usize,
    first: Option<String>,
    dtypes: BTreeSet<String>,
}

impl Piece {
    fn fail(&mut self, why: String) {
        self.failures += 1;
        if self.first.is_none() {
            self.first = Some(why);
        }
    }

    /// Compare two integer arrays exactly.
    fn compare(&mut self, what: &str, mine: &[i64], rec: &[i64]) {
        if mine.len() != rec.len() {
            self.fail(format!(
                "{what}: {} values, trace has {}",
                mine.len(),
                rec.len()
            ));
            return;
        }
        self.values += rec.len();
        let c = tm_parity::compare_exact(mine, rec);
        self.failures += c.failures;
        if let Some((i, a, b)) = c.first_failure
            && self.first.is_none()
        {
            self.first = Some(format!("{what}: value {i} is {a}, trace has {b}"));
        }
    }

    fn dtype(&mut self, what: &str, mine: &str, rec: &str) {
        self.dtypes.insert(rec.to_string());
        if mine != rec {
            self.fail(format!("{what}: dtype {mine}, trace has {rec}"));
        }
    }

    fn windows(&mut self, what: &str, mine: &Windows, rec: &Windows) {
        // the recorded window tables are int8 (read as Column::I8 or refused)
        self.dtypes.insert("int8 windows".into());
        if mine.row_ids != rec.row_ids || mine.periods != rec.periods {
            self.fail(format!("{what}: window rows or periods differ"));
            return;
        }
        let a: Vec<i64> = mine.values.iter().map(|&x| i64::from(x)).collect();
        let b: Vec<i64> = rec.values.iter().map(|&x| i64::from(x)).collect();
        self.compare(what, &a, &b);
    }
}

#[derive(Default)]
struct Ledger {
    pieces: BTreeMap<String, Piece>,
}

impl Ledger {
    fn piece(&mut self, name: &str) -> &mut Piece {
        self.pieces.entry(name.to_string()).or_default()
    }

    /// Record every piece, then fail on the first piece that did not pass.
    fn finish(self, case: &str, note_extra: &str) {
        let mut failed = Vec::new();
        for (name, p) in &self.pieces {
            let cmp = Comparison {
                criterion: CRITERION.to_string(),
                count: p.values,
                failures: p.failures,
                max_abs_err: 0.0,
                max_rel_err: 0.0,
                first_failure: p.first.clone().map(|f| (0, f, String::new())),
            };
            let note = format!(
                "{} calls replayed; recorded dtypes {}{}",
                p.calls,
                p.dtypes.iter().cloned().collect::<Vec<_>>().join(", "),
                note_extra
            );
            println!(
                "{name:<48} {:>4} calls {:>8} values {:>3} outside  {}",
                p.calls,
                p.values,
                p.failures,
                if cmp.passed() { "pass" } else { "FAIL" }
            );
            if !ledger::record(SOURCE, name, case, &cmp, &note) {
                failed.push((name.clone(), cmp, note));
            }
        }
        // ledger::check re-records the failing piece and panics with its details.
        for (name, cmp, note) in failed {
            ledger::check(SOURCE, &name, case, &cmp, &note);
        }
    }
}

fn arg(args: &Table, name: &str) -> Vec<i64> {
    ints(args.column(name))
}

fn bools(v: &[bool]) -> Vec<i64> {
    v.iter().map(|&b| i64::from(b)).collect()
}

fn result_dtype(call: &Json) -> String {
    call["result"]["dtype"]
        .as_str()
        .unwrap_or("None")
        .to_string()
}

/// Replay one `tt_method` call on `tt` (already holding the windows before
/// the call). Compares the result and returns the piece name.
fn replay_method(step: &Step, call: &Json, tt: &mut TimeTable, piece: &mut Piece) {
    let method = call["method"].as_str().expect("method");
    let id = call["id"].as_i64().unwrap_or(-1);
    let what = format!("{} call {id} {method}", step.label());
    let args = call["files"]["args"].as_str().map(|rel| step.table(rel));
    let a = |name: &str| arg(args.as_ref().expect("args"), name);
    let rec = |piece: &mut Piece| -> Option<std::rc::Rc<Table>> {
        match call["files"]["result"].as_str() {
            Some(rel) => Some(step.table(rel)),
            None => {
                piece.fail(format!("{what}: no recorded result"));
                None
            }
        }
    };
    let one_d = |t: &Table| ints(t.column("result"));
    match method {
        "tour_available" => {
            let got = tt.tour_available(&a("window_row_ids"), &a("tdds"));
            match (got, rec(piece)) {
                (Ok(v), Some(r)) => {
                    piece.dtype(&what, "bool", &result_dtype(call));
                    piece.compare(&what, &bools(&v), &one_d(&r));
                }
                (Err(e), _) => piece.fail(format!("{what}: {e}")),
                _ => {}
            }
        }
        "previous_tour_ends" | "previous_tour_begins" => {
            let (ids, periods) = (a("window_row_ids"), a("periods"));
            let got = if method == "previous_tour_ends" {
                tt.previous_tour_ends(&ids, &periods)
            } else {
                tt.previous_tour_begins(&ids, &periods)
            };
            match (got, rec(piece)) {
                (Ok(v), Some(r)) => {
                    piece.dtype(&what, "bool", &result_dtype(call));
                    piece.compare(&what, &bools(&v), &one_d(&r));
                }
                (Err(e), _) => piece.fail(format!("{what}: {e}")),
                _ => {}
            }
        }
        "adjacent_window_before" | "adjacent_window_after" => {
            let (ids, periods) = (a("window_row_ids"), a("periods"));
            let got = if method == "adjacent_window_before" {
                tt.adjacent_window_before(&ids, &periods)
            } else {
                tt.adjacent_window_after(&ids, &periods)
            };
            match (got, rec(piece)) {
                (Ok(v), Some(r)) => {
                    piece.dtype(&what, "int32", &result_dtype(call));
                    let v: Vec<i64> = v.iter().map(|&x| i64::from(x)).collect();
                    piece.compare(&what, &v, &one_d(&r));
                }
                (Err(e), _) => piece.fail(format!("{what}: {e}")),
                _ => {}
            }
        }
        "remaining_periods_available" => {
            let got =
                tt.remaining_periods_available(&a("window_row_ids"), &a("starts"), &a("ends"));
            match (got, rec(piece)) {
                (Ok(v), Some(r)) => {
                    piece.dtype(&what, "int64", &result_dtype(call));
                    piece.compare(&what, &v, &one_d(&r));
                }
                (Err(e), _) => piece.fail(format!("{what}: {e}")),
                _ => {}
            }
        }
        "max_time_block_available" => {
            let got = tt.max_time_block_available(&a("window_row_ids"));
            match (got, rec(piece)) {
                (Ok(v), Some(r)) => {
                    piece.dtype(&what, "uint8", &result_dtype(call));
                    let v: Vec<i64> = v.iter().map(|&x| i64::from(x)).collect();
                    piece.compare(&what, &v, &one_d(&r));
                }
                (Err(e), _) => piece.fail(format!("{what}: {e}")),
                _ => {}
            }
        }
        "slice_windows_by_row_id" | "pairwise_available" | "individually_available" => {
            let (got, dtype): (Result<Grid<i64>, _>, &str) = match method {
                "slice_windows_by_row_id" => (
                    tt.slice_windows_by_row_id(&a("window_row_ids"))
                        .map(|g| Grid {
                            rows: g.rows,
                            cols: g.cols,
                            data: g.data.iter().map(|&x| i64::from(x)).collect(),
                        }),
                    "int8",
                ),
                "pairwise_available" => (
                    tt.pairwise_available(&a("window1_row_ids"), &a("window2_row_ids")),
                    "int64",
                ),
                _ => (tt.individually_available(&a("window_row_ids")), "int64"),
            };
            match (got, rec(piece)) {
                (Ok(g), Some(r)) => {
                    piece.dtype(&what, dtype, &result_dtype(call));
                    let want = grid_i64(&r);
                    if (g.rows, g.cols) != (want.rows, want.cols) {
                        piece.fail(format!(
                            "{what}: shape {}x{}, trace {}x{}",
                            g.rows, g.cols, want.rows, want.cols
                        ));
                    } else {
                        piece.compare(&what, &g.data, &want.data);
                    }
                }
                (Err(e), _) => piece.fail(format!("{what}: {e}")),
                _ => {}
            }
        }
        "assign" | "assign_subtour_mask" => {
            let (ids, tdds) = (a("window_row_ids"), a("tdds"));
            let got = if method == "assign" {
                tt.assign(&ids, &tdds)
            } else {
                tt.assign_subtour_mask(&ids, &tdds)
            };
            if let Err(e) = got {
                piece.fail(format!("{what}: {e}"));
            }
        }
        "assign_footprints" => {
            let fp = grid_i64(&step.file(call, "arg_footprints"));
            let fp = Grid {
                rows: fp.rows,
                cols: fp.cols,
                data: fp.data.iter().map(|&x| x as i8).collect(),
            };
            if let Err(e) = tt.assign_footprints(&a("window_row_ids"), &fp) {
                piece.fail(format!("{what}: {e}"));
            }
        }
        "replace_table" => match tt.replace_table() {
            Ok((name, w)) => {
                if Some(name.as_str()) != tt.table_name() {
                    piece.fail(format!("{what}: table name {name}"));
                }
                let rec = step.windows(call["windows_before"].as_str().expect("windows_before"));
                piece.windows(&what, &w, &rec);
            }
            Err(e) => piece.fail(format!("{what}: {e}")),
        },
        other => piece.fail(format!(
            "{what}: method {other} is not replayed by this test"
        )),
    }
    if call["mutates"].as_bool() == Some(true) {
        let after = step.windows(call["windows_after"].as_str().expect("windows_after"));
        piece.windows(
            &format!("{what} windows after"),
            &tt.get_windows_df(),
            &after,
        );
    }
}

/// Every recorded TimeTable method call, replayed from the windows recorded
/// before it. One ledger piece per method.
#[test]
fn every_recorded_timetable_call() {
    let steps = common::steps();
    let inits = common::inits(&steps);
    let mut ledger = Ledger::default();
    let mut seen = 0usize;
    for step in &steps {
        for call in step.calls() {
            if call["kind"] != "tt_method" {
                continue;
            }
            seen += 1;
            let method = call["method"].as_str().expect("method");
            let before = step.windows(call["windows_before"].as_str().expect("windows_before"));
            let mut tt = inits.timetable(call["tt"].as_i64().expect("tt"), before);
            let piece = ledger.piece(&format!("Timetable: {method}"));
            piece.calls += 1;
            replay_method(step, call, &mut tt, piece);
        }
    }
    assert!(seen > 0, "trace_tt holds no TimeTable method calls");
    ledger.finish(CASE, "");
}

/// Footprints built at `TimeTable(...)` and the empty tables from
/// `create_timetable_windows`.
#[test]
fn footprints_and_empty_windows() {
    let steps = common::steps();
    let mut ledger = Ledger::default();
    for step in &steps {
        for call in step.calls() {
            let id = call["id"].as_i64().unwrap_or(-1);
            match call["kind"].as_str() {
                Some("tt_init") => {
                    let what = format!("{} call {id} tt_init", step.label());
                    let alts =
                        common::tdd_alts(&step.table(call["tdd_alts"].as_str().expect("tdd_alts")));
                    let w = step.windows(call["windows"].as_str().expect("windows"));
                    let p = ledger.piece("Timetable: tdd footprints");
                    p.calls += 1;
                    match TimeTable::new(w, &alts, call["table_name"].as_str()) {
                        Ok(tt) => {
                            p.dtype(
                                &what,
                                "int64",
                                call["footprints_dtype"].as_str().unwrap_or("?"),
                            );
                            let rec = grid_i64(&step.file(call, "footprints"));
                            let mine = tt.tdd_footprints();
                            if (mine.rows, mine.cols) != (rec.rows, rec.cols) {
                                p.fail(format!("{what}: footprint shape differs"));
                            } else {
                                p.compare(&what, &mine.data, &rec.data);
                            }
                        }
                        Err(e) => p.fail(format!("{what}: {e}")),
                    }
                }
                Some("create_timetable_windows") => {
                    let what = format!("{} call {id} create_timetable_windows", step.label());
                    let alts =
                        common::tdd_alts(&step.table(call["tdd_alts"].as_str().expect("tdd_alts")));
                    let rows = step
                        .table(call["rows_index"].as_str().expect("rows_index"))
                        .index
                        .clone()
                        .expect("rows index");
                    let mine = create_timetable_windows(&rows, &alts);
                    let rec = step.windows(call["result"].as_str().expect("result"));
                    let p = ledger.piece("Timetable: create_timetable_windows");
                    p.calls += 1;
                    let dtypes: Vec<&str> = call["dtypes"]
                        .as_array()
                        .map(|v| v.iter().filter_map(Json::as_str).collect())
                        .unwrap_or_default();
                    p.dtype(&what, "int8", &dtypes.join(","));
                    let cols: Vec<String> = mine.periods.iter().map(i64::to_string).collect();
                    let rec_cols: Vec<String> = call["columns"]
                        .as_array()
                        .map(|v| {
                            v.iter()
                                .filter_map(|c| c.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    if cols != rec_cols {
                        p.fail(format!("{what}: columns {cols:?}, trace has {rec_cols:?}"));
                    }
                    p.windows(&what, &mine, &rec);
                }
                _ => {}
            }
        }
    }
    ledger.finish(CASE, "");
}

/// Replays each TimeTable object from its creation through every recorded
/// change, across steps, and checks the windows recorded before every call
/// against the replayed state.
#[test]
fn window_state_between_calls() {
    let steps = common::steps();
    let inits = common::inits(&steps);
    let mut ledger = Ledger::default();
    let mut tables: BTreeMap<i64, TimeTable> = BTreeMap::new();
    for step in &steps {
        for call in step.calls() {
            let tt_no = call["tt"].as_i64();
            match call["kind"].as_str() {
                Some("tt_init") => {
                    let tt_no = tt_no.expect("tt");
                    let w = inits.by_tt[&tt_no].2.clone();
                    tables.insert(tt_no, inits.timetable(tt_no, w));
                }
                Some("tt_method") | Some("overlap") => {
                    let tt_no = tt_no.expect("tt");
                    let key = if call["kind"] == "overlap" {
                        "windows"
                    } else {
                        "windows_before"
                    };
                    let rec = step.windows(call[key].as_str().expect("windows"));
                    let tt = tables.get_mut(&tt_no).expect("tt created before use");
                    let what = format!("{} call {} {}", step.label(), call["id"], call["label"]);
                    let p = ledger.piece("Timetable: windows carried between calls");
                    p.calls += 1;
                    p.dtypes.insert("int8".into());
                    p.windows(&what, &tt.get_windows_df(), &rec);
                    if call["mutates"].as_bool() == Some(true) {
                        // apply the change to the carried state
                        let mut scratch = Ledger::default();
                        replay_method(step, call, tt, scratch.piece("scratch"));
                    }
                }
                _ => {}
            }
        }
    }
    ledger.finish(
        CASE,
        "; each TimeTable replayed from its creation, the person table across steps 10 to 22",
    );
}

fn overlap_persons(t: &Table) -> (Vec<i64>, Vec<i64>, Vec<bool>) {
    let ids = t.index.clone().expect("persons index");
    let hh = ints(t.column("household_id"));
    let adult = match t.column("adult") {
        Column::Bool(v) => v.clone(),
        other => panic!("adult is {}", other.dtype()),
    };
    (ids, hh, adult)
}

/// `hh_time_window_overlap`, `person_time_window_overlap`, and
/// `person_max_window` from the windows each call read.
#[test]
fn overlap_helpers() {
    let steps = common::steps();
    let inits = common::inits(&steps);
    let mut ledger = Ledger::default();
    let mut seen = 0;
    for step in &steps {
        for call in step.calls() {
            if call["kind"] != "overlap" {
                continue;
            }
            seen += 1;
            let function = call["function"].as_str().expect("function");
            let what = format!("{} call {} {function}", step.label(), call["id"]);
            let w = step.windows(call["windows"].as_str().expect("windows"));
            let tt = inits.timetable(call["tt"].as_i64().expect("tt"), w);
            let persons_t = step.table(
                call["inputs"]["persons"]["table"]
                    .as_str()
                    .expect("persons"),
            );
            let (ids, hh, adult) = overlap_persons(&persons_t);
            let persons = overlap::Persons {
                person_id: &ids,
                household_id: &hh,
                adult: &adult,
            };
            let rec = step.file(call, "result");
            let p = ledger.piece(&format!("Overlap: {function}"));
            p.calls += 1;
            let table = match function {
                "hh_time_window_overlap" => {
                    let households = step
                        .table(
                            call["inputs"]["households"]["table"]
                                .as_str()
                                .expect("households"),
                        )
                        .index
                        .clone()
                        .expect("households index");
                    Some(overlap::hh_time_window_overlap(&tt, &households, &persons))
                }
                "person_time_window_overlap" => {
                    Some(overlap::person_time_window_overlap(&tt, &persons))
                }
                "person_max_window" => {
                    match overlap::person_max_window(&tt, &ids) {
                        Ok(m) => {
                            p.dtype(
                                &what,
                                if m.float64 { "float64" } else { "int64" },
                                &result_dtype(call),
                            );
                            p.compare(&what, &m.values, &ints(rec.column("result")));
                            if rec.index.as_ref() != Some(&ids) {
                                p.fail(format!("{what}: index differs"));
                            }
                        }
                        Err(e) => p.fail(format!("{what}: {e}")),
                    }
                    None
                }
                other => {
                    p.fail(format!("{what}: {other} is not replayed by this test"));
                    None
                }
            };
            if let Some(result) = table {
                match result {
                    Ok(t) => {
                        let rec_cols: Vec<String> = call["result"]["columns"]
                            .as_array()
                            .expect("columns")
                            .iter()
                            .map(|c| c.as_str().expect("str").to_string())
                            .collect();
                        let rec_dtypes: Vec<String> = call["result"]["dtypes"]
                            .as_array()
                            .expect("dtypes")
                            .iter()
                            .map(|c| c.as_str().expect("str").to_string())
                            .collect();
                        if t.column_names() != rec_cols.as_slice() {
                            p.fail(format!(
                                "{what}: columns {:?}, trace has {rec_cols:?}",
                                t.column_names()
                            ));
                        }
                        if Some(t.index()) != rec.index.as_deref() {
                            p.fail(format!("{what}: index differs"));
                        }
                        for (name, dt) in rec_cols.iter().zip(&rec_dtypes) {
                            let Ok(mine) = t.column(name) else { continue };
                            p.dtype(
                                &format!("{what} column {name}"),
                                mine.dtype().numpy_name(),
                                dt,
                            );
                            p.compare(
                                &format!("{what} column {name}"),
                                &ints(mine),
                                &ints(rec.column(name)),
                            );
                        }
                    }
                    Err(e) => p.fail(format!("{what}: {e}")),
                }
            }
        }
    }
    assert!(seen > 0, "trace_tt holds no overlap calls");
    ledger.finish(CASE, "");
}

/// The person windows after each scheduling step: start from the main
/// trace's `person_windows` checkpoint before the step, replay the step's
/// recorded changes to the person timetable, compare with the checkpoint
/// after the step.
#[test]
fn person_windows_after_each_scheduling_step() {
    let steps = common::steps();
    let inits = common::inits(&steps);
    let person_tt = inits
        .by_tt
        .iter()
        .find(|(_, (name, _, _))| name.as_deref() == Some("person_windows"))
        .map(|(&k, _)| k)
        .expect("a person_windows TimeTable");
    let mut cases = Vec::new();
    for step in &steps {
        if !matches!(step.number, 10 | 15 | 18 | 22) {
            continue;
        }
        let dir = step
            .dir
            .file_name()
            .expect("name")
            .to_string_lossy()
            .to_string();
        let (cin, cout) = common::person_window_checkpoints(&dir);
        let mut tt = inits.timetable(person_tt, cin.clone());
        let piece_name = "Timetable: person_windows after step".to_string();
        let mut assigns = 0;
        let mut step_ledger = Ledger::default();
        let p = step_ledger.piece(&piece_name);
        p.calls = 1;
        p.dtypes.insert("int8".into());
        for call in step.calls() {
            if call["kind"] != "tt_method" || call["tt"].as_i64() != Some(person_tt) {
                continue;
            }
            if call["mutates"].as_bool() == Some(true) {
                assigns += 1;
                let mut scratch = Ledger::default();
                replay_method(step, call, &mut tt, scratch.piece("scratch"));
            }
        }
        let what = format!("{} person_windows", step.label());
        p.windows(&what, &tt.get_windows_df(), &cout);
        let case = format!("{CASE}, {}", step.label());
        step_ledger.finish(
            &case,
            &format!(
                "; from the person_windows checkpoint before the step, {assigns} recorded assign calls replayed, compared with the checkpoint after it"
            ),
        );
        cases.push((step.number, assigns));
    }
    assert_eq!(
        cases.len(),
        4,
        "scheduling steps 10, 15, 18, 22 must all be in trace_tt"
    );
}
