"""Dtype census over an instrumented trace (see build_trace_fixtures.py).

Reads only what the instrumented run recorded (each step's index.json and the
table metadata in it), except for `direct_checks`, which re-evaluates a few
operations on values taken from the recorded tables to state the NumPy,
pandas, and numexpr promotion rules in this environment.
"""

from __future__ import annotations

import ast
import json
from collections import Counter, defaultdict
from pathlib import Path

import numpy as np
import pandas as pd

FLOAT_KINDS = ("float32", "float64", "float16")


def category(dtype: str | None, result_type: str | None) -> str:
    if dtype is None:
        return f"other:{result_type}"
    if dtype in FLOAT_KINDS:
        return dtype
    if dtype == "bool":
        return "bool"
    if dtype.startswith(("int", "uint")):
        return "integer"
    if dtype == "float(python)":
        return "scalar:float"
    if dtype in ("int(python)", "bool(python)"):
        return "scalar:" + dtype.split("(")[0]
    return f"other:{dtype}"


def load_steps(root: Path, steps: list[str]):
    for n, step in enumerate(steps, start=1):
        p = root / f"{n:02d}_{step}" / "index.json"
        if p.exists():
            yield step, json.loads(p.read_text(encoding="utf-8"))


def table_dtypes(index: dict, rel: str | None) -> dict:
    if not rel:
        return {}
    meta = index["tables"].get(rel, {})
    dts = meta.get("dtypes", {})
    orig = meta.get("original_columns")
    if orig:
        return {str(o): dts.get(f"c{j}") for j, o in enumerate(orig)}
    return dict(dts)


# ----------------------------------------------------------------------------------------
# operand typing from the expression text and the recorded input dtypes
# ----------------------------------------------------------------------------------------

NP_FUNCS = {"where", "minimum", "maximum", "log", "log1p", "exp", "clip", "abs", "fmin", "fmax", "sqrt", "power", "round", "floor", "ceil"}
METHODS = {"clip", "fillna", "astype", "where", "isin", "between", "abs", "round", "map"}
OPS = {
    ast.Add: "+", ast.Sub: "-", ast.Mult: "*", ast.Div: "/", ast.FloorDiv: "//", ast.Mod: "%", ast.Pow: "**",
    ast.BitAnd: "&", ast.BitOr: "|", ast.Lt: "<", ast.LtE: "<=", ast.Gt: ">", ast.GtE: ">=", ast.Eq: "==", ast.NotEq: "!=",
}


class Typer:
    def __init__(self, columns: dict, names: dict, pandas_mode: bool, helpers: dict | None = None):
        self.columns = columns  # df column -> dtype
        self.names = names  # other visible names -> type string
        self.pandas_mode = pandas_mode
        self.helpers = helpers or {}  # helper table name (a DataFrame local) -> {column: dtype}

    def of(self, node):
        if isinstance(node, ast.Constant):
            v = node.value
            if isinstance(v, bool):
                return "py:bool"
            if isinstance(v, int):
                return "py:int"
            if isinstance(v, float):
                return "py:float"
            return None
        if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub) and isinstance(node.operand, ast.Constant):
            return self.of(node.operand)
        if isinstance(node, ast.Name):
            if self.pandas_mode and node.id in self.columns:
                return self.columns[node.id]
            if node.id in self.names:
                return self.names[node.id]
            if not self.pandas_mode and node.id in self.columns:
                return None
            return None
        if isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name):
            if node.value.id == "df":
                return self.columns.get(node.attr)
            if node.value.id in self.helpers:
                return self.helpers[node.value.id].get(node.attr)
        if isinstance(node, ast.Subscript) and isinstance(node.value, ast.Name) and node.value.id == "df":
            sl = node.slice
            if isinstance(sl, ast.Constant) and isinstance(sl.value, str):
                return self.columns.get(sl.value)
        if isinstance(node, ast.Compare):
            return "bool*"
        return None


