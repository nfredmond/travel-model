"""Setup-only same-input oracle for ActivitySim 1.6.0's combined joint step.

  reference/upstream/activitysim/.venv/Scripts/python.exe reference/activitysim/build_joint_combined_fixtures.py --out fixtures/joint_combined

Runs the actual pinned step, expansion helper, interaction utilities and RNG.
Inputs and edge specifications are synthetic coverage data, not regional defaults.
The source joint-tour test alternative codes and alternative preprocessor are
also exercised without changes. Never writes upstream or prototype_mtc fixtures.
"""
from __future__ import annotations

import os
for name in ("OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS",
             "NUMEXPR_NUM_THREADS", "NUMBA_NUM_THREADS"):
    os.environ[name] = "2"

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
from activitysim.core import expressions, logit, workflow

ROOT = Path(__file__).resolve().parents[2]
UPSTREAM = ROOT / "reference/upstream/activitysim"
SOURCE_CONFIG = UPSTREAM / "test/joint_tours/configs"
PIN = "8ca6741c83e44e70fbfe718cb91066dece989805"
STEP = "joint_tour_frequency_composition"
MODULE = importlib.import_module(f"activitysim.abm.models.{STEP}")
INTERACTION = importlib.import_module("activitysim.core.interaction_simulate")


def write_yaml(path, data):
    path.write_text(yaml.safe_dump(data, sort_keys=False), encoding="utf-8")


def pre(configs, name, alias, rows):
    pd.DataFrame(rows, columns=["Description", "Target", "Expression"]).to_csv(configs / f"{name}.csv", index=False)
    return {"SPEC": name, "DF": alias}


def inputs(variant):
    n = 48
    i = np.arange(n)
    hh = pd.Index(900 + ((i * 17) % n) * 31, name="household_id")
    households = pd.DataFrame({
        "home_zone_id": 11 + i % 2 * 18,
        "participates_in_jtf_model": i % 7 != 0,
        "income": (i % 8) * 25000,
        "preferred": i % 7,
    }, index=hh)
    # Two adults and two children per household, shuffled source person IDs.
    hrow = np.repeat(i, 4)
    pnum = np.tile([3, 1, 4, 2], n)
    persons = pd.DataFrame({
        "household_id": hh.to_numpy()[hrow], "PNUM": pnum,
        "home_zone_id": households.home_zone_id.to_numpy()[hrow],
        "adult": pnum < 3, "person_is_preschool": False, "cdap_activity": "N",
    }, index=pd.Index(50000 + hrow * 19 + pnum * 2, name="person_id"))
    # Nonidentical windows distinguish household and person ordering mistakes.
    windows = pd.DataFrame(np.zeros((len(persons), 10), dtype=np.int8), index=persons.index, columns=[str(k) for k in range(10)])
    windows.iloc[::3, 3:5] = 7
    if variant == "no-pnum":
        persons = persons.drop(columns="PNUM")
    if variant == "empty":
        households["participates_in_jtf_model"] = False
    if variant == "no-point":
        persons["PNUM"] = 2
    zones = pd.Index([29, 11], name="zone_id")
    tables = {"households": households, "persons": persons,
              "land_use": pd.DataFrame({"zone_marker": [7, 3]}, index=zones),
              "accessibility": pd.DataFrame({"access_marker": [0.7, 0.3]}, index=zones),
              "person_windows": windows}
    # A pre-existing mandatory tour checks concat schema/dtypes and preservation.
    tours = pd.DataFrame({
        "person_id": [int(persons.index[0])], "household_id": [int(hh[0])],
        "tour_type": pd.Categorical(["work"], categories=["work", "school"]),
        "tour_category": pd.Categorical(["mandatory"], categories=["mandatory", "joint", "non_mandatory", "atwork"]),
        "number_of_participants": np.array([1], dtype=np.int8),
        "origin": [11], "existing_marker": [123.5],
    }, index=pd.Index([70000001], name="tour_id"))
    if variant != "fresh":
        tables["tours"] = tours
    return tables


