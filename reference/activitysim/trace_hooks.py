"""Runtime instrumentation of ActivitySim 1.6.0 for per-expression and per-kernel fixtures.

Used by build_trace_fixtures.py. Nothing here edits the upstream clone: every
hook replaces a module or class attribute at runtime and calls the original
function with the same arguments, then copies what went in and what came out.
The hooks never draw random numbers, never write into an argument, and return
the original function's result object unchanged.

Hooked, with the upstream line that the recorded value mirrors:

- assign.assign_variables and the module-level `eval` it calls
  (core/assign.py:368 temp scalars, :397 series targets)
- simulate.eval_utilities, simulate.eval_variables and their `eval` and
  `fast_eval` calls (core/simulate.py:724-728, :996-998); the expression-value
  matrix is rebuilt exactly as core/simulate.py:712,754 builds it
- simulate.eval_coefficients (core/simulate.py:550, the float32 cast)
- interaction_simulate.eval_interaction_utilities and its `eval` and
  `fast_eval` calls (core/interaction_simulate.py:296,313,315); the term
  `(v * coefficient)` is recomputed exactly as at :342
- logit.utils_to_probs, logit.utils_to_logsums, logit.make_choices,
  logit.make_choices_utility_based
- simulate.compute_nested_exp_utilities, compute_nested_probabilities,
  compute_base_probabilities, eval_nl (logsums), eval_nl_logsums, eval_mnl_logsums
- interaction_sample.make_sample_choices (inverse CDF), _interaction_sample,
  the unused eet and poisson samplers (to prove they are unused)
- interaction_sample_simulate._interaction_sample_simulate,
  interaction_simulate._interaction_simulate
- random.SimpleChannel draw methods (every channel draw), Random.get_external_rng
  and Random.get_global_rng
- skim_dictionary.SkimDict.lookup and lookup_3d
- accessibility._accumulate_accessibility (numba kernel)
- pandas eval engines (which engine ran each pandas-eval row) and pandas'
  numexpr gate for ordinary Series arithmetic
"""

from __future__ import annotations

import builtins
import hashlib
import inspect
import json
import math
import pickle
import sys
from collections import Counter
from pathlib import Path

import numpy as np
import pandas as pd
import pyarrow as pa
import pyarrow.parquet as pq

_builtin_eval = builtins.eval

# ----------------------------------------------------------------------------------------
# small helpers
# ----------------------------------------------------------------------------------------


def type_name(x) -> str:
    t = type(x)
    if isinstance(x, np.generic):
        return f"numpy.{t.__name__}"
    if t.__module__ in ("builtins",):
        return t.__name__
    if isinstance(x, pd.Series):
        return "Series"
    if isinstance(x, pd.DataFrame):
        return "DataFrame"
    if isinstance(x, np.ndarray):
        return "ndarray"
    if isinstance(x, pd.Index):
        return "Index"
    return f"{t.__module__}.{t.__qualname__}"


def dtype_name(x) -> str | None:
    dt = getattr(x, "dtype", None)
    if dt is None:
        if isinstance(x, bool):
            return "bool(python)"
        if isinstance(x, int):
            return "int(python)"
        if isinstance(x, float):
            return "float(python)"
        return None
    return str(dt)


def jsonable(x, depth=0):
    """Convert to JSON without losing float bits (repr is shortest round trip); non-finite floats become strings."""
    if depth > 6:
        return repr(x)
    if x is None or isinstance(x, (bool, str)):
        return x
    if isinstance(x, (int, np.integer)) and not isinstance(x, (bool, np.bool_)):
        return int(x)
    if isinstance(x, np.bool_):
        return bool(x)
    if isinstance(x, (float, np.floating)):
        f = float(x)
        if math.isfinite(f):
            return f
        return "nan" if math.isnan(f) else ("inf" if f > 0 else "-inf")
    if isinstance(x, dict):
        return {str(k): jsonable(v, depth + 1) for k, v in x.items()}
    if isinstance(x, (list, tuple)):
        return [jsonable(v, depth + 1) for v in x]
    if isinstance(x, np.ndarray) and x.size <= 64:
        return [jsonable(v, depth + 1) for v in x.tolist()]
    return repr(x)[:200]


def scalar_meta(x) -> dict:
    return {"type": type_name(x), "dtype": dtype_name(x), "value": jsonable(x)}


def is_scalar(x) -> bool:
    return np.isscalar(x) or x is None


def column_values(v):
    """Values of a Series or array as an array that keeps the pandas dtype (categorical, etc.), copied."""
    if isinstance(v, pd.Series):
        arr = v.array
        if isinstance(arr, pd.arrays.NumpyExtensionArray):
            return np.array(arr.to_numpy(), copy=True)
        return arr.copy()
    if isinstance(v, (pd.Categorical,)):
        return v.copy()
    if isinstance(v, pd.Index):
        return np.array(v.to_numpy(), copy=True)
    return np.array(v, copy=True)


def frame_digest(df: pd.DataFrame) -> str:
    h = hashlib.blake2b(digest_size=12)
    head = (
        [repr(c) for c in df.columns],
        [repr(t) for t in df.dtypes],
        [repr(n) for n in df.index.names],
        repr(df.index.dtype),
        df.shape,
    )
    h.update(repr(head).encode())
    try:
        h.update(pd.util.hash_pandas_object(df, index=True).values.tobytes())
    except Exception:
        h.update(pickle.dumps(df, protocol=4))
    return h.hexdigest()


def prepare_frame(df: pd.DataFrame):
    """Make column and index names Parquet-safe; return (frame, meta) with the original names kept in meta."""
    meta = {}
    out = df.copy(deep=False)
    cols = list(out.columns)
    simple = (
        not isinstance(out.columns, pd.MultiIndex)
        and all(isinstance(c, str) for c in cols)
        and len(set(cols)) == len(cols)
        and not any(c.startswith("__index_level_") for c in cols)
    )
    if not simple:
        out.columns = [f"c{j}" for j in range(len(cols))]
        meta["original_columns"] = [jsonable(c) for c in cols]
    names = list(out.index.names)
    bad = [n for n in names if n is not None and (not isinstance(n, str) or n in out.columns)]
    if bad or (len(names) > 1 and len(set(names)) != len(names)):
        out.index = out.index.set_names([f"__index_{k}__" for k in range(len(names))])
        meta["original_index_names"] = [jsonable(n) for n in names]
    return out, meta


def write_parquet(df: pd.DataFrame, path: Path) -> dict:
    out, meta = prepare_frame(df)
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        table = pa.Table.from_pandas(out, preserve_index=True)
    except (pa.ArrowInvalid, pa.ArrowTypeError, pa.ArrowNotImplementedError, TypeError, ValueError):
        coerced = []
        out = out.copy()
        for c in out.columns:
            if out[c].dtype == object or str(out[c].dtype) == "float16":
                try:
                    pa.array(out[c])
                except Exception:
                    out[c] = out[c].astype(str)
                    coerced.append(c)
        meta["coerced_to_str"] = coerced
        table = pa.Table.from_pandas(out, preserve_index=True)
    pq.write_table(table, path, compression="zstd")
    meta.update(
        {
            "rows": int(df.shape[0]),
            "cols": int(df.shape[1]),
            "index": [{"name": jsonable(n), "dtype": str(df.index.get_level_values(k).dtype)} for k, n in enumerate(df.index.names)],
            "dtypes": {str(c): str(t) for c, t in zip(out.columns, df.dtypes)},
        }
    )
    return meta