def describe(node, typer: Typer):
    """Return a pattern key (tuple) for the top-level operation, or None."""
    if isinstance(node, ast.BinOp) and type(node.op) in OPS:
        lt, rt = typer.of(node.left), typer.of(node.right)
        if lt and rt:
            return ("binop", OPS[type(node.op)], lt, rt)
    if isinstance(node, ast.Compare) and len(node.ops) == 1 and type(node.ops[0]) in OPS:
        lt, rt = typer.of(node.left), typer.of(node.comparators[0])
        if lt and rt:
            return ("compare", OPS[type(node.ops[0])], lt, rt)
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, (ast.Invert, ast.Not)):
        t = typer.of(node.operand)
        if t:
            return ("unary", "~", t)
    if isinstance(node, ast.Call):
        f = node.func
        if isinstance(f, ast.Attribute) and isinstance(f.value, ast.Name) and f.value.id == "np" and f.attr in NP_FUNCS:
            types = tuple(typer.of(a) or "?" for a in node.args)
            if any(t != "?" for t in types):
                return ("np." + f.attr,) + types
        if isinstance(f, ast.Attribute) and f.attr in METHODS:
            t = typer.of(f.value)
            if t:
                args = tuple(typer.of(a) or "?" for a in node.args)
                kw = tuple(f"{k.arg}=" + (typer.of(k.value) or "?") for k in node.keywords)
                return ("." + f.attr, t) + args + kw
    return None


def parse(expr: str):
    text = expr.split(" # (")[0]
    if text.startswith("@"):
        text = text[1:]
    try:
        return ast.parse(text, mode="eval").body
    except SyntaxError:
        return None


def walk_patterns(node, typer):
    """Yield (pattern, node_is_top) for every node whose operands are directly typed."""
    for i, sub in enumerate(ast.walk(node)):
        key = describe(sub, typer)
        if key:
            yield key, i == 0


# ----------------------------------------------------------------------------------------
# census
# ----------------------------------------------------------------------------------------