def configure(dest, seed, variant):
    configs = dest / "configs"
    configs.mkdir(parents=True, exist_ok=True)
    (dest / "data").mkdir(exist_ok=True)
    (dest / "output").mkdir(exist_ok=True)
    write_yaml(configs / "settings.yaml", {"rng_base_seed": seed, "models": [STEP], "sharrow": False, "chunk_size": 0,
                                          "use_explicit_error_terms": variant == "eet"})
    write_yaml(configs / "network_los.yaml", {"zone_system": 1, "skim_time_periods": {
        "time_window": 1440, "period_minutes": 60, "periods": [0, 24], "labels": ["ALL"]}})
    # Canonical IDs read these settings even when running just the combined step.
    for step in ("mandatory_tour_frequency", "non_mandatory_tour_frequency", "atwork_subtour_frequency", "joint_tour_frequency"):
        write_yaml(configs / f"{step}.yaml", {})
    pd.DataFrame({"start": [1, 2, 4], "end": [3, 5, 8]}).to_csv(configs / "tour_departure_and_duration_alternatives.csv", index=False)
    source = yaml.safe_load((SOURCE_CONFIG / f"{STEP}.yaml").read_text())
    settings = {"LOGIT_TYPE": "MNL", "SPEC": f"{STEP}.csv", "COEFFICIENTS": "coefficients.csv",
                "ALTS_TABLE_STRUCTURE": source["ALTS_TABLE_STRUCTURE"], "CONSTANTS": {"SCALE": 0.00001}}
    # Independent utility specification covers chooser/alt preprocessing and
    # interactions. Coefficients are cast by the real upstream evaluator.
    rows = [["count", "num_joint_tours", "count"],
            ["income", "prepared_income * shopping", "income"],
            ["overlap", "log_time_window_overlap_adult * (party1 == 1)", "overlap"],
            ["float alt", "alt_float", "float"],
            ["preference", "preferred_chooser == preferred", "preference"]]
    pd.DataFrame(rows, columns=["Description", "Expression", "coefficient"]).to_csv(configs / f"{STEP}.csv", index=False)
    pd.DataFrame([["count", -0.712345678], ["income", 0.123456789], ["overlap", 0.1],
                  ["float", 0.345678901], ["preference", 3.2]], columns=["coefficient_name", "value"]).to_csv(configs / "coefficients.csv", index=False)
    shutil.copyfile(SOURCE_CONFIG / "joint_tour_frequency_composition_annotate_households_preprocessor.csv", configs / "overlap.csv")
    settings["preprocessor"] = [
        {"SPEC": "overlap", "DF": "households", "TABLES": ["persons"]},
        pre(configs, "household_pre", "households", [["scaled income", "prepared_income", "households.income * SCALE"]])]
    shutil.copyfile(SOURCE_CONFIG / "joint_tour_frequency_composition_annotate_alt_preprocessor.csv", configs / "alt_pre.csv")
    settings["ALTS_PREPROCESSOR"] = [
        {"SPEC": "alt_pre", "DF": "alt_tdd"},
        pre(configs, "alt_more", "alt_tdd", [["float", "alt_float", "alt_tdd.num_joint_tours * 0.125"]])]
    if variant == "source-alts":
        alts = pd.read_csv(SOURCE_CONFIG / f"{STEP}_alternatives.csv", comment="#")
        alts["preferred"] = np.arange(len(alts)) % 7
    else:
        alts = pd.DataFrame([
            [17, 5, 5, 1, 3], [0, 0, 0, 0, 0], [93, 6, 7, 2, 3],
            [4, 8, 0, 1, 0], [301, 9, 0, 2, 0], [12, 7, 8, 3, 2], [640, 5, 0, 3, 0],
        ], columns=["alt", "purpose1", "purpose2", "party1", "party2"])
        alts["preferred"] = np.arange(len(alts))
    if variant == "wide":
        alts["alt"] = alts["alt"] + 2**34
    elif variant == "signed":
        alts["alt"] = alts["alt"] - 400
    elif variant in ("i8", "none"):
        alts["alt"] = np.arange(len(alts))
    elif variant == "unmapped":
        alts.loc[0, "purpose2"] = 999
        alts.loc[2, "party1"] = 999
    if variant in ("none", "underflow"):
        # A deterministic no-tour choice or all mass on the double-shopping alt.
        pd.DataFrame([["only", "@np.where(df.preferred == ONLY, 0, -999)", "1"]], columns=["Description", "Expression", "coefficient"]).to_csv(configs / f"{STEP}.csv", index=False)
        settings["CONSTANTS"]["ONLY"] = 1 if variant == "none" else 0
    if variant == "annotate":
        for table, expression in (("households", "households.joint_tour_frequency_composition * 2"),
                                  ("persons", "persons.PNUM * 11"), ("tours", "tours.number_of_participants * 7")):
            settings[f"annotate_{table}"] = pre(configs, f"annotate_{table}", table, [["observed", "combined_seen", expression]])
    alts.to_csv(configs / f"{STEP}_alternatives.csv", index=False)
    write_yaml(configs / f"{STEP}.yaml", settings)
    # Test-only participation model, exercised after the real combined result.
    write_yaml(configs / "joint_tour_participation.yaml", {"SPEC": "participation.csv", "COEFFICIENTS": "coefficients.csv", "LOGIT_TYPE": "MNL"})
    pd.DataFrame([["join", "@df.adult * 0 + 1", "0", "-999"]], columns=["Description", "Expression", "participate", "stay"]).to_csv(configs / "participation.csv", index=False)
    return settings