def as_frame(x, name="value") -> pd.DataFrame:
    if isinstance(x, pd.DataFrame):
        return x
    if isinstance(x, pd.Series):
        return x.to_frame(name=name if x.name is None else x.name)
    arr = np.asarray(x)
    if arr.ndim == 0:
        arr = arr.reshape(1)
    if arr.ndim == 1:
        return pd.DataFrame({name: arr})
    if arr.ndim == 2:
        return pd.DataFrame(arr, columns=[f"{name}{j}" for j in range(arr.shape[1])])
    return pd.DataFrame({name: arr.reshape(-1)})


def bits_equal(a, b) -> bool:
    a = np.asarray(a)
    b = np.asarray(b)
    if a.shape != b.shape or a.dtype != b.dtype:
        return False
    if a.dtype.kind == "f":
        return bool(np.array_equal(a.view(f"u{a.dtype.itemsize}"), b.view(f"u{b.dtype.itemsize}")))
    return bool(np.array_equal(a, b))


def diff_stats(ref, other) -> dict:
    ref = np.asarray(ref, dtype=np.float64)
    other = np.asarray(other, dtype=np.float64)
    finite = np.isfinite(ref) & np.isfinite(other)
    neq = ~((ref == other) | (np.isnan(ref) & np.isnan(other)))
    d = np.abs(ref - other)[finite] if finite.any() else np.zeros(0)
    rel = (d / np.maximum(np.abs(ref[finite]), 1e-300)) if finite.any() else np.zeros(0)
    return {
        "elements": int(ref.size),
        "differ": int(neq.sum()),
        "max_abs": float(d.max()) if d.size else 0.0,
        "max_rel": float(rel.max()) if rel.size else 0.0,
    }


def nest_spec_json(nest_spec):
    try:
        if hasattr(nest_spec, "model_dump"):
            return jsonable(nest_spec.model_dump())
        if hasattr(nest_spec, "dict"):
            return jsonable(nest_spec.dict())
    except Exception:
        pass
    return jsonable(nest_spec)


# ----------------------------------------------------------------------------------------
# step buffers
# ----------------------------------------------------------------------------------------


class StepBuffer:
    def __init__(self, root: Path, number: int, name: str):
        self.number = number
        self.name = name
        self.dir = root / f"{number:02d}_{name}"
        self.calls: list[dict] = []
        self.tables: dict[str, dict] = {}  # relpath -> meta
        self.digests: dict[str, str] = {}  # digest -> relpath
        self.rng_rows: list[pd.DataFrame] = []
        self.rng_choice_rows: list[pd.DataFrame] = []
        self.skim_values: dict[str, list[pd.DataFrame]] = {}
        self.skim_parts: dict[str, int] = {}
        self.skim_buffered: dict[str, int] = {}
        self.global_constants = None
        self.extra_files: dict[str, dict] = {}


SKIM_FLUSH_ROWS = 3_000_000