def build(root: Path, steps: list[str]) -> dict:
    per_file = defaultdict(lambda: defaultdict(set))  # file -> expr key -> set(categories)
    file_kind = {}
    float32_rows = {}  # (file, row, expr) -> info
    engine = Counter()
    engine_examples = {}
    term_dtypes = Counter()
    term_examples = {}
    dot = {"calls": 0, "rebuilt_bits_equal": 0, "sequential_equal": 0, "elements": 0, "elements_differ": 0, "max_abs": 0.0, "max_rel": 0.0}
    dot_worst = None
    running = Counter()
    kernels = defaultdict(Counter)
    patterns = defaultdict(lambda: {"count": 0, "results": Counter(), "examples": []})
    locals_types = Counter()
    local_examples = {}
    constants_types = Counter()
    index_mismatch = []
    target_cause = {}  # assign target -> (file, cause) for float32 targets
    skim_dtypes = Counter()
    rng_methods = Counter()
    accessibility = Counter()
    row_kinds = Counter()

    for step, index in load_steps(root, steps):
        for k, v in (index.get("global_constants") or {}).items():
            constants_types[f"{v.get('type')}"] += 1
        calls = index["calls"]
        children = defaultdict(list)
        for c in calls:
            if "parent" in c:
                children[(c["parent"], c.get("parent_row"))].append(c)
        for c in calls:
            kind = c["kind"]
            if kind == "skim_lookup":
                skim_dtypes[(c["result_dtype"], c.get("orig_dtype"), c.get("dest_dtype"))] += 1
                continue
            if kind == "rng":
                rng_methods[(c["method"], c["channel"], c.get("result_dtype"))] += 1
                continue
            if kind == "accumulate_accessibility":
                accessibility[(c["arr_dtype"], c["out_dtype"], json.dumps(c["matches"], sort_keys=True))] += 1
                continue
            if kind in ("utils_to_probs",):
                kernels[kind][(c.get("utils_dtype"), c.get("probs_dtype"), json.dumps(c.get("args")))] += 1
            if kind in ("utils_to_logsums", "eval_nl_logsums", "eval_mnl_logsums"):
                kernels[kind][c.get("logsums_dtype")] += 1
            if kind == "make_choices":
                kernels[kind][(c.get("choices_dtype"), c.get("rands_dtype"), c.get("bad_choices"))] += 1
            if kind in ("sample_choices", "interaction_sample"):
                kernels[kind][json.dumps(c.get("dtypes"), sort_keys=True)] += 1
            if kind in ("eval_utilities",):
                kernels["eval_utilities.coefficient_dtypes"][json.dumps(c.get("coefficient_dtypes"))] += 1
            if kind in ("eval_interaction_utilities",):
                kernels["eval_interaction_utilities.coefficient_dtype"][c.get("coefficient_dtype")] += 1
            if kind == "eval_coefficients":
                kernels["eval_coefficients.output_dtypes"][json.dumps(c.get("output_dtypes"))] += 1

            if kind == "eval_utilities" and "dot_check" in c:
                dc = c["dot_check"]
                s = dc["sequential_vs_utilities"]
                dot["calls"] += 1
                dot["rebuilt_bits_equal"] += int(dc["rebuilt_dot_equals_utilities_bits"])
                dot["sequential_equal"] += int(dc["sequential_equals_utilities"])
                dot["elements"] += s["elements"]
                dot["elements_differ"] += s["differ"]
                if s["max_abs"] > dot["max_abs"]:
                    dot["max_abs"] = s["max_abs"]
                    dot_worst = {"step": step, "call": c["id"], "label": c.get("label"), "spec_file": c.get("spec_file"), "max_abs": s["max_abs"], "max_rel": s["max_rel"]}
                dot["max_rel"] = max(dot["max_rel"], s["max_rel"])
            if kind == "eval_interaction_utilities" and "running_sum_check" in c:
                running[bool(c["running_sum_check"]["sequential_equals_utilities_bits"])] += 1

            if kind not in ("assign_variables", "eval_utilities", "eval_interaction_utilities", "eval_variables"):
                continue

            # input dtypes and visible names
            in_rel = c.get("input") or c.get("choosers") or c.get("df")
            cols = table_dtypes(index, in_rel)
            names = {}
            helpers = {}
            for name, meta in (c.get("locals") or {}).items():
                t = meta.get("type")
                if "value" in meta and t in ("float", "int", "bool") or (t or "").startswith("numpy."):
                    tt = ("py:" + t) if t in ("float", "int", "bool") else t
                    names[name] = tt
                    locals_types[tt] += 1
                    local_examples.setdefault(tt, f"{step}: {name} = {meta.get('value')!r}")
                elif t == "Series":
                    names[name] = meta.get("dtype")
                elif t == "DataFrame" and meta.get("table"):
                    helpers[name] = table_dtypes(index, meta["table"])
            fname = c.get("spec_file") or f"(built in code: {c.get('label')})"
            file_kind[fname] = kind
            pandas_mode_default = kind != "assign_variables"
            prev_targets = {}
            for r in c.get("rows", []):
                expr = r.get("expression", "")
                row_kinds[(kind, "python" if (kind == "assign_variables" or r.get("python")) else "pandas_eval")] += 1
                cat = category(r.get("dtype"), r.get("result_type"))
                key = (r.get("spec_row"), expr if r.get("spec_row") is None else expr.split(" # (")[0], r.get("target") or r.get("label"))
                per_file[fname][key].add(cat)
                if r.get("index_equals_df") is False:
                    index_mismatch.append({"step": step, "file": fname, "expression": expr, "kind": kind})
                if "engine" in r:
                    ek = (r.get("engine"), r.get("numexpr_dtype"), r.get("pandas_return_type"), r.get("dtype"), (r.get("python_engine") or {}).get("python_dtype"), (r.get("python_engine") or {}).get("values_differ"))
                    engine[ek] += 1
                    engine_examples.setdefault(ek, f"{fname}: {expr}")
                if "term_dtype" in r:
                    tk = (r.get("dtype"), r.get("coefficient_type"), r.get("term_dtype"))
                    term_dtypes[tk] += 1
                    term_examples.setdefault(tk, f"{fname}: {expr}")

                pandas_mode = pandas_mode_default and not r.get("python")
                typer = Typer(cols, {**names, **prev_targets}, pandas_mode, helpers)
                if kind == "assign_variables":
                    typer.columns = cols  # df.X and df['X'] refer to the input table
                    typer.pandas_mode = False
                tree = parse(expr)
                if tree is not None and r.get("dtype"):
                    for pkey, top in walk_patterns(tree, typer):
                        if not top:
                            continue
                        p = patterns[pkey]
                        p["count"] += 1
                        p["results"][r["dtype"]] += 1
                        if len(p["examples"]) < 3:
                            p["examples"].append({"step": step, "file": fname, "expression": expr, "result": r["dtype"], "engine": r.get("engine") or "python eval"})

                if cat == "float32":
                    kids = children.get((c["id"], r.get("i")), [])
                    skims = sorted({str(k.get("key")) for k in kids if k["kind"] == "skim_lookup"})
                    f32cols, f16cols = [], []
                    if tree is not None:
                        for node in ast.walk(tree):
                            t = typer.of(node) if isinstance(node, (ast.Name, ast.Attribute, ast.Subscript)) else None
                            if t == "float32":
                                f32cols.append(ast.unparse(node))
                            elif t == "float16":
                                f16cols.append(ast.unparse(node))
                    if skims:
                        cause = "skim lookup in the expression"
                    elif any(n in prev_targets for n in f32cols if n.isidentifier()):
                        cause = "earlier float32 target or temp in the same spec"
                    elif any("." in n and n.split(".")[0] in helpers for n in f32cols):
                        cause = "float32 column of a helper table"
                    elif f32cols:
                        cause = "float32 column of the chooser or interaction table"
                    elif f16cols and pandas_mode:
                        cause = "float16 column widened to float32 by numexpr"
                    elif f16cols:
                        cause = "float16 operand promoted to float32"
                    elif "float32" in expr:
                        cause = "explicit cast"
                    else:
                        cause = "unresolved (see expression)"
                    f32cols = f32cols + f16cols
                    fk = (fname, r.get("spec_row"), expr)
                    info = float32_rows.setdefault(fk, {"file": fname, "spec_row": r.get("spec_row"), "target_or_label": r.get("target") or r.get("label"), "expression": expr, "kind": kind, "causes": set(), "float32_operands": set(), "skims": set(), "steps": set()})
                    info["causes"].add(cause)
                    info["float32_operands"].update(f32cols)
                    info["skims"].update(skims[:5])
                    info["steps"].add(step)
                    if r.get("target"):
                        target_cause.setdefault((fname, r["target"]), (fname, cause))
                        target_cause.setdefault(r["target"], (fname, cause))
                if r.get("target") and r.get("dtype") and kind in ("assign_variables", "eval_interaction_utilities"):
                    prev_targets[r["target"]] = r["dtype"]

    # per-file table
    files = {}
    for fname, rows in sorted(per_file.items()):
        counts = Counter()
        for cats in rows.values():
            if len(cats) == 1:
                counts[next(iter(cats))] += 1
            else:
                counts["mixed:" + "+".join(sorted(cats))] += 1
        files[fname] = {"kind": file_kind.get(fname), "expressions": len(rows), "by_result": dict(sorted(counts.items()))}

    f32 = []
    for info in float32_rows.values():
        info = {k: sorted(v) if isinstance(v, set) else v for k, v in info.items()}
        origins = {}
        for op in info["float32_operands"]:
            name = op.split(".")[-1]
            hit = target_cause.get((info["file"], name)) or target_cause.get(name)
            if hit:
                origins[op] = hit
        if origins:
            info["operand_origins"] = {k: list(v) for k, v in origins.items()}
        f32.append(info)
    f32.sort(key=lambda d: (d["file"], d["spec_row"] if d["spec_row"] is not None else -1, d["expression"]))

    pats = []
    for key, p in patterns.items():
        pats.append({"pattern": list(key), "count": p["count"], "results": dict(p["results"]), "examples": p["examples"]})
    pats.sort(key=lambda d: -d["count"])

    return {
        "row_kinds": {f"{k[0]}|{k[1]}": v for k, v in row_kinds.items()},
        "files": files,
        "float32_expressions": f32,
        "promotion_patterns": pats,
        "engine": [
            {"engine": k[0], "numexpr_dtype": k[1], "pandas_return_type": k[2], "result_dtype": k[3], "python_engine_dtype": k[4], "values_differ_vs_python_engine": k[5], "count": v, "example": engine_examples[k]}
            for k, v in engine.most_common()
        ],
        "interaction_terms": [
            {"raw_dtype": k[0], "coefficient_type": k[1], "term_dtype": k[2], "count": v, "example": term_examples[k]} for k, v in term_dtypes.most_common()
        ],
        "interaction_running_sum_equals_utilities": {str(k): v for k, v in running.items()},
        "dot_vs_sequential": {**dot, "worst": dot_worst},
        "kernels": {k: {str(kk): vv for kk, vv in v.items()} for k, v in kernels.items()},
        "skim_lookup_dtypes": {str(k): v for k, v in skim_dtypes.items()},
        "rng_methods": {str(k): v for k, v in rng_methods.items()},
        "accessibility_kernel": {str(k): v for k, v in accessibility.items()},
        "local_scalar_types": dict(locals_types),
        "local_scalar_examples": local_examples,
        "global_constant_types": dict(constants_types),
        "series_index_not_equal_to_df": index_mismatch[:200],
        "series_index_not_equal_to_df_count": len(index_mismatch),
        "direct_checks": direct_checks(root, steps),
        "blas_thread_check": blas_thread_check(root, steps),
        "transcendental_checks": transcendental_checks(root, steps),
    }


