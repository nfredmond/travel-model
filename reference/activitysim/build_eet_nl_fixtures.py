"""Generate the nested logit explicit-error-term math fixture.

Run with the pinned ActivitySim reference environment (NumPy 2.2.6), after
`build_fixtures.py` has produced the `eet_seed0` and `eet_seed1` cases:

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_eet_nl_fixtures.py --out fixtures/prototype_mtc

With `use_explicit_error_terms` on, a nested logit choice draws two uniforms
per chooser for every nest node below the root and turns them into the log
of a positive-stable variate (`_log_positive_stable_for_df`,
`core/logit.py:452-479`). That formula takes `np.sin` and `np.log` of values
built from the draws, so the Rust port is only exact if its `sin` gives
NumPy's bits for every value a run uses.

This script reproduces every pair of uniforms the three mode choice steps of
`prototype_mtc` draw for their nests, in both EET cases, with ActivitySim's
own `Random` class: one stream per chooser (tours, or trips), seeded for the
step, two draws per node in the pre-order of the nest tree, starting at
offset 0 (nothing else draws on these streams in these steps before the
mode choice). It then calls the upstream `_log_positive_stable_for_df` on
them, and records `np.sin` of `alpha * u`, `u`, and `(1 - alpha) * u` and the
function's result, each as IEEE 754 bits (16 hex digits). For each `sin`
argument it also records the correctly rounded sine, from a 70-digit
`decimal` Taylor series on the argument's exact value, rounded to the
nearest double by CPython's correctly rounded string conversion.

Written: `<out>/eet_nl_math.csv` with columns case, step, chooser_id, node,
alpha, u0, u1, sin_alpha_u, sin_u, sin_one_minus_alpha_u, log_stable,
cr_sin_alpha_u, cr_sin_u, cr_sin_one_minus_alpha_u.
"""

from __future__ import annotations

import argparse
import struct
from collections.abc import Iterator
from decimal import Decimal, localcontext
from pathlib import Path
from tempfile import TemporaryDirectory

import numpy as np
import pandas as pd
import yaml

from activitysim.core import logit
from activitysim.core.random import Random

HERE = Path(__file__).resolve().parent
EXAMPLE = HERE.parent / "upstream" / "activitysim" / "activitysim" / "examples" / "prototype_mtc"

CASES = {"eet_seed0": 0, "eet_seed1": 1}

# step -> (settings file, coefficients file, checkpoint table, channel, index name)
STEPS = {
    "tour_mode_choice_simulate": ("tour_mode_choice.yaml", "tour_mode_choice_coefficients.csv", "tours", "tours", "tour_id"),
    "atwork_subtour_mode_choice": ("tour_mode_choice.yaml", "tour_mode_choice_coefficients.csv", "tours", "tours", "tour_id"),
    "trip_mode_choice": ("trip_mode_choice.yaml", "trip_mode_choice_coefficients.csv", "trips", "trips", "trip_id"),
}


_PI = Decimal(
    "3.14159265358979323846264338327950288419716939937510582097494459230781640628620899862803482534211706798214808651"
)


def correctly_rounded_sin(x: float) -> float:
    """sin(x) for 0 <= x <= pi, correctly rounded to float64."""
    with localcontext() as context:
        context.prec = 70
        d = Decimal(x)  # the double's exact value
        if d > _PI / 2:
            d = _PI - d
        term = d
        total = d
        d2 = d * d
        n = 1
        while abs(term) >= Decimal("1e-68"):
            term = -term * d2 / ((2 * n) * (2 * n + 1))
            total += term
            n += 1
        return float(total)


def correctly_rounded_sins(values: np.ndarray) -> np.ndarray:
    assert (values >= 0).all() and (values <= np.pi).all()
    # Windows would load a full ActivitySim and pandas process per CPU.
    return np.fromiter(map(correctly_rounded_sin, values.tolist()), dtype=np.float64, count=len(values))


def bits(a: np.ndarray) -> list[str]:
    return ["%016x" % struct.unpack("<Q", struct.pack("<d", float(x)))[0] for x in a]


