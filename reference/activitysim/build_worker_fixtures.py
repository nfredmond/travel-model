"""Build isolated worker-step fixtures with the pinned ActivitySim 1.6.0.

Run from the repository root:
  reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_worker_fixtures.py --out fixtures/worker_steps

Real MWCOG transit-pass specs, coefficients, and constants are copied unchanged.
Inputs are synthetic coverage data, not regional defaults or calibration data.
Telecommute status has no upstream example: its config is explicitly test-only.
Filtered, nested-logit, extreme-utility, annotation, and invalid cases are also
test-only configurations. The upstream source tree is never changed.
"""

from __future__ import annotations

import os

# Set before importing numerical libraries; no reference job uses more than 2 threads.
for _name in ("OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS",
              "NUMEXPR_NUM_THREADS", "NUMBA_NUM_THREADS", "VECLIB_MAXIMUM_THREADS"):
    os.environ[_name] = "2"

import argparse
from contextlib import contextmanager
import hashlib
import importlib
import json
from pathlib import Path
import shutil

import activitysim
import numpy as np
import pandas as pd
import yaml
from activitysim.core import logit, simulate, workflow

ROOT = Path(__file__).resolve().parents[2]
UPSTREAM = ROOT / "reference/upstream/activitysim"
MWCOG = UPSTREAM / "activitysim/examples/prototype_mwcog/configs"
STEPS = ("transit_pass_subsidy", "transit_pass_ownership", "telecommute_status")
PIN = "8ca6741c83e44e70fbfe718cb91066dece989805"


def write_yaml(path, value):
    path.write_text(yaml.safe_dump(value, sort_keys=False), encoding="utf-8")


def dump_frame(path, frame):
    frame.to_parquet(path, index=True)


def inputs():
    # Income boundaries of the unchanged MWCOG specification, including gaps.
    incomes = [0, 9000, 9001, 9999, 10000, 24000, 24001, 24999,
               25000, 34000, 35000, 49000, 50000, 249999, 250000, 500000]
    households = pd.DataFrame({"home_zone_id": [11, 29] * 8, "income": incomes},
                              index=pd.Index([901 + i * 13 for i in range(16)], name="household_id"))
    n = 192
    i = np.arange(n)
    persons = pd.DataFrame({
        "household_id": households.index.to_numpy()[i % 16],
        "age": 5 + i % 81,
        "is_worker": (i % 4 < 2),
        "alternate_worker": (i % 3 == 0),
        "pemploy": 1 + i % 4,
        "ptype": 1 + i % 8,
        "trOpRetail": (i % 9).astype(float) * 12.5,
        "PRKCST": (i % 5).astype(float) * 7.0,
        "OPRKCST": (i % 7).astype(float) * 1.5,
        "work_auto_savings": (i % 13).astype(float) * 11.0 - 60.0,
    }, index=pd.Index(2_000_000 + ((i * 73) % n) * 17, name="person_id"))
    zones = pd.Index([29, 11], name="zone_id")
    return {"persons": persons, "households": households,
            "land_use": pd.DataFrame({"coverage_zone": [2, 1]}, index=zones),
            "accessibility": pd.DataFrame({"coverage_access": [0.2, 0.8]}, index=zones)}


def merged(tables):
    # Same left joins as abm/tables/households.py and persons.py; preserve person order.
    return tables["persons"].join(tables["households"], on="household_id").join(
        tables["land_use"], on="home_zone_id").join(tables["accessibility"], on="home_zone_id")


def pre(configs, name, rows):
    pd.DataFrame(rows, columns=["Description", "Target", "Expression"]).to_csv(
        configs / f"{name}.csv", index=False)
    return {"SPEC": name, "DF": "persons"}