# ----------------------------------------------------------------------------------------
# exp, log, log1p as NumPy and numba compute them here, versus correctly rounded results
# ----------------------------------------------------------------------------------------


def _cr(fn: str, x: float, ftype) -> float:
    """Correctly rounded fn(x) for the target float type, from a 40-digit Decimal value."""
    from decimal import Decimal, localcontext

    with localcontext() as ctx:
        ctx.prec = 40
        d = Decimal(float(x))
        if fn == "exp":
            v = d.exp()
        elif fn == "log":
            v = d.ln()
        elif fn == "log1p":
            v = (d + 1).ln()
        else:
            raise ValueError(fn)
    if ftype is np.float64:
        return float(v)
    # through float64 first: double rounding can matter only within 2^-29 of a tie
    return ftype(float(v))


def _ulps(a: np.ndarray, b: np.ndarray) -> np.ndarray:
    bits = {2: np.int16, 4: np.int32, 8: np.int64}[a.dtype.itemsize]
    ia = a.view(bits).astype(np.int64)
    ib = b.view(bits).astype(np.int64)
    return np.abs(ia - ib)


def _compare(fn, inputs, numpy_out, ftype, limit=20000):
    inputs = np.asarray(inputs)
    numpy_out = np.asarray(numpy_out)
    if len(inputs) > limit:
        pick = np.linspace(0, len(inputs) - 1, limit).astype(np.int64)
        inputs, numpy_out = inputs[pick], numpy_out[pick]
    ref = np.array([_cr(fn, v, ftype) for v in inputs], dtype=ftype)
    u = _ulps(numpy_out.astype(ftype), ref)
    return {"values": int(len(inputs)), "differ": int((u > 0).sum()), "max_ulps": int(u.max()) if len(u) else 0}