def make_state(dest, tables, seed):
    state = workflow.State.make_default(dest)
    state.set("skim_dict", object())
    state.rng().set_base_seed(seed)
    for name, table in tables.items():
        state.add_table(name, table.copy())
        table.to_parquet(dest / f"input_{name}.parquet", index=True)
    for name in ("households", "persons", "tours"):
        if name in tables:
            state.rng().add_channel(name, tables[name])
    return state


def merged(tables):
    return tables["households"].join(tables["land_use"], on="home_zone_id").join(tables["accessibility"], on="home_zone_id")


@contextmanager
def observe():
    captured = {}
    original_eval = INTERACTION.eval_interaction_utilities
    original_probs = logit.utils_to_probs
    original_choices = logit.make_choices
    original_annotate = expressions.annotate_preprocessors

    def evaluate(*args, **kwargs):
        result = original_eval(*args, **kwargs)
        captured["utilities"] = result[0].to_numpy().reshape(-1).copy()
        return result

    def probabilities(*args, **kwargs):
        result = original_probs(*args, **kwargs)
        captured["probabilities"] = result.to_numpy().reshape(-1).copy()
        return result

    def choose(*args, **kwargs):
        result = original_choices(*args, **kwargs)
        captured["uniforms"] = result[1].to_numpy().reshape(-1).copy()
        return result

    def annotate(*args, **kwargs):
        result = original_annotate(*args, **kwargs)
        key = "alternatives" if kwargs.get("preprocessor_setting_name") == "ALTS_PREPROCESSOR" else "choosers"
        captured[key] = kwargs["df"].copy()
        return result

    INTERACTION.eval_interaction_utilities = evaluate
    logit.utils_to_probs = probabilities
    logit.make_choices = choose
    expressions.annotate_preprocessors = annotate
    try:
        yield captured
    finally:
        INTERACTION.eval_interaction_utilities = original_eval
        logit.utils_to_probs = original_probs
        logit.make_choices = original_choices
        expressions.annotate_preprocessors = original_annotate


def run_case(out, name, seed, variant):
    dest = out / name
    configure(dest, seed, variant)
    tables = inputs(variant)
    state = make_state(dest, tables, seed)
    state.rng().begin_step(STEP)
    with observe() as captured:
        MODULE.joint_tour_frequency_composition(state, households_merged=merged(tables), persons=tables["persons"].copy())
    for key, value in captured.items():
        if isinstance(value, pd.DataFrame):
            value.to_parquet(dest / f"{key}.parquet", index=True)
        else:
            pd.DataFrame({"value": value}).to_parquet(dest / f"{key}.parquet", index=False)
    for table in ("households", "tours", "persons", "person_windows"):
        state.get_dataframe(table).to_parquet(dest / f"after_{table}.parquet", index=True)
    for channel in ("households", "tours"):
        frame = state.get_dataframe(channel)
        pd.DataFrame({"value": state.rng().random_for_df(frame, n=2).reshape(-1)}).to_parquet(dest / f"probe_{channel}.parquet", index=False)
    state.rng().end_step(STEP)
    bridge = variant not in ("no-pnum", "unmapped")
    if bridge:
        part = importlib.import_module("activitysim.abm.models.joint_tour_participation")
        h = state.get_dataframe("households")
        person_frame = state.get_dataframe("persons")
        pm = person_frame.join(h.drop(columns=person_frame.columns.intersection(h.columns)), on="household_id")
        state.rng().begin_step("joint_tour_participation")
        part.joint_tour_participation(state, tours=state.get_dataframe("tours").copy(), persons_merged=pm)
        state.rng().end_step("joint_tour_participation")
        for table in ("tours", "joint_tour_participants"):
            state.get_dataframe(table).to_parquet(dest / f"bridge_{table}.parquet", index=True)
    return {"seed": seed, "variant": variant, "inputs": list(tables), "bridge": bridge,
            "joint_tours": int((state.get_dataframe("tours").tour_category == "joint").sum())}