class Recorder:
    def __init__(self, root: Path, steps: list[str]):
        self.root = root
        self.steps = steps
        self.step: StepBuffer | None = None
        self.outside: StepBuffer | None = None
        self.stack: list = []
        self.next_id = 0
        self.quiet = 0
        self.counts = Counter()
        self.step_summaries = []
        self.spec_registry: list[dict] = []  # simulate specs read from files
        self.assign_registry: list[dict] = []  # assignment specs read from files
        self.engine_events: list = []
        self.series_numexpr_gate = Counter()
        self.state = None
        self.errors: list[str] = []

    # ---- steps -------------------------------------------------------------------------
    def buffer(self) -> StepBuffer:
        if self.step is not None:
            return self.step
        if self.outside is None:
            self.outside = StepBuffer(self.root, 0, "outside_steps")
        return self.outside

    def begin_step(self, name: str):
        if name in self.steps:
            self.step = StepBuffer(self.root, self.steps.index(name) + 1, name)
            if self.step.dir.exists():
                import shutil

                shutil.rmtree(self.step.dir)
            self.step.dir.mkdir(parents=True)
        else:
            self.step = None

    def end_step(self, name: str):
        buf = self.step
        if buf is None or buf.name != name:
            self.step = None
            return
        self.flush(buf)
        self.step = None

    def flush(self, buf: StepBuffer):
        buf.dir.mkdir(parents=True, exist_ok=True)
        if buf.global_constants is None and self.state is not None:
            try:
                buf.global_constants = {
                    k: scalar_meta(v) if is_scalar(v) else {"type": type_name(v), "value": jsonable(v)}
                    for k, v in self.state.get_global_constants().items()
                }
            except Exception as err:  # diagnostic only
                buf.global_constants = {"error": repr(err)}
        files = {}
        if buf.rng_rows:
            df = pd.concat(buf.rng_rows, ignore_index=True)
            files["rng_values"] = {"file": "rng_values.parquet", **write_parquet(df, buf.dir / "rng_values.parquet")}
        if buf.rng_choice_rows:
            df = pd.concat(buf.rng_choice_rows, ignore_index=True)
            files["rng_choices"] = {"file": "rng_choices.parquet", **write_parquet(df, buf.dir / "rng_choices.parquet")}
        for dt in list(buf.skim_values):
            self._flush_skims(buf, dt)
        for dt, n in buf.skim_parts.items():
            files[f"skim_values_{dt}"] = [f"skim_values_{dt}_part{k:02d}.parquet" for k in range(n)]
        files.update(buf.extra_files)
        kinds = Counter(c["kind"] for c in buf.calls)
        index = {
            "step": buf.name,
            "step_number": buf.number,
            "layout": {
                "calls": "in call-start order; 'parent' is the id of the enclosing hooked call, 'parent_row' the spec row being evaluated",
                "tables/": "content-addressed Parquet tables (inputs, helper tables, skim OD arrays), shared by calls in this step",
                "calls/": "per-call Parquet files named <call id>_<part>.parquet",
                "rng_values.parquet": "long format: call_id, row_pos, row_id, row_seed, offset_before, k, value (float64) for uniform and normal draws",
                "rng_choices.parquet": "long format, same keys, int64 value, for choice_for_df",
                "skim_values_<dtype>_partNN.parquet": "long format: call_id, value, in lookup order; OD arrays are in the table named by the call's 'od'",
                "spec_row": "0-based position among the spec CSV data rows as pandas.read_csv(comment='#') reads them, before any rows are dropped",
            },
            "counts": dict(kinds),
            "files": files,
            "global_constants": buf.global_constants,
            "tables": buf.tables,
            "calls": buf.calls,
        }
        (buf.dir / "index.json").write_text(json.dumps(index, indent=1), encoding="utf-8")
        self.step_summaries.append({"step": buf.name, "number": buf.number, "dir": buf.dir.name, "counts": dict(kinds)})
        self.counts.update(kinds)

    def close(self):
        if self.outside is not None and self.outside.calls:
            self.flush(self.outside)

    # ---- calls -------------------------------------------------------------------------
    def new_call(self, kind: str, label=None, **meta) -> dict:
        buf = self.buffer()
        call = {"id": self.next_id, "kind": kind, "label": label}
        self.next_id += 1
        top = self.stack[-1] if self.stack else None
        if top is not None:
            call["parent"] = top.call["id"]
            if getattr(top, "current_row", None) is not None:
                call["parent_row"] = top.current_row
        call.update(meta)
        buf.calls.append(call)
        return call

    def top(self):
        return self.stack[-1] if self.stack else None

    def table(self, df, role="table") -> str:
        """Store a table once per step (content addressed); return its relative path."""
        buf = self.buffer()
        if not isinstance(df, pd.DataFrame):
            df = as_frame(df)
        digest = frame_digest(df)
        rel = buf.digests.get(digest)
        if rel is None:
            rel = f"tables/{digest}.parquet"
            meta = write_parquet(df, buf.dir / rel)
            meta["role"] = role
            buf.tables[rel] = meta
            buf.digests[digest] = rel
        return rel

    def call_file(self, call: dict, part: str, df) -> str:
        buf = self.buffer()
        if not isinstance(df, pd.DataFrame):
            df = as_frame(df, name=part)
        rel = f"calls/{call['id']:06d}_{part}.parquet"
        meta = write_parquet(df, buf.dir / rel)
        buf.tables[rel] = meta
        call.setdefault("files", {})[part] = rel
        return rel

    def describe_locals(self, d) -> dict:
        out = {}
        if not d:
            return out
        for k, v in d.items():
            try:
                if is_scalar(v):
                    out[k] = scalar_meta(v)
                elif isinstance(v, pd.DataFrame):
                    out[k] = {"type": "DataFrame", "shape": list(v.shape), "table": self.table(v, role=f"local:{k}")}
                elif isinstance(v, pd.Series):
                    out[k] = {"type": "Series", "dtype": str(v.dtype), "table": self.table(v.to_frame(name=str(v.name)), role=f"local:{k}")}
                elif isinstance(v, np.ndarray):
                    entry = {"type": "ndarray", "dtype": str(v.dtype), "shape": list(v.shape)}
                    if v.ndim in (1, 2) and v.size <= 5_000_000:
                        entry["table"] = self.table(as_frame(v), role=f"local:{k}")
                    out[k] = entry
                elif isinstance(v, (dict, list, tuple)):
                    out[k] = {"type": type_name(v), "value": jsonable(v)}
                elif callable(v) and not hasattr(v, "set_df"):
                    out[k] = {"type": type_name(v), "callable": getattr(v, "__name__", repr(v)[:80])}
                else:
                    entry = {"type": type_name(v)}
                    for attr in ("orig_key", "dest_key", "dim3_key"):
                        if hasattr(v, attr):
                            entry[attr] = jsonable(getattr(v, attr))
                    out[k] = entry
            except Exception as err:
                out[k] = {"type": type_name(v), "error": repr(err)[:200]}
        return out

    # ---- spec registries --------------------------------------------------------------
    def register_model_spec(self, file_path, spec: pd.DataFrame):
        try:
            raw = pd.read_csv(file_path, comment="#")
            kept = raw.dropna(subset=["Expression"])
            positions = [int(raw.index.get_loc(i)) for i in kept.index]
        except Exception:
            positions = list(range(len(spec)))
        keys = {}
        for pos, key in zip(positions, spec.index):
            keys[key if isinstance(key, tuple) else (key,)] = pos
        self.spec_registry.append({"file": Path(file_path).name, "keys": keys})

    def match_model_spec(self, spec: pd.DataFrame):
        keys = [k if isinstance(k, tuple) else (k,) for k in spec.index]
        for entry in reversed(self.spec_registry):
            if all(k in entry["keys"] for k in keys):
                return entry["file"], [entry["keys"][k] for k in keys]
        return None, [None] * len(keys)

    def register_assign_spec(self, file_path, cfg: pd.DataFrame):
        self.assign_registry.append(
            {
                "file": Path(str(file_path)).name,
                "pairs": list(zip(cfg.target, cfg.expression)),
                "targets": list(cfg.target),
            }
        )

    def match_assign_spec(self, targets, exprs):
        pairs = list(zip(targets, exprs))
        for entry in reversed(self.assign_registry):
            if entry["pairs"] == pairs:
                return entry["file"], "exact"
        for entry in reversed(self.assign_registry):
            if entry["targets"] == list(targets):
                return entry["file"], "targets_only"
        return None, None


# ----------------------------------------------------------------------------------------
# expression contexts
# ----------------------------------------------------------------------------------------


class RowStore:
    """Raw per-row results for one expression-evaluating call."""

    def __init__(self, rec: Recorder, call: dict, df: pd.DataFrame, rows: list[dict]):
        self.rec = rec
        self.call = call
        self.df = df
        self.n = len(df)
        self.rows = rows
        self.cols: dict[str, object] = {}
        self.counter = 0
        self.current_row = None

    def record_raw(self, i: int, value, engine_info=None):
        row = self.rows[i] if i < len(self.rows) else {"i": i}
        if i >= len(self.rows):
            self.rows.append(row)
        row["result_type"] = type_name(value)
        row["dtype"] = dtype_name(value)
        if engine_info is not None:
            row.update(engine_info)
        if is_scalar(value):
            row["scalar"] = jsonable(value)
            return
        if isinstance(value, (pd.Series, np.ndarray, pd.Categorical, pd.Index)) and getattr(value, "ndim", 1) == 1 and len(value) == self.n:
            name = f"r{i:04d}"
            self.cols[name] = column_values(value)
            row["column"] = name
            if isinstance(value, pd.Series):
                same = value.index.equals(self.df.index)
                row["index_equals_df"] = bool(same)
                if not same:
                    row["series_index_file"] = self.rec.call_file(self.call, f"r{i:04d}_series", value.to_frame(name="value"))
            return
        # anything else (DataFrame temps, other lengths, containers)
        if isinstance(value, (pd.DataFrame, pd.Series, np.ndarray)):
            try:
                row["shape"] = list(np.shape(value))
                row["file"] = self.rec.call_file(self.call, f"r{i:04d}_value", as_frame(value))
            except Exception as err:
                row["error"] = repr(err)[:200]
        else:
            row["value"] = jsonable(value)

    def write_raw(self):
        if self.cols:
            try:
                frame = pd.DataFrame(self.cols, index=self.df.index)
            except Exception:
                frame = pd.DataFrame({k: pd.Series(v) for k, v in self.cols.items()})
            self.rec.call_file(self.call, "raw", frame)


class AssignCtx(RowStore):
    kind = "assign_variables"


class SimCtx(RowStore):
    kind = "eval_utilities"


class VarsCtx(RowStore):
    kind = "eval_variables"


class InteractionCtx(RowStore):
    kind = "eval_interaction_utilities"

    def __init__(self, rec, call, df, rows, coefficients):
        super().__init__(rec, call, df, rows)
        self.coefficients = coefficients
        self.terms: dict[str, np.ndarray] = {}
        self.term_dtypes: dict[int, str] = {}