def transcendental_checks(root: Path, steps: list[str]) -> dict:
    import numpy as np

    out = {"reference": "correctly rounded results from 40-digit decimal arithmetic"}
    exp_in, log_in = [], []
    acc_pairs = []
    for step, index in load_steps(root, steps):
        d = root / f"{index['step_number']:02d}_{step}"
        for c in index["calls"]:
            files = c.get("files", {})
            if c["kind"] == "utils_to_probs" and not (c.get("args") or {}).get("exponentiated") and "utils" in files and sum(map(len, exp_in)) < 200000:
                v = pd.read_parquet(d / files["utils"]).select_dtypes("float64").to_numpy().reshape(-1)
                exp_in.append(v[np.isfinite(v) & (np.abs(v) < 700)])
            if c["kind"] == "nested_exp_utilities" and "nested_exp_utilities" in files and sum(map(len, log_in)) < 200000:
                v = pd.read_parquet(d / files["nested_exp_utilities"])["root"].to_numpy()
                log_in.append(v[np.isfinite(v) & (v > 0)])
            if c["kind"] == "accumulate_accessibility":
                arr = pd.read_parquet(d / files["arr"])["value"].to_numpy()
                res = pd.read_parquet(d / files["out"])["value"].to_numpy()
                a2 = arr.reshape(c["orig_zone_count"], c["dest_zone_count"])
                for o in range(a2.shape[0]):
                    x = 0.0
                    for v in a2[o]:
                        x += float(v)
                    acc_pairs.append((x, res[o]))
    if exp_in:
        x = np.concatenate(exp_in)
        out["np.exp float64 (utils_to_probs inputs)"] = _compare("exp", x, np.exp(x), np.float64)
    if log_in:
        x = np.concatenate(log_in)
        out["np.log float64 (nested logit root, logsums)"] = _compare("log", x, np.log(x), np.float64)
    if acc_pairs:
        xs = np.array([p[0] for p in acc_pairs])
        ys = np.array([p[1] for p in acc_pairs])
        out["numba log1p float64 (accessibility kernel)"] = _compare("log1p", xs, ys, np.float64)
        out["np.log1p float64 on the same sums"] = _compare("log1p", xs, np.log1p(xs), np.float64)
    skim = _first_skim_values(root, steps)
    if skim is not None:
        arg = skim.astype(np.float32) * -0.05  # as accessibility.csv: exp(_auPkTime * dispersion_parameter_automobile)
        out["np.exp float32 (skim time * -0.05)"] = _compare("exp", arg, np.exp(arg), np.float32)
        out["np.log float32 (skim value + 1)"] = _compare("log", skim.astype(np.float32) + 1, np.log(skim.astype(np.float32) + 1), np.float32)
    small = np.arange(0, 100, dtype=np.int8)
    out["np.log1p int8 -> float16 (0..99)"] = _compare("log1p", small.astype(np.float64), np.log1p(small), np.float16)
    try:
        from numpy._core._multiarray_umath import __cpu_features__

        out["numpy_cpu_features_available"] = [k for k, v in __cpu_features__.items() if v]
    except Exception:
        pass
    return out


