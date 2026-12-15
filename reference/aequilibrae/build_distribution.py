"""Capture single-core AequilibraE 1.7.2 distribution cases.

Run after build_fixtures.py. This script records the original operations,
including their inputs to IPF. It does not calculate reference gravity
weights or iterate the calibration formula itself. All floating values
are saved as IEEE-754 bits, with float32 cells widened exactly to float64.
"""
from __future__ import annotations

import argparse
import csv
import hashlib
import json
import os
import subprocess
import tempfile
import warnings
from contextlib import chdir, contextmanager
from importlib.metadata import version
from pathlib import Path
from unittest.mock import patch

for variable in ("OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS", "NUMEXPR_NUM_THREADS"):
    os.environ[variable] = "1"

import numpy as np
import pandas as pd
import aequilibrae.distribution.ipf as ipf_module
from aequilibrae.distribution import GravityApplication, GravityCalibration, Ipf, SyntheticGravityModel
from aequilibrae.distribution.cython.ipf_core import ipf_core
from aequilibrae.matrix import AequilibraeMatrix
from aequilibrae.parameters import Parameters

ROOT = Path(__file__).resolve().parents[2]
COMMIT = "2fe3537715f9e5ae191112a98915cec620c707a5"


def bits(values):
    return np.ascontiguousarray(values, dtype=np.float64).reshape(-1).view(np.uint64).tolist()


def matrix(values, name):
    a = np.array(values)
    result = AequilibraeMatrix()
    result.create_empty(zones=len(a), matrix_names=[name], data_type=a.dtype, memory_only=True)
    result.index[:] = 1001 + np.arange(len(a)) * 17
    result.computational_view([name])
    result.matrix_view[:, :] = a
    return result


@contextmanager
def capture():
    """Use one CPU even for the private Ipf created by GravityApplication."""
    fits = []
    trials = []
    fit = Ipf.fit
    evaluate = GravityCalibration._GravityCalibration__apply_gravity

    def one_core(instance):
        instance.cpus = 1
        return fit(instance)

    def trace(seed, rows, cols, **kwargs):
        assert kwargs["cores"] == 1
        before = bits(seed)
        step, gap = ipf_core(seed, rows, cols, **kwargs)
        fits.append(dict(seed=before, last=int(step), gap=bits(gap), result=bits(seed)))
        return step, gap

    def trial(instance):
        model = instance.model
        coefficient = model.beta if model.function == "EXPO" else model.alpha
        mean = evaluate(instance)
        trials.append(dict(values=bits([coefficient, mean, instance.gravity.gap]), last=fits[-1]["last"]))
        return mean

    with patch.object(Ipf, "fit", one_core), patch.object(ipf_module, "ipf_core", trace), \
            patch.object(GravityCalibration, "_GravityCalibration__apply_gravity", trial):
        yield fits, trials


def sioux_falls(folder):
    def read(file, field):
        with (folder / file).open(newline="", encoding="utf8") as f:
            records = list(csv.DictReader(f))
        mapping = {(int(r["origin"]), int(r["destination"])): float(r[field]) for r in records}
        assert len(mapping) == len(records) == 24 * 24
        return np.array([[mapping[i, j] for j in range(1, 25)] for i in range(1, 25)])

    return read("inputs/demand.csv", "matrix"), read("skims/skims_by_free_flow_time.csv", "free_flow_time")


