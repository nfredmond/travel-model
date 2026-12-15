"""Setup-only exact regional quantile fixtures from ActivitySim 1.6.0.

reference/upstream/activitysim/.venv/Scripts/python.exe reference/activitysim/build_large_quantiles.py --out fixtures/large_quantiles

The helper runs unmodified on the pinned checkout with NumPy's AVX2 dispatch.
All labels and ordered identities come from the helper, without reimplementing it.
"""
from __future__ import annotations

import argparse
import contextlib
import hashlib
import importlib
import io
import json
import os
import subprocess
import warnings
from pathlib import Path

import activitysim
import numpy as np
import pandas as pd
from threadpoolctl import threadpool_info

ROOT = Path(__file__).resolve().parents[2]
UPSTREAM = ROOT / "reference/upstream/activitysim"
PIN = "8ca6741c83e44e70fbfe718cb91066dece989805"
SORT_PIN = "9a1b616d5cd4eaf49f7664fb86ccc1d18bad2b8d"
MODULE = importlib.import_module("activitysim.abm.models.summarize")
AVX2_PROFILE = "SSSE3,SSE41,POPCNT,SSE42,AVX,F16C,FMA3,AVX2"


def check_runtime(*, full_build):
    """Check what NumPy selected before accepting any model comparisons."""
    # NumPy 2.2.6 numpy/_core/tests/test_cpu_features.py:193-232.
    # The four-lane and eight-lane argsorts can order equal values differently.
    if os.environ.get("NPY_DISABLE_CPU_FEATURES") or os.environ.get(
            "NPY_ENABLE_CPU_FEATURES", "") not in ("", AVX2_PROFILE):
        raise RuntimeError("Unexpected NumPy CPU override. Use scripts/verify-parity.ps1.")
    simd = np._core._multiarray_umath
    active = [name for name in simd.__cpu_dispatch__ if simd.__cpu_features__[name]]
    if set(active) != set(AVX2_PROFILE.split(",")):
        raise RuntimeError(f"Need the pinned NumPy AVX2 profile, found {active}.")
    if full_build:
        pools = [lib for lib in threadpool_info() if lib["user_api"] == "blas"]
        if not pools or any(
                lib["internal_api"] != "openblas" or lib.get("architecture") != "Haswell"
                or lib["num_threads"] != 1 for lib in pools):
            raise RuntimeError("ActivitySim fixtures require single-threaded OpenBLAS (Haswell).")
        print(f"NumPy {np.__version__} dispatch {','.join(active)}, "
              f"{len(pools)} single-threaded OpenBLAS libraries (Haswell)")
    return active


