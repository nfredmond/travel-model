"""Instrumented prototype_mtc run that records every timetable and time-window overlap call.

Run with the pinned reference environment (see reference/setup.py), from the
repository root:

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_timetable_fixtures.py

Options: --out (default fixtures/prototype_mtc/trace_tt), --households (default
100), --reference-trace (default fixtures/prototype_mtc/trace), --keep-full-trace.

What it records (one folder per model step, NN_step_name, as in the main trace):

- every `TimeTable` created (`core/timetable.py:337`): its table name, the
  window table it starts from, the tdd alternatives, and the footprints it
  builds from them (`:365-379`);
- every call of a public `TimeTable` method that reads or changes windows:
  the whole window array before the call, the arguments, the result, and for
  `assign`, `assign_subtour_mask`, `assign_footprints`, and `rollback` the
  window array after the call. Calls a `TimeTable` method makes on itself
  (for example `previous_tour_ends` calling `window_periods_in_states`) are
  covered by the outer call and not recorded again;
- `create_timetable_windows` (`core/timetable.py:282`): the row index and the
  result;
- the overlap helpers of `abm/models/util/overlap.py` (`hh_time_window_overlap`,
  `person_time_window_overlap`, `person_max_window`, `person_available_periods`):
  the timetable windows they read, their table arguments (index,
  `household_id`, `adult`), and the result. The `TimeTable` methods they call
  are recorded too, marked with the overlap call they belong to;
- every `Network_LOS.skim_time_period_label` call on an array (not a Series
  or a scalar): the input and the returned labels with their NumPy dtype.

Every recorded call made while an expression row is being evaluated carries
`expr_call` and `expr_row`: the id of that expression call and the row, as
numbered in the main trace (fixtures/prototype_mtc/trace). To get the same
ids, this run installs the main trace hooks too (trace_hooks.install) and
writes that trace to <out>/_runs/full_trace; after the run it checks that
every step's call list there (id, kind, label, spec file, row count) equals
the reference trace's, then deletes it unless --keep-full-trace is given.

Like build_trace_fixtures.py, it runs a plain `python -m activitysim run` in a
subprocess and asserts that every checkpoint table of the instrumented run is
identical to the plain run's (values bit for bit, dtypes, index), and that the
final CSV files are byte-equal. The hooks copy what they read and never write
into an argument; each returns the original method's result object.
"""

from __future__ import annotations

import os

