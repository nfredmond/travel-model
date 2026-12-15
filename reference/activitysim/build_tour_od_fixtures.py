"""Real ActivitySim 1.6.0 tour OD calls on synthetic, uncalibrated test inputs.

Run with pinned reference Python and OMP/BLAS/NUMBA threads set to 1:
  python build_tour_od_fixtures.py --out <private>/fixtures/tour_od
No upstream model methods are replaced. Wrappers record actual results.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import hashlib
import importlib
import json
from pathlib import Path
import subprocess
from types import SimpleNamespace

import activitysim
import numpy as np
import pandas as pd
import yaml
from activitysim.core import los, logit, workflow
from activitysim.core.skim_dictionary import SkimDict

ROOT = next(p for p in Path(__file__).resolve().parents if (p / "reference/upstream/activitysim").is_dir())
UPSTREAM = ROOT / "reference/upstream/activitysim"
PIN = "8ca6741c83e44e70fbfe718cb91066dece989805"
od = importlib.import_module("activitysim.abm.models.util.tour_od")
step = importlib.import_module("activitysim.abm.models.tour_od_choice")
interact = importlib.import_module("activitysim.core.interaction_simulate")


def write_json(path, value):
    def encode(v):
        if isinstance(v, float): return repr(v)
        if isinstance(v, dict): return {k: encode(x) for k, x in v.items()}
        if isinstance(v, list): return [encode(x) for x in v]
        return v
    path.write_text(json.dumps(encode(value), indent=2, allow_nan=False) + "\n", encoding="utf-8")


def write_yaml(path, value):
    path.write_text(yaml.safe_dump(value, sort_keys=False), encoding="utf-8")


def snapshot(df):
    out = df.reset_index().copy()
    return {"columns": out.columns.tolist(), "dtypes": [str(x) for x in out.dtypes],
            "data": {c: [None if pd.isna(x) else x for x in out[c].tolist()] for c in out}}


@contextmanager
def capture(state):
    records = {"sample": [], "simulate": [], "utilities": [], "alts": [], "probabilities": [], "uniforms": [], "logsums": []}
    originals = []
    def wrap(module, name, key):
        original = getattr(module, name)
        originals.append((module, name, original))
        def call(*args, **kwargs):
            result = original(*args, **kwargs)
            if key == "probabilities":
                records[key].append((result[0] if isinstance(result, tuple) else result).to_numpy().reshape(-1).tolist())
            elif key == "utilities":
                records[key].append(result[0].iloc[:, 0].tolist())
            else:
                records[key].append(snapshot(result))
            return result
        setattr(module, name, call)
    original_sample = od.interaction_sample
    originals.append((od, "interaction_sample", original_sample))
    def sample_call(*args, **kwargs):
        records["alts"].append(snapshot(kwargs["alternatives"]))
        return original_sample(*args, **kwargs)
    od.interaction_sample = sample_call
    wrap(od, "run_od_sample", "sample")
    wrap(od, "run_od_simulate", "simulate")
    wrap(interact, "eval_interaction_utilities", "utilities")
    wrap(logit, "utils_to_probs", "probabilities")
    wrap(od, "run_od_logsums", "logsums")
    rng = state.rng()
    original_random = rng.random_for_df
    def draw(*args, **kwargs):
        result = original_random(*args, **kwargs)
        records["uniforms"].append(result.reshape(-1).tolist())
        return result
    originals.append((rng, "random_for_df", original_random))
    rng.random_for_df = draw
    try: yield records
    finally:
        for module, name, original in reversed(originals): setattr(module, name, original)


def configure(folder, seed, variant):
    cfg = folder / "configs"
    for name in ["configs", "data", "output"]: (folder / name).mkdir(parents=True, exist_ok=True)
    write_yaml(cfg / "settings.yaml", {"rng_base_seed": seed, "sharrow": False,
        "models": [], "chunk_size": 0, "chunk_training_mode": "disabled",
        "skip_failed_choices": False, "disable_destination_sampling": variant == "disabled"})
    write_yaml(cfg / "network_los.yaml", {"zone_system": 1,
        "skim_time_periods": {"periods": [0, 12, 24], "labels": ["AM", "PM"],
                              "time_window": 1440, "period_minutes": 60}})
    sample = [["size", "@np.log(df.size_term)", "attraction", "attraction"],
        ["distance", "@skims['DIST']", "distance", "distance"],
        ["origin", "gate + origin * 0", ".05", "-.03"],
        ["person", "demographic_segment * destination", ".002", ".003"]]
    simulate = [["size", "@np.log(df.size_term)", "attraction", "attraction"],
        ["correction", "@np.log(df.pick_count / df.prob)", "1", "1"],
        ["distance", "@skims['DIST']", "distance", "distance"],
        ["origin", "gate", ".08", "-.02"],
        ["logsum", "tour_mode_choice_logsum", ".6", ".7"],
        ["retain choice", "origin_destination == 'never'", "1", "1"]]
    if variant == "badutility": sample[0] = ["unavailable", "@df.origin * 0 - np.inf", "1", "1"]
    if variant == "numeric":
        for row in sample + simulate:
            row[2:] = [{"attraction": ".8", "distance": "-.24"}.get(v, v) for v in row[2:]]
    for name, rows in [("sample.csv", sample), ("simulate.csv", simulate)]:
        pd.DataFrame(rows, columns=["Description", "Expression", "work", "shop"]).to_csv(cfg / name, index=False)
    pd.DataFrame([["attraction", .8], ["distance", -.24]], columns=["coefficient_name", "value"]).to_csv(cfg / "coefficients.csv", index=False)
    pd.DataFrame([["od", "work", 1., 0.], ["od", "shop", 0., 1.], ["od", "empty", 1., 0.]],
        columns=["model_selector", "segment", "jobs", "retail"]).to_csv(cfg / "destination_choice_size_terms.csv", index=False)
    model = {"SPEC": "simulate.csv", "SAMPLE_SPEC": "sample.csv", "COEFFICIENTS": "coefficients.csv",
        "SIZE_TERM_SELECTOR": "od", "SEGMENTS": ["shop", "empty", "work"],
        "SAMPLE_SIZE": 0 if variant == "full" else (100 if variant == "clamped" else 5),
        "CHOOSER_SEGMENT_COLUMN_NAME": "tour_type", "ORIG_COL_NAME": "origin",
        "DEST_COL_NAME": "destination", "CHOOSER_ORIG_COL_NAME": "origin", "ALT_DEST_COL_NAME": "destination",
        "ORIGIN_ATTR_COLS_TO_USE": ["original_MAZ", "external_TAZ", "gate"],
        "ORIG_FILTER": "external_TAZ > 0" if variant == "external" else "original_MAZ > 0",
        "LOGSUM_SETTINGS": "mode.yaml" if variant == "logsums" else None,
        "OD_CHOICE_LOGSUM_COLUMN_NAME": None if variant == "nologsum" else "od_logsum"}
    if variant == "badfilter": model["ORIG_FILTER"] = "gate > 0"
    if variant == "missingfilter": model["ORIG_FILTER"] = None
    if variant == "badquery": model["ORIG_FILTER"] = "unknown > 0"
    if variant == "preprocessors":
        for key in ["preprocessor", "alts_preprocessor_sample", "alts_preprocessor_simulate", "annotate_tours", "annotate_persons", "annotate_households"]:
            spec = key + ".csv"
            model[key] = {"SPEC": spec, "DF": "df"}
            expression = "df.demographic_segment + 1" if key == "preprocessor" else ("df.gate + .75" if key.startswith("alts") else "df.origin * 2")
            target = "demographic_segment" if key == "preprocessor" else ("gate" if key.startswith("alts") else "origin_twice")
            pd.DataFrame([["test annotation", target, expression]], columns=["Description", "Target", "Expression"]).to_csv(cfg / spec, index=False)
    if variant == "numeric": model["COEFFICIENTS"] = None
    if variant == "published":
        donor = UPSTREAM / "activitysim/examples/prototype_mtc/configs"
        sample = pd.read_csv(donor / "non_mandatory_tour_destination_sample.csv")
        sample = sample[["Description", "Expression", "shopping"]]
        sample["work"] = sample.shopping
        sample["shop"] = sample.shopping
        sample = sample.drop(columns="shopping")
        # The OD sampler hardcodes TAZ locals, so retain its real origin key.
        sample.loc[len(sample)] = ["synthetic OD key retention", "(origin + destination) * 0", "1", "1"]
        sample.to_csv(cfg / "sample.csv", index=False)
        coefficients = pd.read_csv(donor / "non_mandatory_tour_destination_coefficients.csv")
        coefficients = pd.concat([coefficients, pd.DataFrame([["attraction", .8], ["distance", -.24]], columns=["coefficient_name", "value"])], ignore_index=True)
        coefficients.to_csv(cfg / "coefficients.csv", index=False)
    write_yaml(cfg / "tour_od_choice.yaml", model)
    if variant == "logsums":
        write_yaml(cfg / "mode.yaml", {"SPEC": "mode.csv", "COEFFICIENTS": "mode_coeff.csv", "COEFFICIENT_TEMPLATE": "mode_template.csv", "LOGIT_TYPE": "MNL", "preprocessor": {"SPEC": "mode_preprocessor.csv", "DF": "df"}})
        pd.DataFrame([["constant", "1", ".4", "0"], ["distance", "@od_skims['DIST']", "-.2", "-.5"],
            ["duration", "duration", ".01", "0"], ["period", "out_period == 'AM'", ".1", "0"], ["wait", "wait_time", "-.05", "-.1"]],
            columns=["Description", "Expression", "DRIVE", "WALK"]).to_csv(cfg / "mode.csv", index=False)
        pd.DataFrame([["hidden normal draws", "wait_time", "rng.lognormal_for_df(df, mu=0, sigma=0.2)"]], columns=["Description", "Target", "Expression"]).to_csv(cfg / "mode_preprocessor.csv", index=False)
        pd.DataFrame([["unused", 0]], columns=["coefficient_name", "value"]).to_csv(cfg / "mode_coeff.csv", index=False)
        pd.DataFrame([["unused", "unused", "unused"]], columns=["coefficient_name", "work", "shop"]).to_csv(cfg / "mode_template.csv", index=False)


def run_case(out, name, seed, variant):
    folder = out / name
    configure(folder, seed, variant)
    zones = [21, 3, 9007199254740999 if variant == "wideids" else 105, 12, 8]
    land = pd.DataFrame({"jobs": [2., 0., 5., 9., 1.], "retail": [0., 7., 3., 1., 4.],
        "original_MAZ": [21, 0, 105, 12, 0], "external_TAZ": [0, 30, 0, 0, 80],
        "external_MAZ": [21, 12, 105, 12, 21], "gate": [1., 5., 2., 3., 7.],
        "poe_id": [101, 102, 103, 104, 105]}, index=pd.Index(zones, name="zone_id"))
    n = 24
    ids = np.arange(n)
    tours = pd.DataFrame({"person_id": 500 + ids, "household_id": 100 + ids,
        "tour_type": np.where(ids % 3 == 0, "shop", "work"), "start": 5 + ids % 13,
        "end": 17 + ids % 5, "duration": 2 + ids % 9},
        index=pd.Index(1000 + (ids * 7 % n) * 11, name="tour_id"))
    persons = pd.DataFrame({"household_id": np.r_[100 + ids, 999],
        "is_university": [False] * (n + 1), "demographic_segment": np.arange(n + 1) % 3},
        index=pd.Index(np.r_[500 + ids, 999], name="person_id"))
    households = pd.DataFrame({"income": np.arange(n + 1) * 1000}, index=pd.Index(np.r_[100 + ids, 999], name="household_id"))
    if variant == "missingperson": persons = persons.drop(503)
    if variant == "unknownsegment": tours.iloc[0, tours.columns.get_loc("tour_type")] = "unconfigured"
    if variant == "floatpoe": land["poe_id"] = 10.25 + np.arange(len(land)) * .125
    if variant == "duplicatehousehold": tours.iloc[1, tours.columns.get_loc("household_id")] = 100
    if variant == "noorigins": land["original_MAZ"] = 0
    if variant == "nodestinations": land[["jobs", "retail"]] = 0.
    if variant == "emptytours": tours = tours.iloc[:0]
    state = workflow.State.make_default(folder)
    state.rng().set_base_seed(seed)
    for key, df in {"land_use": land, "tours": tours, "persons": persons, "households": households}.items():
        state.add_table(key, df.copy())
        df.to_parquet(folder / f"input_{key}.parquet")
    state.rng().add_channel("tours", tours)
    from activitysim.core.configuration.network import NetworkSettings
    state.network_settings = NetworkSettings.read_settings_file(state.filesystem, "network_los.yaml")
    matrix = (.25 + np.arange(25).reshape(5, 5) * 7 % 19 / 4.).astype(np.float32)
    info = SimpleNamespace(omx_shape=(5, 5), dtype_name="float32", offset_map=land.index.to_numpy(), block_offsets={"DIST": 0})
    skim = SkimDict(state, "taz", info, matrix[None, :, :])
    net = object.__new__(los.Network_LOS)
    net.zone_system = 1
    net.sharrow_enabled = False
    net.skim_dicts = {"taz": skim}
    net.skim_time_periods = state.network_settings.skim_time_periods
    state.set("network_los", net)
    state.set("skim_dict", skim)
    write_json(folder / "skims.json", matrix.reshape(-1).tolist())
    result = {"seed": seed, "variant": variant, "synthetic": True}
    state.rng().begin_step("tour_od_choice")
    with capture(state) as records:
        try:
            step.tour_od_choice(state, tours.copy(), persons.copy(), households.copy(), land.copy(), net)
            result["status"] = "ok"
            for table in ["tours", "persons", "households"]:
                df = state.get_dataframe(table)
                df.to_parquet(folder / f"after_{table}.parquet")
                result[table] = snapshot(df)
        except Exception as error:
            result.update(status="error", error_type=type(error).__name__, error=str(error))
        result["math"] = records
    if len(tours): result["probe"] = state.rng().random_for_df(tours, n=3).reshape(-1).tolist()
    state.rng().end_step("tour_od_choice")
    write_json(folder / "expected.json", result)
    print(name, result["status"], result.get("error", ""), flush=True)
    return result["status"]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    pin = subprocess.check_output(["git", "-C", str(UPSTREAM), "rev-parse", "HEAD"], text=True).strip()
    assert pin == PIN and activitysim.__version__ == "1.6.0", (pin, activitysim.__version__)
    cases = [("seed0", 0, "base"), ("seed1", 1, "base")]
    cases += [(v, 0, v) for v in ["full", "disabled", "clamped", "external", "nologsum", "logsums", "preprocessors", "numeric", "published", "wideids", "floatpoe", "missingperson", "unknownsegment", "badfilter", "missingfilter", "badquery", "duplicatehousehold", "noorigins", "nodestinations", "emptytours", "badutility"]]
    args.out.mkdir(parents=True, exist_ok=True)
    statuses = {name: run_case(args.out.resolve(), name, seed, variant) for name, seed, variant in cases}
    errors = {"badfilter", "missingfilter", "badquery", "duplicatehousehold", "noorigins", "nodestinations", "emptytours", "badutility"}
    assert all(s == ("error" if n in errors else "ok") for n, s in statuses.items()), statuses
    files = [UPSTREAM / "activitysim/abm/models/tour_od_choice.py", UPSTREAM / "activitysim/abm/models/util/tour_od.py"]
    write_json(args.out / "manifest.json", {"source": "ActivitySim 1.6.0", "commit": pin,
        "synthetic_specifications": True, "published_sample": "prototype_mtc shopping sample rows and coefficients adapted to synthetic OD test segments, plus a synthetic zero-valued origin-retention row", "cases": statuses,
        "sources": {str(p.relative_to(UPSTREAM)): hashlib.sha256(p.read_bytes()).hexdigest() for p in files}})


if __name__ == "__main__": main()
