"""Instrumented prototype_mtc reference run: per-expression and per-kernel fixtures.

Run with the pinned reference environment (see reference/setup.py), from the
repository root:

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_trace_fixtures.py

Options: --out (default fixtures/prototype_mtc/trace), --households (default 100).
With 100 households it takes about 2 minutes and writes about 133 MB of trace
plus 8 MB of pipeline output.

What it does:

1. Starts a plain `python -m activitysim run` of prototype_mtc in a subprocess
   (no instrumentation) under <out>/_runs/plain.
2. At the same time, runs the same configuration in this process under
   <out>/_runs/instrumented with the hooks in trace_hooks.py installed. The
   hooks wrap ActivitySim functions at runtime; the upstream clone is not
   edited.
3. Asserts that every checkpoint table of the two runs is identical (values,
   dtypes, index), including the final households, persons, tours, trips,
   and joint_tour_participants, and that the final CSV files are byte-equal.
   It then perturbs one value to show the comparison can fail.
4. Adds checkpoint references to each step's index.json and writes
   <out>/index.json and <out>/census.json (dtype census, engine and dot-product
   checks; see trace_census.py).

Both runs use build_fixtures.COMMON, `rng_base_seed: 0`, the household sample
size given, and a `models` list cut after trip_mode_choice plus write_tables.
Both run with one BLAS, OpenMP, numba, and numexpr thread, as the ActivitySim
command line sets by default (activitysim/__main__.py:22-29). That matters:
np.dot gives different last bits with more BLAS threads.

Output layout, one folder per model step (NN_step_name):

    index.json            calls in order, with spec file and row, shapes,
                          dtypes, and the files that hold each call's data
    tables/               content-addressed Parquet inputs shared by calls
    calls/                per-call Parquet files, <call id>_<part>.parquet
    rng_values.parquet    every uniform and normal draw (long format)
    rng_choices.parquet   every choice_for_df draw (long format)
    skim_values_*.parquet every skim lookup result (long format)
"""

from __future__ import annotations

import os