# ----------------------------------------------------------------------------------------
# installation
# ----------------------------------------------------------------------------------------


def install(rec: Recorder):
    """Patch ActivitySim and pandas at runtime. Returns a list of (owner, name, original) for uninstall."""
    from pandas.core.computation import engines as pd_engines
    from pandas.core.computation import expressions as pd_expressions

    from activitysim.abm.models import accessibility as acc_mod
    from activitysim.core import (
        assign,
        interaction_sample,
        interaction_sample_simulate,
        interaction_simulate,
        logit,
        random as asim_random,
        simulate,
        skim_dictionary,
    )
    from activitysim.core.fast_eval import fast_eval as orig_fast_eval

    patched = []

    def patch(owner, name, new):
        patched.append((owner, name, getattr(owner, name) if hasattr(owner, name) else None))
        setattr(owner, name, new)

    def bind(fn, args, kwargs):
        try:
            b = inspect.signature(fn).bind(*args, **kwargs)
            out = dict(b.arguments)
        except TypeError:
            return {}
        st = out.get("state")
        if st is not None and rec.state is None and hasattr(st, "get_global_constants"):
            rec.state = st
        return out

    # ---- pandas engines ---------------------------------------------------------------
    orig_ne_evaluate = pd_engines.NumExprEngine._evaluate
    orig_py_evaluate = pd_engines.PythonEngine.evaluate

    def ne_evaluate(self):
        res = orig_ne_evaluate(self)
        if not rec.quiet:
            try:
                rt = self.expr.terms.return_type
            except Exception:
                rt = None
            rec.engine_events.append(
                {"engine": "numexpr", "numexpr_dtype": dtype_name(res), "pandas_return_type": str(rt) if rt is not None else None, "numexpr_expr": self.convert()[:300]}
            )
        return res

    def py_evaluate(self):
        if not rec.quiet:
            rec.engine_events.append({"engine": "python"})
        return orig_py_evaluate(self)

    patch(pd_engines.NumExprEngine, "_evaluate", ne_evaluate)
    patch(pd_engines.PythonEngine, "evaluate", py_evaluate)

    orig_can_use = pd_expressions._can_use_numexpr

    def can_use_numexpr(op, op_str, a, b, dtype_check):
        ok = orig_can_use(op, op_str, a, b, dtype_check)
        rec.series_numexpr_gate[bool(ok)] += 1
        return ok

    patch(pd_expressions, "_can_use_numexpr", can_use_numexpr)

    # ---- shared helpers for pandas-eval rows ------------------------------------------
    def run_fast_eval(df, expr, kwargs, compare=True):
        """Call fast_eval as the caller would, then (quietly) re-evaluate with engine='python'.

        pandas captures the scope of the frame `level` steps above fast_eval
        (pandas/core/computation/scope.py:151-164). Two wrapper frames sit
        between the real caller and fast_eval here, so level is raised by 2 to
        keep resolving names in the same frame as an uninstrumented run.
        """
        level = kwargs.pop("level", 0) + 2
        start = len(rec.engine_events)
        value = orig_fast_eval(df, expr, level=level, **kwargs)
        events = rec.engine_events[start:]
        del rec.engine_events[start:]
        info = {"engine": events[-1]["engine"] if events else None, "engine_calls": len(events)}
        if events and events[-1]["engine"] == "numexpr":
            info["numexpr_dtype"] = events[-1]["numexpr_dtype"]
            info["pandas_return_type"] = events[-1]["pandas_return_type"]
            info["numexpr_expr"] = events[-1]["numexpr_expr"]
        if compare and info["engine"] == "numexpr":
            rec.quiet += 1
            try:
                alt = orig_fast_eval(df, expr, level=level, engine="python", **kwargs)
                a = np.asarray(value)
                b = np.asarray(alt)
                cmp = {"python_dtype": dtype_name(alt), "same_dtype": a.dtype == b.dtype}
                if a.shape == b.shape and a.dtype.kind in "fiub" and b.dtype.kind in "fiub":
                    if a.dtype == b.dtype:
                        cmp["same_bits"] = bits_equal(a, b)
                    else:
                        cmp["same_bits"] = False
                    st = diff_stats(b, a)
                    cmp["values_differ"] = st["differ"]
                    cmp["max_abs"] = st["max_abs"]
                info["python_engine"] = cmp
            except Exception as err:
                info["python_engine"] = {"error": repr(err)[:200]}
            finally:
                rec.quiet -= 1
        return value, info

    # ---- assign ---------------------------------------------------------------------------
    orig_read_assignment_spec = assign.read_assignment_spec

    def read_assignment_spec(file_name, *args, **kwargs):
        cfg = orig_read_assignment_spec(file_name, *args, **kwargs)
        try:
            rec.register_assign_spec(file_name, cfg)
        except Exception as err:
            rec.errors.append(f"register_assign_spec: {err!r}")
        return cfg

    patch(assign, "read_assignment_spec", read_assignment_spec)

    orig_assign_variables = assign.assign_variables
    ASSIGN_CODE = orig_assign_variables.__code__

    def assign_variables(*args, **kwargs):
        a = bind(orig_assign_variables, args, kwargs)
        spec = a.get("assignment_expressions")
        df = a.get("df")
        targets = list(spec.target)
        exprs = list(spec.expression)
        spec_file, match = rec.match_assign_spec(targets, exprs)
        rows = [
            {
                "i": i,
                "spec_row": i if spec_file else None,
                "target": t,
                "expression": e,
                "temp": t.startswith("_"),
                "temp_scalar": t.startswith("_") and t.isupper(),
                "throwaway": t == "_",
            }
            for i, (t, e) in enumerate(zip(targets, exprs))
        ]
        call = rec.new_call(
            "assign_variables",
            a.get("trace_label"),
            spec_file=spec_file,
            spec_match=match,
            df_alias=a.get("df_alias"),
            input=rec.table(df, role="input"),
            input_shape=list(df.shape),
            rows=rows,
        )
        call["locals"] = rec.describe_locals(a.get("locals_dict"))
        ctx = AssignCtx(rec, call, df, rows)
        rec.stack.append(ctx)
        try:
            result = orig_assign_variables(*args, **kwargs)
        finally:
            rec.stack.pop()
        after = list(spec.expression)
        for row, e in zip(rows, after):
            if e != row["expression"]:
                row["expression_rewritten"] = e
        ctx.write_raw()
        variables = result[0]
        rec.call_file(call, "output", variables)
        call["output_dtypes"] = {str(c): str(t) for c, t in variables.dtypes.items()}
        rec.counts["assign_rows"] += len(rows)
        return result

    patch(assign, "assign_variables", assign_variables)

    def assign_eval(expression, g=None, l=None):
        ctx = rec.top()
        if rec.quiet or not isinstance(ctx, AssignCtx) or sys._getframe(1).f_code is not ASSIGN_CODE:
            return _builtin_eval(expression, g, l)
        i = ctx.counter
        ctx.counter += 1
        ctx.current_row = i
        try:
            value = _builtin_eval(expression, g, l)
        finally:
            ctx.current_row = None
        ctx.record_raw(i, value)
        return value

    patch(assign, "eval", assign_eval)

    # ---- simulate: specs, coefficients ------------------------------------------------------
    orig_read_model_spec = simulate.read_model_spec

    def read_model_spec(filesystem, file_name):
        spec = orig_read_model_spec(filesystem, file_name)
        try:
            fn = str(file_name)
            if not fn.lower().endswith(".csv"):
                fn = f"{fn}.csv"
            rec.register_model_spec(filesystem.get_config_file_path(fn), spec)
        except Exception as err:
            rec.errors.append(f"register_model_spec: {err!r}")
        return spec

    patch(simulate, "read_model_spec", read_model_spec)

    orig_eval_coefficients = simulate.eval_coefficients

    def eval_coefficients(*args, **kwargs):
        a = bind(orig_eval_coefficients, args, kwargs)
        out = orig_eval_coefficients(*args, **kwargs)
        try:
            spec_file, spec_rows = rec.match_model_spec(out)
            call = rec.new_call("eval_coefficients", None, spec_file=spec_file, spec_rows=spec_rows, output_dtypes=sorted({str(t) for t in out.dtypes}))
            rec.call_file(call, "spec_used", out)
            coefs = a.get("coefficients")
            if isinstance(coefs, pd.DataFrame):
                coefs = coefs["value"]
            if isinstance(coefs, dict):
                coefs = pd.Series(coefs)
            if isinstance(coefs, pd.Series):
                rec.call_file(call, "coefficients", pd.DataFrame({"name": coefs.index.astype(str), "value": coefs.values}))
        except Exception as err:
            rec.errors.append(f"eval_coefficients: {err!r}")
        return out

    patch(simulate, "eval_coefficients", eval_coefficients)

    # ---- simulate: eval_utilities and eval_variables ------------------------------------------
    orig_eval_utilities = simulate.eval_utilities
    orig_eval_variables = simulate.eval_variables
    SIM_CODES = (orig_eval_utilities.__code__, orig_eval_variables.__code__)

    def spec_rows_meta(spec):
        if isinstance(spec.index, pd.MultiIndex):
            exprs = list(spec.index.get_level_values(simulate.SPEC_EXPRESSION_NAME))
            labels = list(spec.index.get_level_values(simulate.SPEC_LABEL_NAME))
        else:
            exprs = list(spec.index)
            labels = [None] * len(exprs)
        spec_file, spec_rows = rec.match_model_spec(spec)
        rows = [
            {"i": i, "spec_row": r, "label": lab, "expression": e, "python": e.startswith("@")}
            for i, (e, lab, r) in enumerate(zip(exprs, labels, spec_rows))
        ]
        return spec_file, rows

    def eval_utilities(*args, **kwargs):
        a = bind(orig_eval_utilities, args, kwargs)
        spec = a["spec"]
        choosers = a["choosers"]
        spec_file, rows = spec_rows_meta(spec)
        call = rec.new_call(
            "eval_utilities",
            a.get("trace_label"),
            spec_file=spec_file,
            choosers=rec.table(choosers, role="choosers"),
            choosers_shape=list(choosers.shape),
            spec_shape=list(spec.shape),
            coefficient_dtypes=sorted({str(t) for t in spec.dtypes}),
            alternatives=[jsonable(c) for c in spec.columns],
            rows=rows,
        )
        call["locals"] = rec.describe_locals(a.get("locals_d"))
        rec.call_file(call, "coefficients", spec)
        ctx = SimCtx(rec, call, choosers, rows)
        rec.stack.append(ctx)
        try:
            utilities = orig_eval_utilities(*args, **kwargs)
        finally:
            rec.stack.pop()
        try:
            finish_eval_utilities(ctx, spec, choosers, utilities)
        except Exception as err:
            call["finish_error"] = repr(err)[:300]
            rec.errors.append(f"eval_utilities finish: {err!r}")
        rec.counts["simulate_rows"] += len(rows)
        return utilities

    def finish_eval_utilities(ctx, spec, choosers, utilities):
        call = ctx.call
        ctx.write_raw()
        n = len(choosers)
        ev = np.empty((spec.shape[0], n))  # float64, as core/simulate.py:712
        scalars = getattr(ctx, "scalars", {})
        for i, row in enumerate(ctx.rows):
            name = row.get("column")
            if name is not None:
                ev[i] = np.asarray(ctx.cols[name])  # positional, as core/simulate.py:754
            elif i in scalars:
                ev[i] = scalars[i]
            else:
                ev[i] = np.nan
                row["not_in_matrix"] = True
        evf = pd.DataFrame(ev.T, index=choosers.index, columns=[f"r{i:04d}" for i in range(spec.shape[0])])
        rec.call_file(call, "expression_values", evf)
        rec.call_file(call, "utilities", utilities)
        coef64 = spec.astype(np.float64).values
        rec.quiet += 1
        try:
            dot = np.dot(ev.T, coef64)
            seq = np.zeros((n, coef64.shape[1]))
            for i in range(coef64.shape[0]):
                seq = seq + ev[i][:, None] * coef64[i][None, :]
        finally:
            rec.quiet -= 1
        u = utilities.values
        check = {
            "rebuilt_dot_equals_utilities_bits": bits_equal(dot, u),
            "sequential_vs_utilities": diff_stats(u, seq),
        }
        check["sequential_equals_utilities"] = check["sequential_vs_utilities"]["differ"] == 0
        call["dot_check"] = check

    patch(simulate, "eval_utilities", eval_utilities)

    def eval_variables(*args, **kwargs):
        a = bind(orig_eval_variables, args, kwargs)
        exprs = list(a["exprs"])
        df = a["df"]
        rows = [{"i": i, "expression": e, "python": e.startswith("@")} for i, e in enumerate(exprs)]
        call = rec.new_call("eval_variables", a.get("trace_label"), input=rec.table(df, role="input"), rows=rows)
        call["locals"] = rec.describe_locals(a.get("locals_d"))
        ctx = VarsCtx(rec, call, df, rows)
        rec.stack.append(ctx)
        try:
            values = orig_eval_variables(*args, **kwargs)
        finally:
            rec.stack.pop()
        ctx.write_raw()
        rec.call_file(call, "values", values)
        call["values_dtypes"] = {str(c): str(t) for c, t in values.dtypes.items()}
        return values

    patch(simulate, "eval_variables", eval_variables)

    def sim_eval(expression, g=None, l=None):
        ctx = rec.top()
        if rec.quiet or not isinstance(ctx, (SimCtx, VarsCtx)) or sys._getframe(1).f_code not in SIM_CODES:
            return _builtin_eval(expression, g, l)
        i = ctx.counter
        ctx.counter += 1
        ctx.current_row = i
        try:
            value = _builtin_eval(expression, g, l)
        finally:
            ctx.current_row = None
        ctx.record_raw(i, value)
        if is_scalar(value):
            if not hasattr(ctx, "scalars"):
                ctx.scalars = {}
            ctx.scalars[i] = value
        return value

    def sim_fast_eval(df, expr, **kwargs):
        ctx = rec.top()
        if rec.quiet or not isinstance(ctx, (SimCtx, VarsCtx)) or sys._getframe(1).f_code not in SIM_CODES:
            level = kwargs.pop("level", 0)
            return orig_fast_eval(df, expr, level=level + 1, **kwargs)
        i = ctx.counter
        ctx.counter += 1
        ctx.current_row = i
        try:
            value, info = run_fast_eval(df, expr, kwargs)
        finally:
            ctx.current_row = None
        ctx.record_raw(i, value, info)
        if is_scalar(value):
            if not hasattr(ctx, "scalars"):
                ctx.scalars = {}
            ctx.scalars[i] = value
        return value

    patch(simulate, "eval", sim_eval)
    patch(simulate, "fast_eval", sim_fast_eval)

    # ---- interaction utilities ----------------------------------------------------------------
    orig_eiu = interaction_simulate.eval_interaction_utilities
    EIU_CODE = orig_eiu.__code__

    def eval_interaction_utilities(*args, **kwargs):
        a = bind(orig_eiu, args, kwargs)
        spec = a["spec"]
        df = a["df"]
        if isinstance(spec.index, pd.MultiIndex):
            exprs = list(spec.index.get_level_values(simulate.SPEC_EXPRESSION_NAME))
            labels = list(spec.index.get_level_values(simulate.SPEC_LABEL_NAME))
        else:
            exprs = list(spec.index)
            labels = list(spec.index)
        coefficients = [c for c in spec.iloc[:, 0]]  # same iteration as core/interaction_simulate.py:289
        spec_file, spec_rows = rec.match_model_spec(spec)
        rows = []
        for i, (e, lab, c, r) in enumerate(zip(exprs, labels, coefficients, spec_rows)):
            temp = e.startswith("_")
            rows.append(
                {
                    "i": i,
                    "spec_row": r,
                    "label": lab,
                    "expression": e,
                    "temp": temp,
                    "target": e[: e.index("@")] if temp else None,
                    "python": temp or e.startswith("@"),
                    "coefficient": jsonable(c),
                    "coefficient_type": type_name(c),
                }
            )
        call = rec.new_call(
            "eval_interaction_utilities",
            a.get("trace_label"),
            spec_file=spec_file,
            df=rec.table(df, role="interaction_df"),
            df_shape=list(df.shape),
            coefficient_dtype=str(spec.dtypes.iloc[0]),
            rows=rows,
        )
        call["locals"] = rec.describe_locals(a.get("locals_d"))
        rec.call_file(call, "coefficients", spec)
        ctx = InteractionCtx(rec, call, df, rows, coefficients)
        rec.stack.append(ctx)
        try:
            result = orig_eiu(*args, **kwargs)
        finally:
            rec.stack.pop()
        try:
            utilities = result[0]
            ctx.write_raw()
            if ctx.terms:
                rec.call_file(call, "terms", pd.DataFrame(ctx.terms, index=df.index))
            rec.call_file(call, "utilities", utilities)
            acc = np.zeros(len(df))
            for i in range(len(rows)):
                name = f"t{i:04d}"
                if name in ctx.terms:
                    acc += ctx.terms[name].astype("float")
            call["running_sum_check"] = {
                "accumulator_dtype": "float64",
                "sequential_equals_utilities_bits": bits_equal(acc, utilities["utility"].values),
                "diff": diff_stats(utilities["utility"].values, acc),
            }
        except Exception as err:
            call["finish_error"] = repr(err)[:300]
            rec.errors.append(f"eval_interaction_utilities finish: {err!r}")
        rec.counts["interaction_rows"] += len(rows)
        return result

    patch(interaction_simulate, "eval_interaction_utilities", eval_interaction_utilities)

    def interaction_record(ctx: InteractionCtx, i, value, info=None):
        ctx.record_raw(i, value, info)
        row = ctx.rows[i]
        if row["temp"]:
            return
        df = ctx.df
        # replicate to_series (core/interaction_simulate.py:217-222) for '@' rows
        if row["expression"].startswith("@"):
            if np.isscalar(value):
                v = pd.Series([value] * len(df), index=df.index)
            elif isinstance(value, np.ndarray):
                v = pd.Series(value, index=df.index)
            else:
                v = value
        else:
            v = value
        rec.quiet += 1
        try:
            term = v * ctx.coefficients[i]  # core/interaction_simulate.py:342 before .astype("float")
            row["term_dtype"] = dtype_name(term)
            ctx.terms[f"t{i:04d}"] = column_values(term)
        except Exception as err:
            row["term_error"] = repr(err)[:200]
        finally:
            rec.quiet -= 1

    def int_eval(expression, g=None, l=None):
        ctx = rec.top()
        if rec.quiet or not isinstance(ctx, InteractionCtx) or sys._getframe(1).f_code is not EIU_CODE:
            return _builtin_eval(expression, g, l)
        i = ctx.counter
        ctx.counter += 1
        ctx.current_row = i
        try:
            value = _builtin_eval(expression, g, l)
        finally:
            ctx.current_row = None
        interaction_record(ctx, i, value)
        return value

    def int_fast_eval(df, expr, **kwargs):
        ctx = rec.top()
        if rec.quiet or not isinstance(ctx, InteractionCtx) or sys._getframe(1).f_code is not EIU_CODE:
            level = kwargs.pop("level", 0)
            return orig_fast_eval(df, expr, level=level + 1, **kwargs)
        i = ctx.counter
        ctx.counter += 1
        ctx.current_row = i
        try:
            value, info = run_fast_eval(df, expr, kwargs)
        finally:
            ctx.current_row = None
        interaction_record(ctx, i, value, info)
        return value

    patch(interaction_simulate, "eval", int_eval)
    patch(interaction_simulate, "fast_eval", int_fast_eval)

    # ---- logit kernels --------------------------------------------------------------------------
    def kernel(owner, name, kind, pre, post):
        orig = getattr(owner, name)

        def wrapper(*args, **kwargs):
            if rec.quiet:
                return orig(*args, **kwargs)
            a = bind(orig, args, kwargs)
            call = rec.new_call(kind, a.get("trace_label"))
            try:
                saved = pre(call, a)
            except Exception as err:
                saved = None
                call["pre_error"] = repr(err)[:300]
            rec.stack.append(_Frame(call))
            try:
                result = orig(*args, **kwargs)
            finally:
                rec.stack.pop()
            try:
                post(call, a, saved, result)
            except Exception as err:
                call["post_error"] = repr(err)[:300]
                rec.errors.append(f"{kind} post: {err!r}")
            return result

        wrapper.__wrapped__ = orig
        patch(owner, name, wrapper)

    def copy_frame(x):
        return x.copy(deep=True) if isinstance(x, (pd.DataFrame, pd.Series)) else np.array(x, copy=True)

    # utils_to_probs
    def u2p_pre(call, a):
        u = a["utils"]
        call["args"] = {k: jsonable(a.get(k)) for k in ("exponentiated", "allow_zero_probs", "overflow_protection", "return_logsums")}
        call["utils_dtype"] = str(np.asarray(u.values).dtype)
        return copy_frame(u)

    def u2p_post(call, a, saved, result):
        rec.call_file(call, "utils", saved)
        if isinstance(result, tuple):
            rec.call_file(call, "probs", result[0])
            rec.call_file(call, "logsums", result[1].to_frame("logsum"))
        else:
            rec.call_file(call, "probs", result)
        call["probs_dtype"] = str((result[0] if isinstance(result, tuple) else result).values.dtype)

    kernel(logit, "utils_to_probs", "utils_to_probs", u2p_pre, u2p_post)

    def u2l_pre(call, a):
        call["args"] = {k: jsonable(a.get(k)) for k in ("exponentiated", "allow_zero_probs")}
        return copy_frame(a["utils"])

    def u2l_post(call, a, saved, result):
        rec.call_file(call, "utils", saved)
        rec.call_file(call, "logsums", result.to_frame("logsum"))
        call["logsums_dtype"] = str(result.dtype)

    kernel(logit, "utils_to_logsums", "utils_to_logsums", u2l_pre, u2l_post)

    def mc_pre(call, a):
        call["args"] = {"allow_bad_probs": jsonable(a.get("allow_bad_probs"))}
        return copy_frame(a["probs"])

    def mc_post(call, a, saved, result):
        choices, rands = result
        rec.call_file(call, "probs", saved)
        rec.call_file(call, "choices", pd.DataFrame({"choice": choices.values, "rand": np.asarray(rands.values)}, index=choices.index))
        call["choices_dtype"] = str(choices.dtype)
        call["rands_dtype"] = str(rands.dtype)
        call["bad_choices"] = int((choices.values == -99).sum())

    kernel(logit, "make_choices", "make_choices", mc_pre, mc_post)

    def ub_pre(call, a):
        return copy_frame(a["utilities"])

    def ub_post(call, a, saved, result):
        rec.call_file(call, "utilities", saved)
        rec.call_file(call, "choices", pd.DataFrame({"choice": result[0].values}, index=result[0].index))

    kernel(logit, "make_choices_utility_based", "make_choices_utility_based", ub_pre, ub_post)

    # nested logit
    def neu_pre(call, a):
        call["nest_spec"] = nest_spec_json(a.get("nest_spec"))
        return copy_frame(a["raw_utilities"])

    def neu_post(call, a, saved, result):
        rec.call_file(call, "raw_utilities", saved)
        rec.call_file(call, "nested_exp_utilities", result)

    kernel(simulate, "compute_nested_exp_utilities", "nested_exp_utilities", neu_pre, neu_post)

    def nprob_pre(call, a):
        return copy_frame(a["nested_exp_utilities"])

    def nprob_post(call, a, saved, result):
        rec.call_file(call, "nested_exp_utilities", saved)
        rec.call_file(call, "nested_probabilities", result)

    kernel(simulate, "compute_nested_probabilities", "nested_probabilities", nprob_pre, nprob_post)

    def base_pre(call, a):
        return copy_frame(a["nested_probabilities"])

    def base_post(call, a, saved, result):
        rec.call_file(call, "nested_probabilities", saved)
        rec.call_file(call, "base_probabilities", result)

    kernel(simulate, "compute_base_probabilities", "base_probabilities", base_pre, base_post)

    def nl_pre(call, a):
        call["want_logsums"] = bool(a.get("want_logsums"))
        return None

    def nl_post(call, a, saved, result):
        if isinstance(result, pd.DataFrame):
            rec.call_file(call, "choices", result)
        else:
            rec.call_file(call, "choices", result.to_frame("choice"))

    kernel(simulate, "eval_nl", "eval_nl", nl_pre, nl_post)
    kernel(simulate, "eval_mnl", "eval_mnl", lambda c, a: None, nl_post)

    def ls_post(call, a, saved, result):
        rec.call_file(call, "logsums", result.to_frame("logsum"))
        call["logsums_dtype"] = str(result.dtype)

    kernel(simulate, "eval_nl_logsums", "eval_nl_logsums", lambda c, a: None, ls_post)
    kernel(simulate, "eval_mnl_logsums", "eval_mnl_logsums", lambda c, a: None, ls_post)

    # ---- interaction sampling and choice ---------------------------------------------------------
    def msc_pre(call, a):
        call["sample_size"] = int(a.get("sample_size"))
        call["alt_col_name"] = a.get("alt_col_name")
        alts = a.get("alternatives")
        call["alternative_ids"] = jsonable(list(alts.index)) if alts is not None and len(alts) <= 5000 else None
        return copy_frame(a["probs"])

    def msc_post(call, a, saved, result):
        rec.call_file(call, "probs", saved)
        rec.call_file(call, "choices", result)
        call["dtypes"] = {str(c): str(t) for c, t in result.dtypes.items()}

    kernel(interaction_sample, "make_sample_choices", "sample_choices", msc_pre, msc_post)

    def is_post(call, a, saved, result):
        rec.call_file(call, "sample", result)
        call["dtypes"] = {str(c): str(t) for c, t in result.dtypes.items()}
        call["sample_size"] = jsonable(a.get("sample_size"))

    kernel(interaction_sample, "_interaction_sample", "interaction_sample", lambda c, a: None, is_post)
    for unused in ("make_sample_choices_eet", "make_sample_choices_poisson"):
        kernel(interaction_sample, unused, unused, lambda c, a: None, lambda c, a, s, r: None)

    def iss_post(call, a, saved, result):
        if isinstance(result, pd.DataFrame):
            rec.call_file(call, "choices", result)
        else:
            rec.call_file(call, "choices", result.to_frame("choice"))
        call["want_logsums"] = jsonable(a.get("want_logsums"))

    kernel(interaction_sample_simulate, "_interaction_sample_simulate", "interaction_sample_simulate", lambda c, a: None, iss_post)
    kernel(interaction_simulate, "_interaction_simulate", "interaction_simulate", lambda c, a: None, iss_post)

    # ---- random numbers ---------------------------------------------------------------------------
    SC = asim_random.SimpleChannel

    def rng_wrap(name, int_values=False):
        orig = getattr(SC, name)

        def wrapper(self, df, step_name, *args, **kwargs):
            if rec.quiet:
                return orig(self, df, step_name, *args, **kwargs)
            idx = df.index
            states = self.row_states.loc[idx, ["row_seed", "offset"]].copy()
            result = orig(self, df, step_name, *args, **kwargs)
            a = bind(orig, (self, df, step_name) + args, kwargs)
            call = rec.new_call(
                "rng",
                None,
                method=name,
                channel=self.channel_name,
                step=step_name,
                index_name=jsonable(idx.name),
                n_rows=int(len(idx)),
                result_dtype=dtype_name(result),
                result_shape=list(np.shape(result)),
            )
            for k in ("n", "size", "replace", "lognormal"):
                if k in a:
                    call[k] = jsonable(a[k])
            for k in ("mu", "sigma"):
                if k in a:
                    v = a[k]
                    call[k] = jsonable(v) if is_scalar(v) else {"type": type_name(v), "dtype": dtype_name(v)}
            if "a" in a:
                call["a"] = jsonable(a["a"]) if is_scalar(a["a"]) else {"type": type_name(a["a"]), "len": len(a["a"])}
            arr = np.asarray(result)
            nrows = len(idx)
            if arr.ndim == 1 and arr.size == nrows:
                per = 1
            elif nrows and arr.size % nrows == 0:
                per = arr.size // nrows
            else:
                per = 0
            if per:
                flat = arr.reshape(nrows, per)
                frame = pd.DataFrame(
                    {
                        "call_id": np.repeat(np.int64(call["id"]), nrows * per),
                        "row_pos": np.repeat(np.arange(nrows, dtype=np.int64), per),
                        "row_id": np.repeat(np.asarray(idx, dtype=np.int64), per),
                        "row_seed": np.repeat(states["row_seed"].to_numpy().astype(np.int64), per),
                        "offset_before": np.repeat(states["offset"].to_numpy().astype(np.int64), per),
                        "k": np.tile(np.arange(per, dtype=np.int64), nrows),
                        "value": flat.reshape(-1).astype(np.int64 if int_values else np.float64),
                    }
                )
                (rec.buffer().rng_choice_rows if int_values else rec.buffer().rng_rows).append(frame)
                call["file"] = "rng_choices.parquet" if int_values else "rng_values.parquet"
            else:
                call["file"] = rec.call_file(call, "values", as_frame(arr))
            return result

        wrapper.__wrapped__ = orig
        patch(SC, name, wrapper)

    rng_wrap("random_for_df")
    rng_wrap("normal_for_df")
    rng_wrap("choice_for_df", int_values=True)
    for unused in ("random_for_df_stable_alt_positions", "gumbel_for_df", "gumbel_max_positions_for_df", "gumbel_choice_positions_for_df"):
        if hasattr(SC, unused):
            rng_wrap(unused)

    R = asim_random.Random
    orig_external = R.get_external_rng
    orig_global = R.get_global_rng

    class RecordingRandomState(np.random.RandomState):
        """Same stream as the RandomState it copies; records choice() results."""

        call = None

        def choice(self, *args, **kwargs):
            out = super().choice(*args, **kwargs)
            if self.call is not None:
                self.call.setdefault("draws", []).append({"args": jsonable(list(args)), "kwargs": jsonable(kwargs)})
                rec.call_file(self.call, f"choice{len(self.call['draws']) - 1}", as_frame(out, "value"))
            return out

    def get_external_rng(self, one_off_step_name):
        prng = orig_external(self, one_off_step_name)
        call = rec.new_call("external_rng", one_off_step_name, seed=[int(self.base_seed), int(asim_random.hash32(one_off_step_name))])
        proxy = RecordingRandomState()
        proxy.set_state(prng.get_state())
        proxy.call = call
        return proxy

    def get_global_rng(self):
        prng = orig_global(self)
        rec.new_call("global_rng", self.step_name, seed=[int(self.base_seed), int(self.step_seed or 0)], note="state not recorded; only the hand-out")
        return prng

    patch(R, "get_external_rng", get_external_rng)
    patch(R, "get_global_rng", get_global_rng)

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

    # ---- skims ---------------------------------------------------------------------------------
    SD = skim_dictionary.SkimDict
    orig_lookup = SD.lookup
    orig_lookup_3d = SD.lookup_3d

    def record_skim(kind, key, orig, dest, dim3, result):
        cols = {"orig": np.asarray(orig), "dest": np.asarray(dest)}
        if dim3 is not None:
            d3 = np.asarray(dim3)
            cols["dim3"] = d3.astype(str) if d3.dtype == object else d3
        od = pd.DataFrame(cols)
        res = np.asarray(result)
        dt = str(res.dtype)
        call = rec.new_call(
            "skim_lookup",
            None,
            method=kind,
            key=jsonable(key),
            n=int(res.size),
            orig_dtype=dtype_name(orig),
            dest_dtype=dtype_name(dest),
            dim3_dtype=dtype_name(dim3) if dim3 is not None else None,
            result_dtype=dt,
            od=rec.table(od, role="skim_od"),
        )
        buf = rec.buffer()
        buf.skim_values.setdefault(dt, []).append(pd.DataFrame({"call_id": np.repeat(np.int64(call["id"]), res.size), "value": res.reshape(-1)}))
        buf.skim_buffered[dt] = buf.skim_buffered.get(dt, 0) + res.size
        call["file"] = f"skim_values_{dt}_part{buf.skim_parts.get(dt, 0):02d}.parquet"
        if buf.skim_buffered[dt] >= SKIM_FLUSH_ROWS:
            rec._flush_skims(buf, dt)

    def lookup(self, orig, dest, key):
        result = orig_lookup(self, orig, dest, key)
        if not rec.quiet:
            record_skim("lookup", key, orig, dest, None, result)
        return result

    def lookup_3d(self, orig, dest, dim3, key):
        result = orig_lookup_3d(self, orig, dest, dim3, key)
        if not rec.quiet:
            record_skim("lookup_3d", key, orig, dest, dim3, result)
        return result

    patch(SD, "lookup", lookup)
    patch(SD, "lookup_3d", lookup_3d)

    # ---- accessibility aggregation kernel ------------------------------------------------------------
    orig_acc = acc_mod._accumulate_accessibility

    def accumulate_accessibility(arr, orig_zone_count, dest_zone_count):
        out = orig_acc(arr, orig_zone_count, dest_zone_count)
        call = rec.new_call("accumulate_accessibility", None, arr_dtype=str(arr.dtype), out_dtype=str(out.dtype), orig_zone_count=int(orig_zone_count), dest_zone_count=int(dest_zone_count))
        rec.call_file(call, "arr", pd.DataFrame({"value": np.array(arr, copy=True)}))
        rec.call_file(call, "out", pd.DataFrame({"value": out}))
        a2 = np.asarray(arr).reshape(orig_zone_count, dest_zone_count)
        acc64 = np.empty(orig_zone_count)
        acc32 = np.empty(orig_zone_count, dtype=np.float32)
        for o in range(orig_zone_count):
            x64 = 0.0
            x32 = np.float32(0)
            for d in range(dest_zone_count):
                x64 += float(a2[o, d])
                x32 = np.float32(x32 + a2[o, d])
            acc64[o] = x64
            acc32[o] = x32
        call["matches"] = {
            "float64_accumulate_then_log1p_cast": bits_equal(np.log1p(acc64).astype(out.dtype), out),
            "float32_accumulate_then_log1p": bits_equal(np.log1p(acc32).astype(out.dtype), out),
        }
        return out

    patch(acc_mod, "_accumulate_accessibility", accumulate_accessibility)

    return patched


class _Frame:
    """Stack entry for kernel calls (so nested RNG and skim calls get a parent)."""

    def __init__(self, call):
        self.call = call
        self.current_row = None


def _flush_skims(self: Recorder, buf: StepBuffer, dt: str):
    parts = buf.skim_values.get(dt)
    if not parts:
        return
    df = pd.concat(parts, ignore_index=True)
    k = buf.skim_parts.get(dt, 0)
    rel = f"skim_values_{dt}_part{k:02d}.parquet"
    meta = write_parquet(df, buf.dir / rel)
    buf.tables[rel] = meta
    buf.skim_parts[dt] = k + 1
    buf.skim_values[dt] = []
    buf.skim_buffered[dt] = 0


Recorder._flush_skims = _flush_skims


def uninstall(patched):
    for owner, name, original in reversed(patched):
        if original is None:
            try:
                delattr(owner, name)
            except AttributeError:
                pass
        else:
            setattr(owner, name, original)