# Same thread settings as build_trace_fixtures.py (activitysim/__main__.py:22-29),
# set before NumPy loads.
THREAD_ENV = ["MKL_NUM_THREADS", "OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "NUMBA_NUM_THREADS", "VECLIB_MAXIMUM_THREADS", "NUMEXPR_NUM_THREADS"]
for _name in THREAD_ENV:
    os.environ[_name] = "1"

import argparse  # noqa: E402
import json  # noqa: E402
import platform  # noqa: E402
import shutil  # noqa: E402
import sys  # noqa: E402
import time  # noqa: E402
from importlib.metadata import version  # noqa: E402
from pathlib import Path  # noqa: E402

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import build_trace_fixtures as btf  # noqa: E402
import trace_hooks  # noqa: E402
from trace_hooks import dtype_name, type_name  # noqa: E402

REPO = HERE.parent.parent

# TimeTable methods recorded, and whether they change the windows.
TT_METHODS = {
    "tour_available": False,
    "assign": True,
    "assign_subtour_mask": True,
    "assign_footprints": True,
    "slice_windows_by_row_id": False,
    "slice_windows_by_row_id_and_period": False,
    "pairwise_available": False,
    "individually_available": False,
    "adjacent_window_run_length": False,
    "adjacent_window_before": False,
    "adjacent_window_after": False,
    "window_periods_in_states": False,
    "previous_tour_ends": False,
    "previous_tour_begins": False,
    "remaining_periods_available": False,
    "max_time_block_available": False,
    "replace_table": False,
    "begin_transaction": False,
    "rollback": True,
}

# Positional argument names of each method, after self (core/timetable.py).
TT_ARGS = {
    "tour_available": ["window_row_ids", "tdds"],
    "assign": ["window_row_ids", "tdds"],
    "assign_subtour_mask": ["window_row_ids", "tdds"],
    "assign_footprints": ["window_row_ids", "footprints"],
    "slice_windows_by_row_id": ["window_row_ids"],
    "slice_windows_by_row_id_and_period": ["window_row_ids", "periods"],
    "pairwise_available": ["window1_row_ids", "window2_row_ids"],
    "individually_available": ["window_row_ids"],
    "adjacent_window_run_length": ["window_row_ids", "periods", "before"],
    "adjacent_window_before": ["window_row_ids", "periods"],
    "adjacent_window_after": ["window_row_ids", "periods"],
    "window_periods_in_states": ["window_row_ids", "periods", "states"],
    "previous_tour_ends": ["window_row_ids", "periods"],
    "previous_tour_begins": ["window_row_ids", "periods"],
    "remaining_periods_available": ["window_row_ids", "starts", "ends"],
    "max_time_block_available": ["window_row_ids"],
    "replace_table": ["state"],
    "begin_transaction": ["transaction_loggers"],
    "rollback": [],
}

OVERLAP_FUNCS = ["hh_time_window_overlap", "person_time_window_overlap", "person_max_window", "person_available_periods"]
# Modules that import an overlap helper by name and call it through a lambda.
OVERLAP_IMPORTERS = [
    "activitysim.abm.models.joint_tour_frequency",
    "activitysim.abm.models.joint_tour_composition",
    "activitysim.abm.models.joint_tour_frequency_composition",
    "activitysim.abm.models.joint_tour_participation",
    "activitysim.abm.models.non_mandatory_tour_frequency",
]


class TimetableHooks:
    """State shared by the timetable, overlap, and period-label hooks."""

    def __init__(self, main: trace_hooks.Recorder, rec: trace_hooks.Recorder):
        self.main = main  # the main trace recorder (call ids, current expression row)
        self.rec = rec  # writes trace_tt
        self.tt_ids: dict[int, int] = {}  # id(TimeTable) -> tt number
        self.tt_objects: list = []  # keep each TimeTable alive so id() stays unique
        self.tt_meta: dict[int, dict] = {}  # tt number -> index and columns at creation
        self.tt_depth = 0
        self.overlap_stack: list[dict] = []
        self.counts: dict[str, int] = {}

    def count(self, what: str):
        self.counts[what] = self.counts.get(what, 0) + 1

    def expr_context(self) -> dict:
        top = self.main.top()
        if isinstance(top, trace_hooks.RowStore) and top.current_row is not None:
            return {"expr_call": top.call["id"], "expr_kind": top.kind, "expr_row": top.current_row}
        return {}

    def tt_number(self, tt_obj) -> int | None:
        return self.tt_ids.get(id(tt_obj))

    def windows_frame(self, tt_obj) -> pd.DataFrame:
        meta = self.tt_meta[self.tt_number(tt_obj)]
        return pd.DataFrame(np.array(tt_obj.windows, copy=True), index=meta["index"], columns=meta["columns"])

    def windows_table(self, tt_obj) -> str:
        return self.rec.table(self.windows_frame(tt_obj), role="windows")


def arg_frame(names_values: list[tuple[str, object]]) -> tuple[pd.DataFrame | None, dict]:
    """Array arguments of equal length as one frame (index from the first Series); scalars and lists in meta."""
    meta = {}
    cols = {}
    index = None
    n = None
    for name, v in names_values:
        if isinstance(v, (pd.Series, np.ndarray, pd.Index)) and np.ndim(v) == 1:
            meta[name] = {"type": type_name(v), "dtype": dtype_name(v), "len": int(len(v))}
            if n is None:
                n = len(v)
            if len(v) != n:
                meta[name]["separate"] = True
                continue
            if isinstance(v, pd.Series):
                if index is None:
                    index = v.index
                meta[name]["index_equals_first"] = bool(v.index.equals(index))
            cols[name] = trace_hooks.column_values(v)
        elif isinstance(v, np.ndarray) and v.ndim == 2:
            meta[name] = {"type": "ndarray", "dtype": str(v.dtype), "shape": list(v.shape), "separate": True}
        else:
            meta[name] = {"type": type_name(v), "value": trace_hooks.jsonable(v)}
    if not cols:
        return None, meta
    frame = pd.DataFrame(cols, index=index if index is not None else pd.RangeIndex(n))
    return frame, meta


def result_frame(result) -> tuple[pd.DataFrame | None, dict]:
    meta = {"type": type_name(result), "dtype": dtype_name(result)}
    if isinstance(result, pd.DataFrame):
        meta["columns"] = [trace_hooks.jsonable(c) for c in result.columns]
        meta["dtypes"] = [str(t) for t in result.dtypes]
        return result, meta
    if isinstance(result, pd.Series):
        return pd.DataFrame({"result": trace_hooks.column_values(result)}, index=result.index), meta
    if isinstance(result, np.ndarray):
        meta["shape"] = list(result.shape)
        if result.ndim == 1:
            return pd.DataFrame({"result": np.array(result, copy=True)}), meta
        if result.ndim == 2:
            return pd.DataFrame(np.array(result, copy=True), columns=[f"c{j}" for j in range(result.shape[1])]), meta
    meta["value"] = trace_hooks.jsonable(result)
    return None, meta


def install_timetable(h: TimetableHooks):
    """Patch TimeTable, the overlap helpers, and skim_time_period_label. Returns (owner, name, original) for uninstall."""
    import importlib

    from activitysim.abm.models.util import overlap
    from activitysim.core import los
    from activitysim.core import random as asim_random
    from activitysim.core import timetable as tt

    patched = []
    rec = h.rec

    def patch(owner, name, new):
        patched.append((owner, name, getattr(owner, name) if hasattr(owner, name) else None))
        setattr(owner, name, new)

    # ---- steps: drive the timetable recorder alongside the main one ---------------
    R = asim_random.Random
    orig_begin = R.begin_step
    orig_end = R.end_step

    def begin_step(self, step_name):
        rec.begin_step(step_name)
        return orig_begin(self, step_name)

    def end_step(self, step_name):
        out = orig_end(self, step_name)
        rec.end_step(step_name)
        return out

    patch(R, "begin_step", begin_step)
    patch(R, "end_step", end_step)

    # ---- TimeTable construction -----------------------------------------------------
    TT = tt.TimeTable
    orig_init = TT.__init__

    def tt_init(self, windows_df, tdd_alts_df, table_name=None):
        orig_init(self, windows_df, tdd_alts_df, table_name)
        if h.main.quiet:
            return
        number = len(h.tt_objects)
        h.tt_objects.append(self)
        h.tt_ids[id(self)] = number
        h.tt_meta[number] = {"index": windows_df.index.copy(), "columns": windows_df.columns.copy()}
        call = rec.new_call(
            "tt_init",
            table_name,
            tt=number,
            table_name=table_name,
            windows=rec.table(windows_df, role="windows"),
            windows_dtypes=sorted({str(t) for t in windows_df.dtypes}),
            tdd_alts=rec.table(tdd_alts_df, role="tdd_alts"),
            tdd_alts_dtypes={str(c): str(t) for c, t in tdd_alts_df.dtypes.items()},
            footprints_dtype=str(self.tdd_footprints.dtype),
            **h.expr_context(),
        )
        rec.call_file(call, "footprints", pd.DataFrame(np.array(self.tdd_footprints, copy=True), columns=[str(c) for c in windows_df.columns]))
        h.count("tt_init")

    patch(TT, "__init__", tt_init)

    def tt_method(name, mutates):
        orig = getattr(TT, name)
        arg_names = TT_ARGS[name]

        def wrapper(self, *args, **kwargs):
            number = h.tt_number(self)
            if h.main.quiet or number is None:
                return orig(self, *args, **kwargs)
            if h.tt_depth > 0:
                # a TimeTable method calling another on itself: covered by the outer call
                return orig(self, *args, **kwargs)
            bound = list(zip(arg_names, args)) + list(kwargs.items())
            values = [(k, v) for k, v in bound if k not in ("state", "transaction_loggers")]
            before = h.windows_table(self)
            for ctx in h.overlap_stack:
                if ctx.get("windows") is None:
                    ctx["windows"] = before
                    ctx["tt"] = number
            h.tt_depth += 1
            try:
                result = orig(self, *args, **kwargs)
            finally:
                h.tt_depth -= 1
            call = rec.new_call("tt_method", name, method=name, tt=number, windows_before=before, mutates=mutates, **h.expr_context())
            if h.overlap_stack:
                call["overlap_call"] = h.overlap_stack[-1]["call"]["id"]
            frame, meta = arg_frame(values)
            call["args"] = meta
            if frame is not None:
                rec.call_file(call, "args", frame)
            for k, v in values:
                if isinstance(v, np.ndarray) and v.ndim == 2:
                    rec.call_file(call, f"arg_{k}", pd.DataFrame(np.array(v, copy=True), columns=[f"c{j}" for j in range(v.shape[1])]))
            rframe, rmeta = result_frame(result)
            call["result"] = rmeta
            if rframe is not None:
                rec.call_file(call, "result", rframe)
            if mutates:
                call["windows_after"] = h.windows_table(self)
            h.count(f"tt.{name}")
            return result

        wrapper.__wrapped__ = orig
        patch(TT, name, wrapper)

    for name, mutates in TT_METHODS.items():
        tt_method(name, mutates)

    # ---- create_timetable_windows ------------------------------------------------------
    orig_create = tt.create_timetable_windows

    def create_timetable_windows(rows, tdd_alts):
        out = orig_create(rows, tdd_alts)
        if not h.main.quiet:
            call = rec.new_call(
                "create_timetable_windows",
                None,
                rows_index=rec.table(pd.DataFrame(index=rows.index), role="rows_index"),
                tdd_alts=rec.table(tdd_alts, role="tdd_alts"),
                result=rec.table(out, role="windows"),
                columns=[str(c) for c in out.columns],
                dtypes=sorted({str(t) for t in out.dtypes}),
                **h.expr_context(),
            )
            del call
            h.count("create_timetable_windows")
        return out

    patch(tt, "create_timetable_windows", create_timetable_windows)

    # ---- overlap helpers -----------------------------------------------------------------
    def overlap_wrapper(name, orig):
        def wrapper(state, *args, **kwargs):
            if h.main.quiet or h.overlap_stack:
                return orig(state, *args, **kwargs)
            call = rec.new_call("overlap", name, function=name, **h.expr_context())
            names = {
                "hh_time_window_overlap": ["households", "persons"],
                "person_time_window_overlap": ["persons"],
                "person_max_window": ["persons"],
                "person_available_periods": ["persons", "start_bin", "end_bin", "continuous"],
            }[name]
            bound = dict(zip(names, args))
            bound.update(kwargs)
            inputs = {}
            for k, v in bound.items():
                if isinstance(v, pd.DataFrame):
                    keep = [c for c in ("household_id", "adult") if c in v.columns]
                    inputs[k] = {"type": "DataFrame", "columns": keep, "table": rec.table(v[keep].copy(), role=f"overlap:{k}")}
                else:
                    inputs[k] = {"type": type_name(v), "value": trace_hooks.jsonable(v)}
            call["inputs"] = inputs
            ctx = {"call": call, "windows": None, "tt": None}
            h.overlap_stack.append(ctx)
            try:
                result = orig(state, *args, **kwargs)
            finally:
                h.overlap_stack.pop()
            call["windows"] = ctx["windows"]
            call["tt"] = ctx["tt"]
            rframe, rmeta = result_frame(result)
            call["result"] = rmeta
            if rframe is not None:
                rec.call_file(call, "result", rframe)
            h.count(f"overlap.{name}")
            return result

        wrapper.__wrapped__ = orig
        return wrapper

    wrappers = {}
    for name in OVERLAP_FUNCS:
        wrappers[name] = overlap_wrapper(name, getattr(overlap, name))
        patch(overlap, name, wrappers[name])
    for modname in OVERLAP_IMPORTERS:
        mod = importlib.import_module(modname)
        for name in OVERLAP_FUNCS:
            if hasattr(mod, name):
                patch(mod, name, wrappers[name])

    # ---- skim_time_period_label on arrays -------------------------------------------------
    LOS = los.Network_LOS
    orig_label = LOS.skim_time_period_label

    def skim_time_period_label(self, time_period, *args, **kwargs):
        result = orig_label(self, time_period, *args, **kwargs)
        if not h.main.quiet and isinstance(time_period, np.ndarray):
            call = rec.new_call(
                "skim_time_period_label",
                None,
                input_type=type_name(time_period),
                input_dtype=dtype_name(time_period),
                result_type=type_name(result),
                result_dtype=dtype_name(result),
                kwargs={k: trace_hooks.jsonable(v) for k, v in kwargs.items()},
                extra_args=trace_hooks.jsonable(list(args)),
                periods=trace_hooks.jsonable(list(self.skim_time_periods.periods)),
                labels=trace_hooks.jsonable(list(self.skim_time_periods.labels)),
                **h.expr_context(),
            )
            rec.call_file(call, "input", pd.DataFrame({"time_period": np.array(time_period, copy=True)}))
            rec.call_file(call, "result", pd.DataFrame({"label": np.asarray(result).astype(str)}))
            h.count("skim_time_period_label")
        return result

    patch(LOS, "skim_time_period_label", skim_time_period_label)
    return patched


# ----------------------------------------------------------------------------------------
# run and checks
# ----------------------------------------------------------------------------------------


def run_instrumented(case_dir: Path, settings: dict, out: Path, full_trace: Path, steps: list[str]):
    override, output = btf.prepare_case(case_dir, settings)
    main = trace_hooks.Recorder(full_trace, steps)
    rec = trace_hooks.Recorder(out, steps)
    patched = trace_hooks.install(main)
    hooks = TimetableHooks(main, rec)
    patched_tt = install_timetable(hooks)
    import argparse as _argparse

    from activitysim.cli import run as asim_run

    parser = _argparse.ArgumentParser()
    asim_run.add_run_args(parser)
    args = parser.parse_args(btf.run_args(override, output))
    print("+ (instrumented, in process) activitysim run", " ".join(btf.run_args(override, output)), flush=True)
    try:
        code = asim_run.run(args)
    finally:
        main.close()
        rec.close()
        trace_hooks.uninstall(patched_tt)
        trace_hooks.uninstall(patched)
    if code != 0:
        raise SystemExit(f"instrumented run failed with exit code {code}")
    return main, rec, hooks


def call_signature(c: dict) -> tuple:
    return (c["id"], c["kind"], c.get("label"), c.get("spec_file"), len(c.get("rows") or []))


def check_alignment(full_trace: Path, reference: Path, steps: list[str]) -> dict:
    """Every step's call list (id, kind, label, spec file, row count) must equal the reference trace's."""
    compared = 0
    for n, step in enumerate(steps, start=1):
        name = f"{n:02d}_{step}"
        a = json.loads((full_trace / name / "index.json").read_text(encoding="utf-8"))["calls"]
        b = json.loads((reference / name / "index.json").read_text(encoding="utf-8"))["calls"]
        sa = [call_signature(c) for c in a]
        sb = [call_signature(c) for c in b]
        if sa != sb:
            first = next((i for i, (x, y) in enumerate(zip(sa, sb)) if x != y), min(len(sa), len(sb)))
            raise SystemExit(f"call ids do not line up with {reference} in {name} at position {first}: {sa[first:first + 1]} vs {sb[first:first + 1]}")
        compared += len(sa)
    return {"reference": str(reference.relative_to(REPO)).replace("\\", "/") if reference.is_relative_to(REPO) else str(reference), "steps": len(steps), "calls_compared": compared, "identical": True}


def dir_size(path: Path) -> int:
    return sum(p.stat().st_size for p in path.rglob("*") if p.is_file())


LAYOUT = {
    "calls": "in call order. kinds: tt_init, tt_method, create_timetable_windows, overlap, skim_time_period_label",
    "tt": "number of the TimeTable object the call belongs to (from its tt_init call, which may be in an earlier step)",
    "windows, windows_before, windows_after": "content-addressed tables under tables/: the window array (int8) with the TimeTable's row index and its period columns as strings",
    "args": "calls/<id>_args.parquet: one column per array argument, index from the first Series argument; 2-D arguments in calls/<id>_arg_<name>.parquet",
    "result": "calls/<id>_result.parquet; 1-D results in column 'result' (index from the Series result), 2-D in columns c0..cN, DataFrames as returned",
    "expr_call, expr_row": "the expression call id and row in the main trace (fixtures/prototype_mtc/trace) being evaluated when the call was made",
    "overlap_call": "for a TimeTable method called inside an overlap helper, the id of that overlap call",
}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", type=Path, default=REPO / "fixtures" / "prototype_mtc" / "trace_tt")
    parser.add_argument("--households", type=int, default=100)
    parser.add_argument("--reference-trace", type=Path, default=REPO / "fixtures" / "prototype_mtc" / "trace")
    parser.add_argument("--keep-full-trace", action="store_true")
    args = parser.parse_args()
    out: Path = args.out.resolve()
    reference: Path = args.reference_trace.resolve()
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)

    t0 = time.time()
    steps = btf.model_steps()
    settings = btf.case_settings(args.households, steps)
    plain = btf.start_plain(out / "_runs" / "plain", settings)
    full_trace = out / "_runs" / "full_trace"
    main_rec, rec, hooks = run_instrumented(out / "_runs" / "instrumented", settings, out, full_trace, steps)
    t_instr = time.time() - t0
    code = plain.wait()
    plain._log.close()  # type: ignore[attr-defined]
    if code != 0:
        tail = (out / "_runs" / "plain" / "run.log").read_text(encoding="utf-8", errors="replace")[-3000:]
        raise SystemExit(f"plain run failed with exit code {code}\n{tail}")

    equality = btf.compare_runs(out / "_runs" / "plain", out / "_runs" / "instrumented")
    print(f"instrumented vs plain: {equality['checkpoint_files_compared']} checkpoint files identical; {equality['self_test']}", flush=True)
    alignment = check_alignment(full_trace, reference, steps)
    print(f"call ids line up with the reference trace: {alignment['calls_compared']} calls in {alignment['steps']} steps", flush=True)
    if not args.keep_full_trace:
        shutil.rmtree(full_trace)

    # add the layout to each step index
    for p in sorted(out.glob("[0-9][0-9]_*/index.json")):
        ix = json.loads(p.read_text(encoding="utf-8"))
        ix["layout"] = LAYOUT
        ix.pop("global_constants", None)
        p.write_text(json.dumps(ix, indent=1), encoding="utf-8")

    index = {
        "tool": "activitysim",
        "example": "prototype_mtc",
        "what": "timetable, time-window overlap, and skim_time_period_label(ndarray) calls",
        "versions": {p: version(p) for p in ["activitysim", "numpy", "pandas", "numba", "pyarrow"]},
        "python": sys.version.split()[0],
        "platform": platform.platform(),
        "thread_env": {k: os.environ.get(k) for k in THREAD_ENV},
        "settings": settings,
        "steps": rec.step_summaries,
        "counts": hooks.counts,
        "hook_errors": main_rec.errors + rec.errors,
        "equality_check": equality,
        "call_id_alignment": alignment,
        "seconds": {"instrumented_run": round(t_instr, 1), "total": round(time.time() - t0, 1)},
    }
    (out / "index.json").write_text(json.dumps(index, indent=1), encoding="utf-8")

    tt_bytes = sum(dir_size(p) for p in out.iterdir() if p.is_dir() and p.name != "_runs")
    print("recorded: " + ", ".join(f"{k} {v}" for k, v in sorted(hooks.counts.items())))
    for s in rec.step_summaries:
        print(f"  {s['dir']}: " + (", ".join(f"{k} {v}" for k, v in sorted(s["counts"].items())) or "no hooked calls"))
    print(f"size on disk: trace_tt {tt_bytes / 1e6:.1f} MB, runs {dir_size(out / '_runs') / 1e6:.1f} MB")
    print(f"elapsed: {time.time() - t0:.0f} s")


if __name__ == "__main__":
    main()