def cell(value):
    if pd.isna(value):
        return None
    if isinstance(value, (int, np.integer)):
        return int(value)
    if isinstance(value, (float, np.floating)):
        return float(value)
    return str(value)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures/large_quantiles")
    parser.add_argument("--check-runtime", action="store_true",
                        help="Verify the numerical environment without writing fixtures")
    args = parser.parse_args()
    out = args.out.resolve()
    assert out == (ROOT / "fixtures/large_quantiles").resolve() or out.is_relative_to(ROOT / "target")
    assert activitysim.__version__ == "1.6.0"
    assert np.__version__ == "2.2.6" and pd.__version__ == "2.3.2"
    assert Path(activitysim.__file__).resolve().is_relative_to(UPSTREAM.resolve())
    assert subprocess.check_output(["git", "-C", str(UPSTREAM), "rev-parse", "HEAD"], text=True).strip() == PIN
    dispatch = check_runtime(full_build=args.check_runtime)
    if args.check_runtime:
        return
    source = Path(MODULE.__file__)
    pinned = subprocess.check_output(["git", "-C", str(UPSTREAM), "show", f"{PIN}:activitysim/abm/models/summarize.py"])
    assert source.read_bytes().replace(b"\r\n", b"\n") == pinned.replace(b"\r\n", b"\n")
    cases = []
    rng = np.random.RandomState(20261211)

    def add(name, values, bins=5, dtype="float64"):
        values = np.asarray(values, dtype=dtype)
        # IDs exceed binary64's exact integer range and are deliberately unsorted.
        ids = 9007199254740993 + rng.permutation(len(values)).astype(np.int64) * 3
        data = pd.Series(values, index=pd.Index(ids, name="zone_id"), name="value")
        # Suppress the upstream pandas errors='ignore' deprecation only.
        with warnings.catch_warnings():
            warnings.filterwarnings("ignore", message="errors='ignore' is deprecated", category=FutureWarning)
            result = MODULE.quantiles(data, bins, "{rank}")
        assert len(result) == len(values)
        cases.append(dict(name=name, bins=bins, dtype=dtype,
                          values=[cell(v) for v in values], ids=[int(v) for v in ids],
                          expected_ids=[int(v) for v in result.index],
                          expected_labels=[cell(v) for v in result.array]))

    lengths = [2, 3, 4, 15, 16, 17, 63, 64, 65, 127, 128, 129, 255, 256,
               *range(257, 273), 287, 288, 289, 511, 512, 513, 1023, 1024,
               1025, 4095, 4096, 4097, 16383, 16384, 16385]
    for n in lengths:
        add(f"equal_{n}", np.full(n, 7.0))
        add(f"binary_{n}", rng.randint(0, 2, n))
        add(f"mixed_{n}", rng.randint(-11, 19, n) / 4)
        if n >= 3:
            add(f"missing_{n}", np.where(np.arange(n) % 11 == 0, np.nan,
                                         rng.randint(-3, 7, n)))
    for n in [257, 1025, 8193, 65537, 250003]:
        add(f"equal_large_{n}", np.zeros(n), 10)
        add(f"regional_ties_{n}", rng.choice([0, 0, 0, 1, 2, 5, 10, 25, 100], n), 7)
        add(f"continuous_{n}", rng.lognormal(2, 2, n), 5)
    for n in [257, 1025, 8193]:
        add(f"ascending_{n}", np.arange(n), 7, "int64")
        add(f"descending_{n}", np.arange(n)[::-1], 7, "int64")
        add(f"organ_pipe_{n}", np.minimum(np.arange(n), np.arange(n)[::-1]), 10, "int64")
        add(f"int64_extremes_{n}", rng.choice(np.array([-(2**63), -(2**53)-1, 0, 2**53+1, 2**63-1], dtype=np.int64), n), 5, "int64")
        add(f"signed_zero_{n}", rng.choice([-0.0, 0.0, -1.0, 1.0], n))
    add("all_missing_tail", [np.nan] * 63 + [1.0, 1.0] + [np.nan] * 513, 5)
    add("missing_compact_256", np.r_[np.zeros(256), np.full(31, np.nan)], 10)
    add("missing_compact_257", np.r_[np.zeros(257), np.full(31, np.nan)], 10)
    real_sources = []
    for filename, column in [("households.csv", "income"), ("persons.csv", "age"), ("land_use.csv", "TOTPOP")]:
        path = UPSTREAM / "activitysim/examples/prototype_mtc/data" / filename
        values = pd.read_csv(path)[column].to_numpy()
        real_sources.append(dict(path=path.relative_to(UPSTREAM).as_posix(), column=column,
                                 sha256=hashlib.sha256(path.read_bytes()).hexdigest(), rows=len(values)))
        add(f"mtc_{column}", values, 5, str(values.dtype))
        add(f"mtc_{column}_reversed", values[::-1], 7, str(values.dtype))
        if len(values) > 256:
            missing = values.astype(float).copy()
            missing[::13] = np.nan
            add(f"mtc_{column}_missing", missing, 10)
    runtime = io.StringIO()
    with contextlib.redirect_stdout(runtime):
        np.show_runtime()
    config = io.StringIO()
    with contextlib.redirect_stdout(config):
        np.show_config()
    sorting = importlib.import_module("pandas.core.sorting")
    metadata = dict(activitysim="1.6.0", commit=PIN, numpy=np.__version__, pandas=pd.__version__,
                    intel_sort_commit=SORT_PIN,
                    msvc_stl_behavioral_source_commit="8eca13a3bfd44300c848bb93153cded88168aea4",
                    actual_helper_executed=True,
                    source_sha256=hashlib.sha256(pinned).hexdigest(),
                    pandas_sorting_sha256=hashlib.sha256(Path(sorting.__file__).read_bytes()).hexdigest(),
                    numpy_dispatch=dispatch, numpy_runtime=runtime.getvalue(),
                    numpy_build_config=config.getvalue(), real_sources=real_sources,
                    citations=[f"https://github.com/ActivitySim/activitysim/blob/{PIN}/activitysim/abm/models/summarize.py#L113-L134",
                               f"https://github.com/intel/x86-simd-sort/blob/{SORT_PIN}/src/xss-common-argsort.h#L292-L502",
                               f"https://github.com/intel/x86-simd-sort/blob/{SORT_PIN}/src/avx2-emu-funcs.hpp#L114-L139",
                               "https://github.com/microsoft/STL/blob/8eca13a3bfd44300c848bb93153cded88168aea4/stl/inc/algorithm#L7238-L7399",
                               "https://github.com/numpy/numpy/blob/v2.2.6/numpy/_core/src/npysort/x86_simd_argsort.dispatch.cpp",
                               "https://github.com/pandas-dev/pandas/blob/v2.3.2/pandas/core/sorting.py#L429-L449"])
    out.mkdir(parents=True, exist_ok=True)
    (out / "quantiles.json").write_text(json.dumps(dict(metadata=metadata, cases=cases), allow_nan=False, separators=(",", ":")))
    print(f"{len(cases)} cases, {sum(len(c['values']) for c in cases)} rows: {out}")


if __name__ == "__main__":
    main()