# Same "threadstopper" as activitysim/__main__.py:22-29 and cli/main.py:56-64, set
# before NumPy loads. The plain CLI run sets these too. Without them OpenBLAS
# uses every core, and np.dot in core/simulate.py:770 returns different last bits
# (measured: trip_mode_choice logsums differed by one ulp in 2 of 482 trips).
THREAD_ENV = ["MKL_NUM_THREADS", "OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "NUMBA_NUM_THREADS", "VECLIB_MAXIMUM_THREADS", "NUMEXPR_NUM_THREADS"]
for _name in THREAD_ENV:
    os.environ[_name] = "1"

import argparse  # noqa: E402
import json  # noqa: E402
import platform  # noqa: E402
import shutil
import subprocess
import sys
import time
from importlib.metadata import version
from pathlib import Path

import numpy as np
import pandas as pd

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from build_fixtures import COMMON, EXAMPLE, write_yaml  # noqa: E402

REPO = HERE.parent.parent
FINAL_TABLES = ["households", "persons", "tours", "trips", "joint_tour_participants"]


def model_steps() -> list[str]:
    import yaml

    settings = yaml.safe_load((EXAMPLE / "configs" / "settings.yaml").read_text(encoding="utf-8"))
    models = settings["models"]
    return models[: models.index("trip_mode_choice") + 1]


def case_settings(households: int, steps: list[str]) -> dict:
    return {**COMMON, "households_sample_size": households, "rng_base_seed": 0, "models": steps + ["write_tables"]}


def prepare_case(case_dir: Path, settings: dict) -> tuple[Path, Path]:
    if case_dir.exists():
        shutil.rmtree(case_dir)
    override = case_dir / "configs_override"
    write_yaml(settings, override / "settings.yaml")
    output = case_dir / "output"
    output.mkdir(parents=True)
    return override, output


def run_args(override: Path, output: Path) -> list[str]:
    return ["-c", str(override), "-c", str(EXAMPLE / "configs"), "-d", str(EXAMPLE / "data"), "-o", str(output)]


def start_plain(case_dir: Path, settings: dict) -> subprocess.Popen:
    override, output = prepare_case(case_dir, settings)
    cmd = [sys.executable, "-m", "activitysim", "run", *run_args(override, output)]
    print("+ (plain, background)", " ".join(cmd), flush=True)
    log = open(case_dir / "run.log", "w", encoding="utf-8")
    proc = subprocess.Popen(cmd, stdout=log, stderr=subprocess.STDOUT, text=True)
    proc._log = log  # type: ignore[attr-defined]
    return proc


def run_instrumented(case_dir: Path, settings: dict, trace_root: Path, steps: list[str]):
    import trace_hooks

    override, output = prepare_case(case_dir, settings)
    rec = trace_hooks.Recorder(trace_root, steps)
    patched = trace_hooks.install(rec)
    import argparse as _argparse

    from activitysim.cli import run as asim_run

    parser = _argparse.ArgumentParser()
    asim_run.add_run_args(parser)
    args = parser.parse_args(run_args(override, output))
    print("+ (instrumented, in process) activitysim run", " ".join(run_args(override, output)), flush=True)
    try:
        code = asim_run.run(args)
    finally:
        rec.close()
        trace_hooks.uninstall(patched)
    if code != 0:
        raise SystemExit(f"instrumented run failed with exit code {code}")
    return rec


# ----------------------------------------------------------------------------------------
# equality check
# ----------------------------------------------------------------------------------------


def frames_identical(a: pd.DataFrame, b: pd.DataFrame, what: str) -> None:
    """Raise AssertionError unless values, dtypes, column order, and index are identical (floats bit for bit)."""
    pd.testing.assert_frame_equal(a, b, check_exact=True, check_dtype=True, check_index_type=True, check_column_type=True, check_categorical=True, obj=what)
    for c in a.columns:
        if pd.api.types.is_float_dtype(a[c].dtype):
            va = a[c].to_numpy()
            vb = b[c].to_numpy()
            ui = f"u{va.dtype.itemsize}"
            assert np.array_equal(va.view(ui), vb.view(ui)), f"{what}: column {c} differs in bits"


def compare_runs(plain: Path, instrumented: Path) -> dict:
    sa = plain / "output" / "pipeline.parquetpipeline"
    sb = instrumented / "output" / "pipeline.parquetpipeline"
    files_a = sorted(p.relative_to(sa).as_posix() for p in sa.rglob("*.parquet"))
    files_b = sorted(p.relative_to(sb).as_posix() for p in sb.rglob("*.parquet"))
    assert files_a == files_b, f"checkpoint files differ: {set(files_a) ^ set(files_b)}"
    for rel in files_a:
        a = pd.read_parquet(sa / rel)
        b = pd.read_parquet(sb / rel)
        if rel == "checkpoints.parquet":
            a = a.drop(columns=["timestamp"])
            b = b.drop(columns=["timestamp"])
        frames_identical(a, b, rel)
    ck = pd.read_parquet(sb / "checkpoints.parquet")
    last = ck.set_index("checkpoint_name").loc["trip_mode_choice"]
    finals = {}
    for t in FINAL_TABLES:
        rel = f"{t}/{last[t]}.parquet"
        a = pd.read_parquet(sa / rel)
        b = pd.read_parquet(sb / rel)
        frames_identical(a, b, f"final {t}")
        finals[t] = {"checkpoint_file": rel, "rows": int(len(b)), "cols": int(b.shape[1])}
    csvs = sorted(p.name for p in (plain / "output").glob("final_*.csv"))
    for name in csvs:
        if name == "final_checkpoints.csv":
            continue  # holds wall-clock timestamps
        ba = (plain / "output" / name).read_bytes()
        bb = (instrumented / "output" / name).read_bytes()
        assert ba == bb, f"{name} differs between plain and instrumented runs"

    # show the comparison can fail: change one value in a copy of the final trips table
    trips = pd.read_parquet(sb / f"trips/{last['trips']}.parquet")
    broken = trips.copy()
    col = next(c for c in broken.columns if pd.api.types.is_float_dtype(broken[c]) and np.isfinite(broken[c].to_numpy()).any())
    pos = int(np.flatnonzero(np.isfinite(broken[col].to_numpy()))[0])
    j = broken.columns.get_loc(col)
    old = broken.iloc[pos, j]
    broken.iloc[pos, j] = np.nextafter(old, np.inf).astype(broken[col].dtype)
    assert broken.iloc[pos, j] != old
    try:
        frames_identical(trips, broken, "self-test")
    except AssertionError:
        self_test = f"perturbing trips.{col} at row {pos} by one ulp was detected"
    else:
        raise SystemExit("equality self-test failed: a one-ulp change was not detected")
    return {
        "identical": True,
        "checkpoint_files_compared": len(files_a),
        "final_tables": finals,
        "final_csvs_byte_equal": [c for c in csvs if c != "final_checkpoints.csv"],
        "self_test": self_test,
    }


# ----------------------------------------------------------------------------------------
# post-processing
# ----------------------------------------------------------------------------------------


def add_checkpoint_refs(trace_root: Path, run_dir: Path, steps: list[str]) -> dict:
    store = run_dir / "output" / "pipeline.parquetpipeline"
    store_rel = os.path.relpath(store, trace_root).replace("\\", "/")
    ck = pd.read_parquet(store / "checkpoints.parquet")
    tables = [c for c in ck.columns if c not in ("checkpoint_name", "timestamp")]
    rows = {r["checkpoint_name"]: r for _, r in ck.iterrows()}
    names = list(ck["checkpoint_name"])

    def refs(row):
        if row is None:
            return {}
        return {t: f"{store_rel}/{t}/{row[t]}.parquet" for t in tables if isinstance(row[t], str) and row[t]}

    dtypes: dict[str, dict] = {}
    for n, step in enumerate(steps, start=1):
        d = trace_root / f"{n:02d}_{step}" / "index.json"
        if not d.exists():
            continue
        index = json.loads(d.read_text(encoding="utf-8"))
        pos = names.index(step) if step in names else None
        before = rows.get(names[pos - 1]) if pos else None
        after = rows.get(step)
        cin, cout = refs(before), refs(after)
        index["checkpoint_store"] = store_rel
        index["checkpoint_in"] = cin
        index["checkpoint_out"] = cout
        index["checkpoint_changed"] = sorted(t for t in cout if cout.get(t) != cin.get(t))
        for t in index["checkpoint_changed"]:
            df = pd.read_parquet(trace_root / cout[t])
            dtypes.setdefault(t, {})[step] = {"index": [str(x) for x in df.index.names], "index_dtype": str(df.index.dtype), "columns": {c: str(v) for c, v in df.dtypes.items()}}
        d.write_text(json.dumps(index, indent=1), encoding="utf-8")
    return {"store": store_rel, "dtypes_by_table_and_step": dtypes}


def dir_size(path: Path) -> int:
    return sum(p.stat().st_size for p in path.rglob("*") if p.is_file())


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", type=Path, default=REPO / "fixtures" / "prototype_mtc" / "trace")
    parser.add_argument("--households", type=int, default=100)
    args = parser.parse_args()
    out: Path = args.out.resolve()
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)

    t0 = time.time()
    steps = model_steps()
    settings = case_settings(args.households, steps)
    plain = start_plain(out / "_runs" / "plain", settings)
    rec = run_instrumented(out / "_runs" / "instrumented", settings, out, steps)
    t_instr = time.time() - t0
    code = plain.wait()
    plain._log.close()  # type: ignore[attr-defined]
    if code != 0:
        tail = (out / "_runs" / "plain" / "run.log").read_text(encoding="utf-8", errors="replace")[-3000:]
        raise SystemExit(f"plain run failed with exit code {code}\n{tail}")

    equality = compare_runs(out / "_runs" / "plain", out / "_runs" / "instrumented")
    print(f"instrumented vs plain: {equality['checkpoint_files_compared']} checkpoint files identical; {equality['self_test']}", flush=True)
    checkpoints = add_checkpoint_refs(out, out / "_runs" / "instrumented", steps)

    import trace_census

    census = trace_census.build(out, steps)
    (out / "census.json").write_text(json.dumps(census, indent=1), encoding="utf-8")

    try:
        blas = np.show_config(mode="dicts").get("Build Dependencies", {}).get("blas", {})
    except Exception:
        blas = {}
    index = {
        "tool": "activitysim",
        "example": "prototype_mtc",
        "versions": {p: version(p) for p in ["activitysim", "numpy", "pandas", "numexpr", "numba", "pyarrow"]},
        "python": sys.version.split()[0],
        "platform": platform.platform(),
        "blas": blas,
        "thread_env": {k: os.environ.get(k) for k in THREAD_ENV},
        "settings": settings,
        "steps": rec.step_summaries,
        "calls_by_kind": {k: v for k, v in rec.counts.items() if not k.endswith("_rows")},
        "expression_rows_by_kind": {k: v for k, v in rec.counts.items() if k.endswith("_rows")},
        "series_ops_numexpr_gate": {str(k): v for k, v in rec.series_numexpr_gate.items()},
        "hook_errors": rec.errors,
        "equality_check": equality,
        "checkpoints": checkpoints,
        "census_file": "census.json",
        "seconds": {"instrumented_run": round(t_instr, 1), "total": round(time.time() - t0, 1)},
    }
    (out / "index.json").write_text(json.dumps(index, indent=1), encoding="utf-8")

    trace_bytes = sum(dir_size(p) for p in out.iterdir() if p.is_dir() and p.name != "_runs")
    runs_bytes = dir_size(out / "_runs")
    covered = [s for s in rec.step_summaries if s["number"] > 0]
    print(f"steps covered: {len(covered)} of {len(steps)} (folders 01 to {len(steps):02d}; 00_outside_steps holds calls made before the first step)")
    for s in rec.step_summaries:
        print(f"  {s['dir']}: " + (", ".join(f"{k} {v}" for k, v in sorted(s["counts"].items())) or "no hooked calls"))
    rows = {k: v for k, v in rec.counts.items() if k.endswith("_rows")}
    calls = {k: v for k, v in rec.counts.items() if not k.endswith("_rows")}
    print("calls by kind: " + ", ".join(f"{k} {v}" for k, v in sorted(calls.items())))
    print("expression rows recorded: " + ", ".join(f"{k} {v}" for k, v in sorted(rows.items())))
    if rec.errors:
        print(f"hook errors: {len(rec.errors)} (first: {rec.errors[0]})")
    print(f"size on disk: trace {trace_bytes / 1e6:.1f} MB, runs {runs_bytes / 1e6:.1f} MB")
    print(f"elapsed: {time.time() - t0:.0f} s")


if __name__ == "__main__":
    main()