def negative(out, variant):
    dest = out / "negative" / variant
    settings = configure(dest, 0, "base")
    tables = inputs(variant)
    if variant == "unknown": settings["MISSPELLED"] = True
    elif variant == "missing-spec": settings["SPEC"] = "absent.csv"
    elif variant == "missing-coefficients": settings["COEFFICIENTS"] = None
    elif variant == "missing-purpose": settings["ALTS_TABLE_STRUCTURE"]["PURPOSE"]["COLUMNS"] = ["missing"]
    elif variant == "bad-logit": settings["LOGIT_TYPE"] = "BAD"
    elif variant == "duplicate-alts":
        file = dest / "configs" / f"{STEP}_alternatives.csv"
        frame = pd.read_csv(file)
        frame.loc[1, "alt"] = frame.loc[0, "alt"]
        frame.to_csv(file, index=False)
    elif variant == "source-spec":
        # Preserve the upstream test specification exactly. Report its real
        # syntax failure rather than silently fixing the repeated '@' tokens.
        for suffix in (".csv", "_coeffs.csv"):
            shutil.copyfile(SOURCE_CONFIG / f"{STEP}{suffix}", dest / "configs" / f"{STEP}{suffix}")
        settings["COEFFICIENTS"] = f"{STEP}_coeffs.csv"
        import re
        source_text = (SOURCE_CONFIG / f"{STEP}.csv").read_text()
        for col in sorted(set(re.findall(r"\b(?:num_travel_active_\w+|\w+_accessibility|autos|num_workers|auto_ownership)\b", source_text))):
            tables["households"][col] = 2
    write_yaml(dest / "configs" / f"{STEP}.yaml", settings)
    state = make_state(dest, tables, 0)
    state.rng().begin_step(STEP)
    try:
        MODULE.joint_tour_frequency_composition(state, households_merged=merged(tables), persons=tables["persons"].copy())
    except Exception as error:
        result = {"name": variant, "exception": type(error).__name__, "message": str(error), "inputs": list(tables)}
    else:
        raise AssertionError(f"upstream unexpectedly accepted {variant}")
    finally:
        state.rng().end_step(STEP)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures/joint_combined")
    args = parser.parse_args()
    assert activitysim.__version__ == "1.6.0"
    assert Path(activitysim.__file__).resolve().is_relative_to(UPSTREAM.resolve())
    # Read-only pin verification, including packed references.
    git = UPSTREAM / ".git"
    head = (git / "HEAD").read_text().strip()
    if head.startswith("ref: "):
        ref = head[5:]
        if (git / ref).exists(): head = (git / ref).read_text().strip()
        else:
            refs = [s.split() for s in (git / "packed-refs").read_text().splitlines() if s and not s.startswith(("#", "^"))]
            head = {r: sha for sha, r in refs}[ref]
    assert head == PIN, (head, PIN)
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    manifest = {"source": "ActivitySim 1.6.0", "commit": PIN,
                "scope": "Synthetic coverage population and utility specifications; source test alternatives/preprocessors; no calibration claim", "cases": {}}
    variants = ["base", "source-alts", "fresh", "no-pnum", "wide", "signed", "i8", "none", "underflow", "unmapped", "annotate", "eet"]
    for variant in variants:
        for seed in (0, 1):
            name = f"{variant}{seed}"
            manifest["cases"][name] = run_case(out, name, seed, variant)
            print(f"{name}: complete", flush=True)
    manifest["negative_cases"] = [negative(out, name) for name in (
        "unknown", "missing-spec", "missing-coefficients", "missing-purpose", "bad-logit", "duplicate-alts", "empty", "no-point", "source-spec")]
    manifest["sha256"] = {p.relative_to(out).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
                          for p in sorted(out.rglob("*")) if p.is_file() and p.name != "manifest.json" and "output" not in p.relative_to(out).parts}
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"{len(manifest['cases'])} cases and {len(manifest['negative_cases'])} upstream rejections written to {out}")


if __name__ == "__main__":
    main()