def configure(case_dir, seed, variant):
    configs = case_dir / "configs"
    configs.mkdir(parents=True, exist_ok=True)
    (case_dir / "output").mkdir(exist_ok=True)
    (case_dir / "data").mkdir(exist_ok=True)
    for step in STEPS[:2]:
        for suffix in (".yaml", ".csv", "_coeffs.csv"):
            shutil.copyfile(MWCOG / f"{step}{suffix}", configs / f"{step}{suffix}")
    shutil.copyfile(MWCOG / "constants.yaml", configs / "constants.yaml")
    write_yaml(configs / "settings.yaml", {
        "rng_base_seed": seed, "sharrow": False, "chunk_size": 0,
        "use_explicit_error_terms": variant == "eet", "models": list(STEPS),
    })
    write_yaml(configs / "network_los.yaml", {
        "zone_system": 1,
        "skim_time_periods": {"time_window": 1440, "period_minutes": 60,
                              "periods": [0, 24], "labels": ["ALL"]},
    })
    # No telecommute_status specification exists in the pinned examples.
    # Three alternatives deliberately use labels that are not integer choices.
    pd.DataFrame([
        ["constant", "1", "0", "-0.6", "0.3"],
        ["age", "@df.age >= CUT", "0", "0.9", "-0.2"],
        ["subsidy", "transit_pass_subsidy", "0", "0.2", "0.8"],
    ], columns=["Description", "Expression", "office", "42", "remote"]).to_csv(
        configs / "telecommute_status.csv", index=False)
    pd.DataFrame([["unused", 0.0]], columns=["coefficient_name", "value"]).to_csv(
        configs / "telecommute_status_coeffs.csv", index=False)
    tc = {"SPEC": "telecommute_status.csv", "COEFFICIENTS": "telecommute_status_coeffs.csv",
          "LOGIT_TYPE": "MNL", "TELECOMMUTE_ALT": 2, "CONSTANTS": {"CUT": 40}}
    write_yaml(configs / "telecommute_status.yaml", tc)
    if variant == "filtered":
        subsidy = yaml.safe_load((configs / "transit_pass_subsidy.yaml").read_text())
        subsidy["preprocessor"] = [
            pre(configs, "subsidy_pre1", [["make filter", "eligible", "persons.age >= 21"]]),
            pre(configs, "subsidy_pre2", [["refine filter", "eligible", "persons.eligible & persons.alternate_worker"]]),
        ]
        subsidy["CHOOSER_FILTER_COLUMN_NAME"] = "eligible"
        subsidy["annotate_persons"] = pre(configs, "subsidy_annotate", [
            ["subsidy annotation", "subsidy_seen", "persons.transit_pass_subsidy * 3"]])
        write_yaml(configs / "transit_pass_subsidy.yaml", subsidy)
        tc["CHOOSER_FILTER_COLUMN_NAME"] = "alternate_worker"
        tc["preprocessor"] = [
            pre(configs, "tc_pre1", [["capture eligibility", "selected", "persons.alternate_worker"]]),
            pre(configs, "tc_pre2", [["change eligibility after selection", "alternate_worker", "persons.age < 0"]]),
        ]
        tc["annotate_persons"] = pre(configs, "tc_annotate", [
            ["result annotation", "telecommute_seen", "persons.is_telecommuting.astype('int64') * 7"]])
        write_yaml(configs / "telecommute_status.yaml", tc)
    if variant in ("nested", "extreme"):
        for step in STEPS:
            settings = yaml.safe_load((configs / f"{step}.yaml").read_text())
            spec = pd.DataFrame([
                ["constant", "1", "0", "-0.4", "0.6"],
                ["age", "age >= 40", "0.3", "0.2", "-0.5"],
                ["income", "income >= 250000", "0", "1.1", "0.1"],
            ], columns=["Description", "Expression", "zero", "999", "other"])
            if variant == "extreme":
                spec.iloc[0, 2:] = ["-999", "0", "-999"]
            spec.to_csv(configs / f"{step}.csv", index=False)
            if variant == "nested":
                settings["LOGIT_TYPE"] = "NL"
                settings["NESTS"] = {"name": "root", "coefficient": 1.0, "alternatives": [
                    "zero", {"name": "pair", "coefficient": 0.65, "alternatives": ["999", "other"]}]}
            write_yaml(configs / f"{step}.yaml", settings)
    return configs


@contextmanager
def capture_math():
    # Observers call the original functions exactly once, with unchanged inputs.
    capture = {}
    original_eval = simulate.eval_utilities
    original_choices = logit.make_choices

    def eval_observer(state, spec, choosers, *args, **kwargs):
        result = original_eval(state, spec, choosers, *args, **kwargs)
        capture["choosers"] = choosers.copy()
        capture["utilities"] = result.copy()
        return result

    def choice_observer(state, probs, *args, **kwargs):
        result = original_choices(state, probs, *args, **kwargs)
        capture["probabilities"] = probs.copy()
        capture["uniforms"] = result[1].copy()
        return result

    simulate.eval_utilities = eval_observer
    logit.make_choices = choice_observer
    try:
        yield capture
    finally:
        simulate.eval_utilities = original_eval
        logit.make_choices = original_choices


def run_case(out, name, seed, variant):
    case_dir = out / name
    configs = configure(case_dir, seed, variant)
    tables = inputs()
    state = workflow.State.make_default(case_dir)
    # No expression in these cases reads skims. Avoid loading an unrelated LOS
    # network when compute_columns injects its unused skim_dict convenience local.
    state.set("skim_dict", object())
    state.rng().set_base_seed(seed)
    for table_name, table in tables.items():
        state.add_table(table_name, table.copy())
        dump_frame(case_dir / f"input_{table_name}.parquet", table)
    state.rng().add_channel("persons", tables["persons"])
    state.rng().add_channel("households", tables["households"])
    for step in STEPS:
        persons = state.get_dataframe("persons")
        tables["persons"] = persons
        dump_frame(case_dir / f"before_{step}.parquet", persons)
        func = getattr(importlib.import_module(f"activitysim.abm.models.{step}"), step)
        state.rng().begin_step(step)
        with capture_math() as math:
            func(state, persons_merged=merged(tables), persons=persons.copy())
        # Probe offsets inside the SAME step, including excluded persons.
        probe = state.rng().random_for_df(persons, n=2)
        state.rng().end_step(step)
        np.savetxt(case_dir / f"{step}_probe.csv", probe.reshape(-1), fmt="%.17g", header="value", comments="")
        dump_frame(case_dir / f"after_{step}.parquet", state.get_dataframe("persons"))
        for kind, frame in math.items():
            if isinstance(frame, pd.Series):
                frame = frame.to_frame("uniform")
            dump_frame(case_dir / f"{step}_{kind}.parquet", frame)
    return {"seed": seed, "variant": variant, "persons": len(tables["persons"]),
            "steps": list(STEPS), "config_files": sorted(p.name for p in configs.iterdir())}


