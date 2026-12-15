"""Actual pinned ActivitySim 1.6.0 input-tour and probabilistic workflow fixtures.

Run with reference/upstream/activitysim/.venv/Scripts/python.exe and --out.
Only the requested output directory is written. Synthetic probabilities are
explicitly labeled: the pinned examples publish no tour scheduling probability
configuration. The joint_tours initialization annotation is copied unchanged.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import hashlib
import importlib
import json
import logging
from pathlib import Path
import shutil
import subprocess
import traceback
from types import SimpleNamespace

import activitysim
import numpy as np
import pandas as pd
import yaml
from activitysim.core import logit, workflow
from activitysim.core.skim_dictionary import SkimDict

PIN = "8ca6741c83e44e70fbfe718cb91066dece989805"
INITIALIZE = importlib.import_module("activitysim.abm.models.initialize_tours")
SCHEDULE = importlib.import_module("activitysim.abm.models.tour_scheduling_probabilistic")


def write_json(path, value):
    def encode(v):
        if isinstance(v, float):
            return repr(v)
        if isinstance(v, dict):
            return {k: encode(x) for k, x in v.items()}
        if isinstance(v, (list, tuple)):
            return [encode(x) for x in v]
        return v
    path.write_text(json.dumps(encode(value), indent=2, allow_nan=False) + "\n", encoding="utf-8")


def table(df):
    columns = []
    for c in df:
        column = {"name": c, "dtype": str(df[c].dtype),
                  "values": [None if pd.isna(v) else v for v in df[c].tolist()]}
        if isinstance(df[c].dtype, pd.CategoricalDtype):
            column.update(categories=df[c].cat.categories.tolist(), codes=df[c].cat.codes.tolist(), ordered=df[c].cat.ordered)
        columns.append(column)
    return {"index_name": df.index.name or "", "ids": df.index.tolist(), "columns": columns}


def write_yaml(path, value):
    path.write_text(yaml.safe_dump(value, sort_keys=False), encoding="utf-8")


def frames():
    # Deliberately interleave categories and repeat person/type groups.
    tours = pd.DataFrame({"person_id": [51, 17, 51, 17, 51, 33, 33, 17],
        "household_id": [9, 4, 9, 4, 9, 7, 7, 4],
        "tour_category": ["non_mandatory", "mandatory", "mandatory", "non_mandatory",
                          "mandatory", "non_mandatory", "mandatory", "non_mandatory"],
        "tour_type": ["shopping", "work", "work", "shopping", "work", "eatout", "school", "shopping"],
        "purpose_id": [2, 1, 1, 2, 1, 3, 1, 2], "origin": 11, "destination": 11,
        "sentinel": [3, 8, 2, 9, 4, 5, 1, 6]},
        index=pd.Index([901, 127, 811, 33, 701, 222, 555, 77], name="tour_id"))
    persons = pd.DataFrame({"household_id": [4, 7, 9]}, index=pd.Index([17, 33, 51], name="person_id"))
    households = pd.DataFrame({"home_zone_id": 11}, index=pd.Index([4, 7, 9], name="household_id"))
    return tours, persons, households


@contextmanager
def capture():
    original = logit.make_choices
    batches = []
    def observed(state, probs, *args, **kwargs):
        batch = {"ids": probs.index.tolist(), "probabilities": probs.to_numpy().reshape(-1).tolist()}
        batches.append(batch)
        choices, rands = original(state, probs, *args, **kwargs)
        batch.update(choices=choices.tolist(), uniforms=rands.tolist())
        return choices, rands
    logit.make_choices = observed
    try:
        yield batches
    finally:
        logit.make_choices = original


def case(out, upstream, name, step, seed, variant):
    folder = out / name
    for sub in ["configs", "data", "output"]:
        (folder / sub).mkdir(parents=True, exist_ok=True)
    cfg = folder / "configs"
    tours, persons, households = frames()
    if variant == "reverse":
        tours = tours.iloc[::-1]
    if variant == "sorted":
        tours = tours.sort_index()
    if variant == "subset":
        tours = tours.iloc[[0, 2, 5, 6]]
    if variant == "large_ids":
        tours.index = pd.Index(tours.index + 10**9, name="tour_id")
        tours.person_id += 10**7
        persons.index += 10**7
    settings = {"rng_base_seed": seed, "sharrow": False, "models": [], "chunk_size": 0,
                "chunk_training_mode": "disabled", "households_sample_size": 0,
                "skip_failed_choices": variant == "skip_failed", "use_explicit_error_terms": variant == "eet"}
    if step == "initialize_tours":
        init = {"annotate_tours": {"SPEC": "keep_input", "DF": "tours"}}
        (cfg / "keep_input.csv").write_text("Description,Target,Expression\n,sentinel,df.sentinel\n", encoding="utf-8")
        if variant == "missing_annotation":
            init.pop("annotate_tours")
        if variant in ["skip", "skip_joint", "skip_duplicate", "skip_unnamed"]:
            init["skip_patch_tour_ids"] = True
        if variant in ["unnamed", "skip_unnamed"]:
            tours = tours.reset_index(drop=True)
        if variant in ["sample", "sample_empty"]:
            settings["households_sample_size"] = 2
            persons = persons.iloc[:0] if variant == "sample_empty" else persons.iloc[:2]
        if variant == "bad_person":
            tours.loc[901, "person_id"] = 999
        if variant in ["joint", "skip_joint", "atwork"]:
            tours.loc[901, "tour_category"] = "atwork" if variant == "atwork" else "joint"
        if variant == "unknown_type":
            tours.loc[901, "tour_type"] = "invalid_purpose"
        if variant == "too_many":
            tours["person_id"] = 17
            tours["tour_type"] = "work"
            tours["tour_category"] = "mandatory"
        if variant == "missing_type":
            tours = tours.drop(columns="tour_type")
        if variant == "legacy_collision":
            tours["legacy_index"] = 0
        if variant == "skip_duplicate":
            tours.index = pd.Index([901] * len(tours), name="tour_id")
        if variant in ["parent", "parent_float", "parent_duplicate", "parent_null"]:
            tours["parent_tour_num"] = 1
            if variant == "parent_float":
                tours["parent_tour_num"] = 1.5
            if variant == "parent_duplicate":
                tours.loc[701, "parent_tour_num"] = 2
            if variant == "parent_null":
                tours["parent_tour_num"] = tours.parent_tour_num.astype(float)
                tours.loc[701, "parent_tour_num"] = np.nan
        if variant == "published":
            published = upstream / "test/joint_tours/configs"
            for file in ["initialize_tours.yaml", "annotate_tours.csv"]:
                shutil.copyfile(published / file, cfg / file)
            tours["tour_category"] = tours.tour_category.str.upper()
            tours["tour_purpose"] = tours.pop("tour_type").str.upper()
            tours["orig_mgra"] = tours.pop("origin")
            tours["dest_mgra"] = tours.pop("destination")
        elif variant == "annotate_before_patch":
            tours = tours.drop(columns="tour_category")
            init["annotate_tours"] = {"SPEC": "annotate_input", "DF": "tours", "TABLES": ["persons"]}
            pd.DataFrame([["", "person_copy", "reindex(persons.household_id, df.person_id)"],
                          ["", "tour_category", "'non_mandatory'"]],
                         columns=["Description", "Target", "Expression"]).to_csv(cfg / "annotate_input.csv", index=False)
        elif variant == "unknown_setting":
            init["not_a_field"] = "ignored by pinned pydantic"
        elif variant == "null_skip":
            init["skip_patch_tour_ids"] = None
        elif variant == "bad_annotation":
            init["annotate_tours"] = {"SPEC": "missing_spec", "DF": "tours"}
        if variant != "published" and variant != "missing_settings":
            write_yaml(cfg / "initialize_tours.yaml", init)
        entry = {"tablename": "tours", "filename": "tours.csv"}
        if tours.index.name is None:
            entry["index_col"] = None
        settings["input_table_list"] = [entry]
        tours.to_csv(folder / "data/tours.csv", index=tours.index.name is not None)
    else:
        sched = {"PROBS_JOIN_COLS": ["purpose_id"]}
        probs = pd.DataFrame({"purpose_id": [1, 2, 3], "5_9": [.2, .7, .1],
                              "11_14": [.3, .2, .3], "20_23": [.5, .1, .6]})
        if variant == "multi_join":
            probs["origin"] = 11
            sched["PROBS_JOIN_COLS"] = ["purpose_id", "origin"]
        if variant == "null_key":
            tours.purpose_id = tours.purpose_id.astype(float)
            tours.loc[901, "purpose_id"] = np.nan
            probs.purpose_id = probs.purpose_id.astype(float)
            probs.loc[1, "purpose_id"] = np.nan
            tours.loc[tours.purpose_id == 2, "purpose_id"] = np.nan
        if variant == "float_key":
            tours.purpose_id = tours.purpose_id.astype(float) + .5
            probs.purpose_id = probs.purpose_id.astype(float) + .5
        if variant == "negative_duration":
            probs = probs.rename(columns={"5_9": "9_5"})
        if variant == "extra_label_part":
            probs = probs.rename(columns={"5_9": "5_9_extra"})
        if variant in ["base_shift", "base_oob"]:
            sched["depart_alt_base"] = 1 if variant == "base_shift" else 4
            if variant == "base_shift":
                probs["20_23"] = 0.
                probs["11_14"] = 1. - probs["5_9"]
        if variant in ["earliest_latest", "window_reject"]:
            tours["earliest"] = 0 if variant == "earliest_latest" else 10
            tours["latest"] = 2 if variant == "earliest_latest" else 20
        if variant == "one_window_only":
            tours["earliest"] = 100
        if variant == "missing_lookup":
            probs = probs.iloc[:2]
        if variant == "zero":
            probs.iloc[:, 1:] = 0.
        if variant == "subunit":
            probs.iloc[:, 1:] *= .01
        if variant in ["superunit", "skip_failed"]:
            probs.iloc[:, 1:] *= 2.
        if variant == "nan_probability":
            probs.loc[0, "5_9"] = np.nan
        if variant == "negative_probability":
            probs["5_9"] = -.2
            probs["11_14"] = .7
            probs["20_23"] = .5
        if variant == "duplicate_lookup":
            probs = pd.concat([probs, probs.iloc[:1]])
        if variant == "unused_duplicate_lookup":
            extra = probs.iloc[:1].copy(); extra.purpose_id = 99
            probs = pd.concat([probs, extra, extra])
        if variant == "missing_join":
            sched["PROBS_JOIN_COLS"] = ["missing"]
        if variant == "null_join":
            sched.pop("PROBS_JOIN_COLS")
        if variant == "empty_join":
            sched["PROBS_JOIN_COLS"] = []
        if variant == "null_base":
            sched["depart_alt_base"] = None
        if variant == "null_spec":
            sched["PROBS_SPEC"] = None
        if variant == "bad_label":
            probs = probs.rename(columns={"5_9": "bad"})
            probs["bad"] = 1.; probs["11_14"] = 0.; probs["20_23"] = 0.
        if variant == "empty":
            tours = tours.iloc[:0]
        if variant == "annotations_ignored":
            sched["annotate_tours"] = {"SPEC": "missing_annotation", "DF": "tours"}
            sched["SCHEDULING_MODE"] = "relative"
        if variant == "stop_duration_ignored":
            sched["SCHEDULING_MODE"] = "stop_duration"
        if variant == "custom_file":
            sched["PROBS_SPEC"] = "custom_probs.csv"
        if variant != "missing_settings":
            write_yaml(cfg / "tour_scheduling_probabilistic.yaml", sched)
        if variant != "missing_probs":
            probs.to_csv(cfg / (sched.get("PROBS_SPEC") or "tour_scheduling_probs.csv"), index=False)
    write_yaml(cfg / "settings.yaml", settings)
    write_yaml(cfg / "network_los.yaml", {"zone_system": 1, "skim_time_periods": {
        "time_window": 1440, "period_minutes": 30, "periods": [0, 48], "labels": ["MD"]}})
    # Use published MTC frequency configurations to define canonical labels.
    mtc = upstream / "activitysim/examples/prototype_mtc/configs"
    for base in ["mandatory_tour_frequency", "non_mandatory_tour_frequency", "joint_tour_frequency", "atwork_subtour_frequency"]:
        for path in mtc.glob(base + "*"):
            if path.is_file():
                shutil.copyfile(path, cfg / path.name)
    state = workflow.State.make_default(folder)
    state.rng().set_base_seed(seed)
    info = SimpleNamespace(omx_shape=(1, 1), dtype_name="float32", offset_map=np.array([11]), block_offsets={"DIST": 0})
    state.set("skim_dict", SkimDict(state, "taz", info, np.zeros((1, 1, 1), dtype=np.float32)))
    state.add_table("persons", persons.copy())
    state.add_table("households", households.copy())
    state.add_table("land_use", pd.DataFrame({"value": [1]}, index=pd.Index([11], name="zone_id")))
    if step != "initialize_tours":
        if variant == "canonical_ids":
            tours = INITIALIZE.patch_tour_ids(state, tours.copy())
        state.add_table("tours", tours.copy())
        state.rng().add_channel("tours", tours)
    result = {"name": name, "step": step, "seed": seed, "variant": variant,
              "inputs": {"tours": table(tours), "persons": table(persons), "households": table(households)}}
    if step == "initialize_tours" and variant in {
        "base", "reverse", "sorted", "large_ids", "unnamed", "parent", "parent_float",
        "joint", "atwork", "unknown_type", "too_many", "legacy_collision", "parent_duplicate", "parent_null"
    }:
        try:
            result["patch_only"] = {"status": "ok", "output": table(INITIALIZE.patch_tour_ids(state, tours.copy()))}
        except Exception as exc:
            result["patch_only"] = {"status": "error", "error_type": type(exc).__name__, "error": str(exc)}
    state.rng().begin_step(step)
    if variant in ["predraw", "partial_predraw"]:
        draw_frame = tours.iloc[::-1] if variant == "predraw" else tours.iloc[::2]
        result["predraw_ids"] = draw_frame.index.tolist()
        result["predraw_n"] = 3 if variant == "predraw" else 2
        result["predraw"] = state.rng().random_for_df(draw_frame, n=result["predraw_n"]).reshape(-1).tolist()
    batches = []
    try:
        with capture() as batches:
            if step == "initialize_tours":
                INITIALIZE.initialize_tours(state, households, persons)
            else:
                SCHEDULE.tour_scheduling_probabilistic(state, tours.copy())
        result["status"] = "ok"
    except Exception as exc:
        result.update(status="error", error_type=type(exc).__name__, error=str(exc), traceback=traceback.format_exc())
    result["batches"] = batches
    skipped = state.get("skipped_household_ids", {})
    result["skipped_households"] = sorted({int(hh) for values in skipped.values() for hh in values})
    if state.is_table("tours"):
        result["output"] = table(state.get_dataframe("tours"))
    try:
        probe = state.get_dataframe("tours")
        result["probe_ids"] = probe.index.unique().tolist()
        probe = probe.loc[~probe.index.duplicated()]
        result["offsets_before_probe"] = state.rng().channels["tours"].row_states.loc[probe.index, "offset"].astype(int).tolist()
        result["probe"] = state.rng().random_for_df(probe, n=2).reshape(-1).tolist()
    except Exception as exc:
        result["probe_error"] = type(exc).__name__
    write_json(folder / "expected.json", result)
    return {"name": name, "step": step, "status": result["status"], "error_type": result.get("error_type")}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--repo-root", type=Path)
    args = parser.parse_args()
    root = args.repo_root or next(p for p in Path(__file__).resolve().parents if (p / "reference/upstream/activitysim").is_dir())
    upstream = root / "reference/upstream/activitysim"
    pin = subprocess.check_output(["git", "-C", str(upstream), "rev-parse", "HEAD"], text=True).strip()
    assert pin == PIN and activitysim.__version__ == "1.6.0", (pin, activitysim.__version__)
    assert Path(activitysim.__file__).resolve().is_relative_to(upstream.resolve())
    subprocess.run(["git", "-C", str(upstream), "diff", "--quiet", "HEAD"], check=True)
    logging.disable(logging.CRITICAL)
    initial = ["base", "reverse", "sorted", "large_ids", "skip", "skip_joint", "unnamed", "sample", "sample_empty", "published",
               "annotate_before_patch", "parent", "parent_float", "unknown_setting", "bad_person", "joint", "atwork", "unknown_type", "too_many", "missing_type",
               "legacy_collision", "skip_duplicate", "skip_unnamed", "parent_duplicate", "parent_null", "null_skip", "bad_annotation", "missing_settings", "missing_annotation"]
    scheduling = ["base", "reverse", "sorted", "subset", "large_ids", "canonical_ids", "predraw", "partial_predraw", "eet", "multi_join", "float_key", "null_key", "negative_duration", "extra_label_part",
                  "base_shift", "base_oob", "earliest_latest", "window_reject", "one_window_only", "missing_lookup", "zero", "subunit", "superunit",
                  "skip_failed", "nan_probability", "negative_probability", "duplicate_lookup", "unused_duplicate_lookup", "missing_join", "null_join",
                  "bad_label", "empty", "annotations_ignored", "stop_duration_ignored", "custom_file", "missing_settings", "missing_probs", "empty_join", "null_base", "null_spec"]
    cases = []
    for step, variants in [("initialize_tours", initial), ("tour_scheduling_probabilistic", scheduling)]:
        for variant in variants:
            for seed in ([0, 1] if variant in ["base", "predraw"] else [1]):
                name = f"{step}_{variant}_{seed}"
                record = case(args.out.resolve(), upstream, name, step, seed, variant)
                rejected = ({"bad_person", "joint", "atwork", "unknown_type", "too_many", "missing_type", "legacy_collision", "skip_duplicate",
                             "skip_unnamed", "parent_duplicate", "parent_null", "null_skip", "bad_annotation", "missing_settings", "missing_annotation"}
                            if step == "initialize_tours" else
                            {"base_oob", "window_reject", "missing_lookup", "zero", "subunit", "superunit", "skip_failed", "duplicate_lookup",
                             "missing_join", "null_join", "bad_label", "empty", "missing_settings", "missing_probs", "empty_join", "null_base", "null_spec"})
                assert record["status"] == ("error" if variant in rejected else "ok"), record
                cases.append(record)
                print(json.dumps(record), flush=True)
    paths = [upstream / "activitysim/abm/models/initialize_tours.py", upstream / "activitysim/abm/models/tour_scheduling_probabilistic.py",
             upstream / "activitysim/abm/models/util/probabilistic_scheduling.py", upstream / "activitysim/abm/models/util/canonical_ids.py",
             upstream / "test/joint_tours/configs/initialize_tours.yaml", upstream / "test/joint_tours/configs/annotate_tours.csv"]
    mtc = upstream / "activitysim/examples/prototype_mtc/configs"
    for base in ["mandatory_tour_frequency", "non_mandatory_tour_frequency", "joint_tour_frequency", "atwork_subtour_frequency"]:
        paths.extend(p for p in mtc.glob(base + "*") if p.is_file())
    write_json(args.out / "manifest.json", {"source": "ActivitySim 1.6.0", "commit": pin,
        "synthetic_inputs": True, "probabilities": "synthetic tests, no published probability configuration found in pinned examples",
        "cases": cases, "sources": {str(p.relative_to(upstream)): hashlib.sha256(p.read_bytes()).hexdigest() for p in paths}})


if __name__ == "__main__":
    main()