# ----------------------------------------------------------------------------------------
# BLAS thread count versus np.dot bits
# ----------------------------------------------------------------------------------------

_DOT_CODE = r"""
import json, sys
import numpy as np, pandas as pd
ev = pd.read_parquet(sys.argv[1]).to_numpy()
spec = pd.read_parquet(sys.argv[2])
coef = spec.select_dtypes("float32").to_numpy()
u = pd.read_parquet(sys.argv[3]).to_numpy()
expression_values = np.empty((ev.shape[1], ev.shape[0]))
expression_values[:] = ev.T
r = np.dot(expression_values.transpose(), coef.astype(np.float64))
d = np.abs(r - u)
print(json.dumps({"bits_equal": bool(np.array_equal(r, u)), "elements_differ": int((r != u).sum()), "max_abs": float(d.max())}))
"""


def blas_thread_check(root: Path, steps: list[str]) -> dict:
    """Re-run the largest recorded np.dot under different OPENBLAS_NUM_THREADS settings."""
    import os
    import subprocess
    import sys

    best = None
    for step, index in load_steps(root, steps):
        for c in index["calls"]:
            if c["kind"] == "eval_utilities" and "files" in c and "expression_values" in c["files"]:
                size = c["choosers_shape"][0] * c["spec_shape"][0] * c["spec_shape"][1]
                if best is None or size > best[0]:
                    best = (size, step, index, c)
    if best is None:
        return {"error": "no eval_utilities call recorded"}
    _, step, index, c = best
    d = root / f"{index['step_number']:02d}_{step}"
    args = [str(d / c["files"][k]) for k in ("expression_values", "coefficients", "utilities")]
    out = {"step": step, "call": c["id"], "label": c.get("label"), "choosers": c["choosers_shape"][0], "spec_rows": c["spec_shape"][0], "alternatives": c["spec_shape"][1], "recorded_with_openblas_threads": os.environ.get("OPENBLAS_NUM_THREADS"), "runs": {}}
    for threads in ["1", "2", "4", "8", "unset"]:
        env = dict(os.environ)
        if threads == "unset":
            env.pop("OPENBLAS_NUM_THREADS", None)
            env.pop("OMP_NUM_THREADS", None)
        else:
            env["OPENBLAS_NUM_THREADS"] = threads
        res = subprocess.run([sys.executable, "-c", _DOT_CODE, *args], env=env, capture_output=True, text=True)
        out["runs"][threads] = json.loads(res.stdout) if res.returncode == 0 else {"error": res.stderr[-500:]}
    return out