def build(folder):
    demand, travel_time = sioux_falls(folder)
    defaults = Parameters().parameters["distribution"]
    cases = []

    def add(name, kind, values, rows=(), cols=(), *, dtype="float64", function=None, parameters=(),
            trips=None, limit=None, tolerance=None, cutoff=None, reject=None):
        raw = np.array(values, dtype=dtype)
        row, col = np.array(rows, dtype=float), np.array(cols, dtype=float)
        options = dict(defaults["ipf"])
        if kind in ("apply", "calibrate"):
            options.update(defaults["gravity"])
        if limit is not None:
            options["max iterations"] = limit
        if tolerance is not None:
            options["convergence level"] = tolerance
        if cutoff is not None:
            options["max trip length"] = cutoff
        record = dict(name=name, kind=kind, precision=dtype, n=len(raw), values=bits(raw),
                      rows=bits(row), cols=bits(col), function=function, parameters=bits(parameters),
                      observed=bits(trips) if trips is not None else [],
                      limit=options["max iterations"], settings=bits([
                          options["convergence level"], options["balancing tolerance"],
                          options.get("max trip length", -1), options.get("max error", .0001)]))
        with capture() as (fits, trials):
            try:
                if kind == "core":
                    step, gap = ipf_core(raw, row, col, max_iterations=options["max iterations"],
                                         tolerance=options["convergence level"], cores=1, warn=False)
                    record.update(last=int(step), gap=bits(gap), result=bits(raw))
                elif kind == "calibrate":
                    job = GravityCalibration(matrix=matrix(trips, "observed"), impedance=matrix(raw, "cost"),
                                             function=function, parameters=options)
                    job.calibrate()
                    assert len(trials) == job.itera == len(fits)
                    params = job.model.beta if function == "EXPO" else job.model.alpha
                    converged = any(line.startswith("Converged in ") for line in job.report)
                    assert converged != any(line.startswith("DID NOT CONVERGE") for line in job.report)
                    record.update(fits[-1], trials=trials, final=bits([params, job.gap]), converged=converged)
                    assert record["result"] == bits(job.result_matrix.matrix_view)
                else:
                    data = matrix(raw, "seed" if kind == "fit" else "cost")
                    df = pd.DataFrame({"p": row, "a": col}, index=data.index[:])
                    args = dict(vectors=df, row_field="p", column_field="a", parameters=options)
                    if kind == "fit":
                        job = Ipf(matrix=data, **args)
                        job.fit()
                        record["balanced"] = job.error is None
                    else:
                        model = SyntheticGravityModel()
                        model.function = function
                        if function in ("POWER", "GAMMA"):
                            model.alpha = float(parameters[0])
                        if function in ("EXPO", "GAMMA"):
                            model.beta = float(parameters[-1])
                        job = GravityApplication(impedance=data, model=model, **args)
                        job.apply()
                    assert len(fits) == 1
                    record.update(fits[0])
                    assert record["result"] == bits(job.output.matrix_view)
                    assert record["gap"] == bits(job.gap)
            except (ValueError, TypeError) as exc:
                if not reject or reject not in str(exc):
                    raise
                record["rejection"] = str(exc)
            else:
                if reject:
                    raise AssertionError(f"{name}: reference unexpectedly accepted input")
        cases.append(record)

    # All core cases exercise the compiled kernel on exactly the arrays saved.
    for dtype in ("float64", "float32"):
        for label, seed, p, a, limit, tol in [
            ("single", [[7]], [3], [3], 100, .0001),
            ("rectangular", [[1, 7, 2], [6, 3, 4]], [16, 25], [8, 17, 16], 250, 1e-6),
            ("zero_row", [[2, 9], [5, 7]], [0, 9], [0, 9], 25, .0001),
            ("zero_column", [[2, 7], [1, 5]], [2, 6], [8, 0], 17, .0001),
            ("empty", [[1, 2], [3, 4]], [0, 0], [0, 0], 3, .0001),
            ("unsupported", [[9, 0], [0, 0]], [9, 18], [9, 18], 25, .0001),
            ("strict_boundary", [[1]], [2], [2], 4, 1.),
            ("zero_tolerance", [[1]], [1], [1], 5, 0.),
            ("first_only", [[1.34, 5], [9, .026]], [56.1, 22.9], [45, 34], 1, .0001),
            ("infeasible", [[1, 0], [0, 1]], [90, 10], [40, 60], 9, .0001),
        ]:
            add(f"{label}_{dtype}", "core", seed, p, a, dtype=dtype, limit=limit, tolerance=tol)
        for n in (3, 8, 17, 129):
            rng = np.random.default_rng(7150+n)
            source = rng.random((n, n+1))
            source[source < .18] = 0.
            p = rng.integers(10, 250, n).astype(float)
            a = rng.integers(10, 250, n+1).astype(float)
            a *= p.sum() / a.sum()
            add(f"random_{n}_{dtype}", "core", source, p, a, dtype=dtype, limit=200, tolerance=1e-6)
        # Ipf.fit may use a different storage precision when copying a matrix.
        add(f"copied_nan_{dtype}", "fit", [[np.nan, 2.1], [3.2, 4.4]], [5, 7], [4, 8],
            dtype=dtype, limit=200)
    add("almost_balanced", "fit", [[1, 3], [4, 2]], [20, 25], [22, 23.0001])
    add("unbalanced_warning", "fit", [[1, 3], [4, 2]], [20, 25], [22, 25], limit=12)
    add("sioux_falls_fit", "fit", demand, demand.sum(1)[::-1], demand.sum(0))

    costs = np.array([[1., 6, 7], [5, 2, 1], [11, 4, 3]])
    obs = np.array([[3., 6, 2], [2, 8, 3], [9, 2, 7]])
    for fn, params in (("EXPO", [.16]), ("POWER", [1.3]), ("GAMMA", [.5, .17])):
        p, a = obs.sum(1), obs.sum(0)
        add(f"{fn}_small", "apply", costs, p, a, function=fn, parameters=params)
        add(f"{fn}_limit", "apply", costs, p, a, function=fn, parameters=params, limit=1)
        empty = costs.copy()
        np.fill_diagonal(empty, 0.)
        empty[0, 1] = np.nan
        add(f"{fn}_missing", "apply", empty, p, a, function=fn, parameters=params, limit=17)
        add(f"{fn}_no_origins", "apply", costs, [0, 26, 16], [17, 25, 0], function=fn, parameters=params)
        add(f"{fn}_sioux_falls", "apply", travel_time, demand.sum(1), demand.sum(0),
            function=fn, parameters=params)
    add("seed_cutoff", "apply", costs, [5, 3, 6], [4, 8, 2], function="EXPO", parameters=[.16], cutoff=16)
    add("strict_cutoff", "apply", costs, [2, 4, 3], [3, 1, 5], function="EXPO", parameters=[0.], cutoff=12)
    add("rescaled_columns", "apply", costs, [5, 3, 6], [4, 8, 2.0009], function="EXPO", parameters=[.11])
    for fn in ("EXPO", "POWER"):
        add(f"{fn}_estimate", "calibrate", costs, trips=obs, function=fn)
        add(f"{fn}_max_two", "calibrate", costs, trips=obs, function=fn, limit=2)
        add(f"{fn}_max_three", "calibrate", costs, trips=obs, function=fn, limit=3)
        add(f"{fn}_cutoff", "calibrate", costs, trips=obs / 100., function=fn, cutoff=7)
        add(f"{fn}_constant", "calibrate", np.ones((2, 2)), trips=np.ones((2, 2)), function=fn)
        add(f"{fn}_sioux_falls_calibrate", "calibrate", travel_time, trips=demand, function=fn)

    add("bad_totals", "apply", costs, [5, 3, 7], [4, 8, 2], function="EXPO", parameters=[.2],
        reject="Vectors are not balanced")
    for kind in ("zero", "negative"):
        for field in ("Observed", "Impedance"):
            invalid = np.zeros_like(costs) if kind == "zero" else costs - 2.
            add(f"bad_{kind}_{field}", "calibrate", invalid if field == "Impedance" else costs,
                trips=invalid if field == "Observed" else obs, function="POWER",
                reject=f"{field} matrix has " + ("negative values" if kind == "negative" else "only zero values"))
    assert len(cases) == len({x["name"] for x in cases}) == 68
    return cases


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures/distribution")
    parser.add_argument("--sioux-falls", type=Path, default=ROOT / "fixtures/sioux_falls")
    args = parser.parse_args()
    source = ROOT / "reference/upstream/aequilibrae"
    head = subprocess.check_output(["git", "-C", source, "rev-parse", "HEAD"], text=True).strip()
    if head != COMMIT or version("aequilibrae") != "1.7.2":
        raise RuntimeError("Use the pinned AequilibraE checkout and wheel")
    sioux = args.sioux_falls.resolve()
    with tempfile.TemporaryDirectory() as work, chdir(work), np.errstate(divide="ignore", invalid="ignore"):
        with warnings.catch_warnings():
            warnings.filterwarnings("ignore", message="Could not reach convergence.*", category=UserWarning)
            cases = build(sioux)
    payload = dict(upstream=head, version=version("aequilibrae"), cores=1, cases=cases)
    data = (json.dumps(payload, allow_nan=False, separators=(",", ":")) + "\n").encode()
    args.out.mkdir(parents=True, exist_ok=True)
    path = args.out / "cases.json"
    temp = path.with_suffix(".json.partial")
    with temp.open("wb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.replace(temp, path)
    print(f"{len(cases)} distribution cases, {hashlib.sha256(data).hexdigest()}, {path}")


if __name__ == "__main__":
    main()