def nodes_in_pre_order(spec: dict, coefficients: dict[str, float]) -> list[tuple[str, float]]:
    """Non-root nodes in the pre-order `each_nest` yields (core/logit.py:951-1055)."""
    out = []

    def walk(nest: dict, is_root: bool) -> None:
        coef = nest["coefficient"]
        value = coefficients[coef] if isinstance(coef, str) else float(coef)
        if not is_root:
            out.append((nest["name"], value))
        for alt in nest["alternatives"]:
            if isinstance(alt, dict):
                walk(alt, False)

    walk(spec, True)
    return out


class _Uniforms:
    """Stands in for the run's Random: hands over pre-drawn uniforms."""

    def __init__(self, uniforms: np.ndarray):
        self.uniforms = uniforms

    def random_for_df(self, df, n=1):
        assert n == 2
        return self.uniforms


class _State:
    def __init__(self, uniforms: np.ndarray):
        self.rng = _Uniforms(uniforms)

    def get_rn_generator(self):
        return self.rng


def checkpoint_ids(case_dir: Path, table: str, step: str) -> np.ndarray:
    df = pd.read_parquet(case_dir / "output" / "pipeline.parquetpipeline" / table / f"{step}.parquet")
    if step == "atwork_subtour_mode_choice":
        df = df[df["tour_category"] == "atwork"]
    return np.sort(df.index.to_numpy())


def frames(root: Path) -> Iterator[pd.DataFrame]:
    for case, seed in CASES.items():
        case_dir = root / case
        for step, (settings_file, coef_file, table, channel, index_name) in STEPS.items():
            settings = yaml.safe_load((EXAMPLE / "configs" / settings_file).read_text(encoding="utf-8"))
            coefficients = pd.read_csv(EXAMPLE / "configs" / coef_file, comment="#").set_index("coefficient_name")["value"]
            nodes = nodes_in_pre_order(settings["NESTS"], coefficients.astype(float).to_dict())
            ids = checkpoint_ids(case_dir, table, step)
            df = pd.DataFrame({"_": 0}, index=pd.Index(ids, name=index_name))

            rng = Random()
            rng.set_base_seed(seed)
            rng.add_channel(channel, df)
            rng.begin_step(step)
            uniforms = rng.random_for_df(df, n=2 * len(nodes))
            rng.end_step(step)

            eps = np.finfo(np.float64).eps
            for k, (name, alpha) in enumerate(nodes):
                pair = np.ascontiguousarray(uniforms[:, 2 * k : 2 * k + 2])
                lps = logit._log_positive_stable_for_df(_State(pair), df, alpha)
                a = np.float64(alpha)
                angle = np.clip(pair[:, 0], eps, 1.0 - eps)
                u = eps + (np.pi - 2.0 * eps) * angle
                yield pd.DataFrame(
                    {
                        "case": case,
                        "step": step,
                        "chooser_id": ids,
                        "node": name,
                        "alpha": bits(np.full(len(ids), a)),
                        "u0": bits(pair[:, 0]),
                        "u1": bits(pair[:, 1]),
                        "sin_alpha_u": bits(np.sin(a * u)),
                        "sin_u": bits(np.sin(u)),
                        "sin_one_minus_alpha_u": bits(np.sin((1.0 - a) * u)),
                        "log_stable": bits(lps),
                        "cr_sin_alpha_u": bits(correctly_rounded_sins(a * u)),
                        "cr_sin_u": bits(correctly_rounded_sins(u)),
                        "cr_sin_one_minus_alpha_u": bits(correctly_rounded_sins((1.0 - a) * u)),
                    }
                )
            print(f"{case} {step}: {len(ids)} choosers, {len(nodes)} nodes")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    output = args.out / "eet_nl_math.csv"
    total = 0
    with TemporaryDirectory(dir=args.out, prefix="eet-") as directory:
        temp = Path(directory) / output.name
        with temp.open("w", encoding="utf-8", newline="") as stream:
            for frame in frames(args.out):
                frame.to_csv(stream, header=total == 0, index=False)
                total += len(frame)
        if not total:
            raise ValueError("No explicit error term draws")
        temp.replace(output)
    print(f"wrote {total} rows to {output}")


if __name__ == "__main__":
    main()