# ----------------------------------------------------------------------------------------
# direct checks on recorded values
# ----------------------------------------------------------------------------------------


def _first_skim_values(root: Path, steps: list[str]) -> np.ndarray | None:
    for n, step in enumerate(steps, start=1):
        for p in sorted((root / f"{n:02d}_{step}").glob("skim_values_float32_part*.parquet")):
            v = pd.read_parquet(p)["value"].to_numpy()
            if len(v):
                return v[:2000]
    return None


def direct_checks(root: Path, steps: list[str]) -> dict:
    import numexpr as ne

    x = _first_skim_values(root, steps)
    if x is None:
        return {"error": "no float32 skim values recorded"}
    x = x.astype(np.float32)
    n = len(x)
    i64 = np.arange(n, dtype=np.int64) % 7
    i8 = (np.arange(n) % 5).astype(np.int8)
    f64 = x.astype(np.float64) * 1.1
    b = (np.arange(n) % 2).astype(bool)
    s = pd.Series(x)
    np64 = np.float64(0.0175)
    out = {}

    def rec(name, value, ref=None):
        entry = {"dtype": str(np.asarray(value).dtype)}
        if ref is not None:
            v = np.asarray(value, dtype=np.float64)
            r = np.asarray(ref, dtype=np.float64)
            entry["differs_from_float64_math"] = int((v != r).sum())
        out[name] = entry

    rec("float32_col * 2.5 (numpy)", x * 2.5, x.astype(np.float64) * 2.5)
    rec("float32_col * 2 (numpy)", x * 2)
    rec("float32_col + int64_col (numpy)", x + i64)
    rec("float32_col + int8_col (numpy)", x + i8)
    rec("float32_col + float64_col (numpy)", x + f64)
    rec("float32_col * np.float64 scalar (numpy)", x * np64, x.astype(np.float64) * np64)
    rec("float32_col / 60 (numpy)", x / 60, x.astype(np.float64) / 60)
    rec("float32_col > 2.5 (numpy)", x > 2.5)
    rec("np.where(bool, float32_col, 0) (numpy)", np.where(b, x, 0))
    rec("np.where(bool, float32_col, 0.0) (numpy)", np.where(b, x, 0.0))
    rec("np.where(bool, float32_col, float64_col) (numpy)", np.where(b, x, f64))
    rec("np.minimum(float32_col, 3) (numpy)", np.minimum(x, 3))
    rec("np.maximum(float32_col, 0.5) (numpy)", np.maximum(x, 0.5))
    rec("np.log(float32_col) (numpy)", np.log(x + 1))
    rec("np.log1p(float32_col) (numpy)", np.log1p(x))
    rec("np.log1p(int8_col) (numpy)", np.log1p(i8))
    rec("np.log1p(int16_col) (numpy)", np.log1p(i8.astype(np.int16)))
    rec("np.log1p(int64_col) (numpy)", np.log1p(i64))
    rec("np.exp(float32_col) (numpy)", np.exp(-x))
    rec("Series(float32).clip(upper=3)", s.clip(upper=3))
    rec("Series(float32).clip(upper=3.5)", s.clip(upper=3.5))
    rec("Series(float32).fillna(0)", s.fillna(0))
    rec("Series(float32).astype(int)", s.astype(int))
    rec("bool_col * 2.5 (numpy)", b * 2.5)
    rec("bool_col * float32_col (numpy)", b * x)
    rec("bool_col + bool_col (numpy)", b + b)
    rec("bool_col & bool_col (numpy)", b & b)
    rec("int8_col * 2 (numpy)", i8 * 2)
    rec("int8_col * 2.5 (numpy)", i8 * 2.5)
    rec("int8_col / 2 (numpy)", i8 / 2)
    rec("float32_col * 2.5 (numexpr)", ne.evaluate("x * 2.5"), x.astype(np.float64) * 2.5)
    rec("float32_col / 60 (numexpr)", ne.evaluate("x / 60"), x.astype(np.float64) / 60)
    rec("float32_col + float64_col (numexpr)", ne.evaluate("x + f64"))
    rec("int8_col (numexpr)", ne.evaluate("i8"))
    rec("int8_col * 2 (numexpr)", ne.evaluate("i8 * 2"))
    rec("bool_col * float32_col (numexpr)", ne.evaluate("b * x"))
    df = pd.DataFrame({"x": x, "i8": i8, "b": b, "f64": f64})
    rec("float32_col * 2.5 (pandas eval)", df.eval("x * 2.5"), x.astype(np.float64) * 2.5)
    rec("float32_col / 60 (pandas eval)", df.eval("x / 60"), x.astype(np.float64) / 60)
    rec("int8_col (pandas eval)", df.eval("i8"))
    rec("(b) * float32_col (pandas eval)", df.eval("b * x"))
    rec("(i8 == 1) * float32_col (pandas eval)", df.eval("(i8 == 1) * x"))
    rec("float32_col * 2.5 (pandas eval, python engine)", df.eval("x * 2.5", engine="python"))
    i32 = i8.astype(np.int32)
    rec("int32_col * float32_col (numpy)", i32 * x)
    rec("int32_col * float32_col (numexpr)", ne.evaluate("i32 * x"))
    rec("int64_col * float32_col (numexpr)", ne.evaluate("i64 * x"))
    rec("int8_col * float32_col (pandas eval)", df.eval("i8 * x"))

    def same_bits(a, b):
        a, b = np.asarray(a), np.asarray(b)
        return bool(a.dtype == b.dtype and np.array_equal(a.view(f"u{a.dtype.itemsize}"), b.view(f"u{b.dtype.itemsize}")))

    out["pandas_eval_x*2.5_equals_numpy_x*2.5_bits"] = same_bits(df.eval("x * 2.5").to_numpy(), x * 2.5)
    out["pandas_eval_x/60_equals_numpy_x/60_bits"] = same_bits(df.eval("x / 60").to_numpy(), x / 60)
    out["raw_numexpr_x*2.5_is_float64_and_equals_float64_math"] = same_bits(ne.evaluate("x * 2.5"), x.astype(np.float64) * 2.5)
    # NEP 50: a Python float is rounded to float32 before a float32 operation
    out["numpy_x*0.1_equals_x*float32(0.1)_bits"] = same_bits(x * 0.1, x * np.float32(0.1))
    out["numpy_x*0.1_differs_from_float64_math_rounded_to_float32"] = int(((x * 0.1) != (x.astype(np.float64) * 0.1).astype(np.float32)).sum())
    out["numpy_compare_x<0.1_equals_x<float32(0.1)"] = bool(np.array_equal(x < 0.1, x < np.float32(0.1)))
    out["sample"] = f"{n} float32 skim values from the first recorded skim lookup"
    return out