def negative_cases(out):
    """Record real upstream rejection, not hand-authored expected outcomes."""
    records = []
    for step in STEPS:
        variants = ["unknown", "missing-coefficients", "missing-spec", "mnl-nests", "bad-logit", "empty"]
        if step == "telecommute_status":
            variants += ["missing-filter", "integer-filter", "missing-alt", "null-filter"]
        for variant in variants:
            name = f"{step}-{variant}"
            dest = out / "negative" / name
            configure(dest, 0, "base")
            tables = inputs()
            tables["persons"] = pd.read_parquet(out / "seed0" / f"before_{step}.parquet")
            file = dest / "configs" / f"{step}.yaml"
            settings = yaml.safe_load(file.read_text())
            if variant == "unknown":
                settings["MISSPELLED_SETTING"] = True
            elif variant == "missing-coefficients":
                settings["COEFFICIENTS"] = None
            elif variant == "missing-spec":
                settings["SPEC"] = "absent.csv"
            elif variant == "mnl-nests":
                settings["NESTS"] = {"name": "root", "coefficient": 1, "alternatives": ["a", "b"]}
            elif variant == "bad-logit":
                settings["LOGIT_TYPE"] = "BAD"
            elif variant == "empty":
                tables["persons"] = tables["persons"].iloc[:0]
            elif variant == "missing-filter":
                settings["CHOOSER_FILTER_COLUMN_NAME"] = "missing_column"
            elif variant == "integer-filter":
                settings["CHOOSER_FILTER_COLUMN_NAME"] = "age"
            elif variant == "missing-alt":
                settings.pop("TELECOMMUTE_ALT")
            elif variant == "null-filter":
                settings["CHOOSER_FILTER_COLUMN_NAME"] = None
            write_yaml(file, settings)
            state = workflow.State.make_default(dest)
            state.set("skim_dict", object())
            state.rng().set_base_seed(0)
            for table_name, table in tables.items():
                state.add_table(table_name, table.copy())
                dump_frame(dest / f"input_{table_name}.parquet", table)
            state.rng().add_channel("persons", tables["persons"])
            state.rng().begin_step(step)
            func = getattr(importlib.import_module(f"activitysim.abm.models.{step}"), step)
            try:
                func(state, persons_merged=merged(tables), persons=tables["persons"].copy())
            except Exception as error:
                records.append({"name": name, "step": step, "exception": type(error).__name__, "message": str(error)})
            else:
                raise AssertionError(f"negative control unexpectedly survived: {name}")
            finally:
                state.rng().end_step(step)
    return records


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures/worker_steps")
    args = parser.parse_args()
    # Verify version, import location, and local pin without invoking Git.
    assert activitysim.__version__ == "1.6.0", activitysim.__version__
    assert Path(activitysim.__file__).resolve().is_relative_to(UPSTREAM.resolve())
    git_dir = UPSTREAM / ".git"
    head = (git_dir / "HEAD").read_text().strip()
    if head.startswith("ref: "):
        ref = head[5:]
        ref_file = git_dir / ref
        if ref_file.exists():
            head = ref_file.read_text().strip()
        else:
            refs = [line.split() for line in (git_dir / "packed-refs").read_text().splitlines()
                    if line and not line.startswith(("#", "^"))]
            head = dict((ref_name, sha) for sha, ref_name in refs)[ref]
    assert head == PIN, (head, PIN)
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    manifest = {"source": "ActivitySim 1.6.0", "commit": PIN, "cases": {},
                "scope": "Synthetic inputs; unchanged MWCOG transit specs in base/eet/filtered cases; test-only telecommute and edge configs"}
    for name, seed, variant in (("seed0", 0, "base"), ("seed1", 1, "base"),
                                ("filtered0", 0, "filtered"), ("filtered1", 1, "filtered"),
                                ("nested0", 0, "nested"), ("nested1", 1, "nested"),
                                ("extreme0", 0, "extreme"), ("eet0", 0, "eet"), ("eet1", 1, "eet")):
        manifest["cases"][name] = run_case(out, name, seed, variant)
        print(f"{name}: three upstream steps completed", flush=True)
    manifest["negative_cases"] = negative_cases(out)
    print(f"{len(manifest['negative_cases'])} invalid cases rejected upstream", flush=True)
    # Dedicated manifest only. Never merge into prototype_mtc.
    manifest["sha256"] = {str(p.relative_to(out)).replace('\\', '/'): hashlib.sha256(p.read_bytes()).hexdigest()
                          for p in sorted(out.rglob("*")) if p.is_file() and p.name != "manifest.json"
                          and "output" not in p.relative_to(out).parts}
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {out}")


if __name__ == "__main__":
    main()
