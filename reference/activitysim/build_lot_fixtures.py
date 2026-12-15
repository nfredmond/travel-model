"""Same-input park-and-ride fixtures from pinned ActivitySim 1.6.0.

Run at repository root:
  reference/upstream/activitysim/.venv/Scripts/python.exe reference/activitysim/build_lot_fixtures.py --out fixtures/lot_choice

All data, utility specifications and coefficients are SYNTHETIC TEST INPUTS.
They test upstream behavior and are not a regional model or calibration.
Only the output folder is written. No upstream files are changed. Real
SkimDict and Network_LOS methods read supplied in-memory float32 matrices.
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
from activitysim.core import logit, los, simulate, workflow
from activitysim.core.skim_dictionary import SkimDict
from activitysim.abm.models.util.park_and_ride_capacity import ParkAndRideCapacity

lot = importlib.import_module("activitysim.abm.models.park_and_ride_lot_choice")
interact = importlib.import_module("activitysim.core.interaction_simulate")
tour_mode = importlib.import_module("activitysim.abm.models.tour_mode_choice")
ROOT = Path(__file__).resolve().parents[2]
UPSTREAM = ROOT / "reference/upstream/activitysim"
PIN = "8ca6741c83e44e70fbfe718cb91066dece989805"


def write_json(path, data):
    # Decimal strings preserve exact binary64 RNG values when serde_json was
    # compiled without float_roundtrip. Rust parses them with f64::from_str.
    def encode(value):
        if isinstance(value, float): return repr(value)
        if isinstance(value, dict): return {key: encode(v) for key, v in value.items()}
        if isinstance(value, list): return [encode(v) for v in value]
        return value
    path.write_text(json.dumps(encode(data), indent=2, allow_nan=False) + "\n", encoding="utf-8")


def write_yaml(path, data):
    path.write_text(yaml.safe_dump(data, sort_keys=False), encoding="utf-8")


def tables():
    zones = [47, 11, 83, 29, 61]
    land = pd.DataFrame({"spaces": [0., 5., -2., 9., 3.],
                         "eligible": [True, True, False, True, False],
                         "cost": [0., 1.25, 0., 3., .5]},
                        index=pd.Index(zones, name="zone_id"))
    i = np.arange(36)
    tours = pd.DataFrame({"destination": np.asarray(zones)[i % 5],
                          "home_zone_id": np.asarray(zones)[(i + 1) % 5],
                          "start": 6 + i % 7, "end": 15 + i % 7,
                          "household_id": 100 + i % 4, "age": 12 + i,
                          "person_id": 500 + i, "tour_type": "work",
                          "tour_category": "mandatory"},
                         index=pd.Index(2_000 + ((i * 13) % 36) * 7, name="tour_id"))
    households = pd.DataFrame({"sample_rate": [.5, .25, .5, .25]},
                              index=pd.Index([100, 101, 102, 103], name="household_id"))
    return land, tours, households


def matrices():
    a = np.arange(25).reshape(5, 5)
    transit = (1 + a % 9).astype(np.float32)
    transit[:, 2] = 0
    transit[:, 4] = 0
    return {"DIST": (.25 + (a * 7 % 19) / 4.).astype(np.float32),
            "TRANSIT__AM": transit, "TRANSIT__PM": (transit * 1.5).astype(np.float32)}


def network(state, land, matrices):
    from activitysim.core.configuration.network import NetworkSettings
    state.network_settings = NetworkSettings.read_settings_file(state.filesystem, "network_los.yaml")
    keys = [tuple(name.split("__")) if "__" in name else name for name in matrices]
    info = SimpleNamespace(omx_shape=(5, 5), dtype_name="float32",
                           offset_map=land.index.to_numpy(),
                           block_offsets={name: i for i, name in enumerate(keys)})
    skim = SkimDict(state, "taz", info, np.stack(list(matrices.values())))
    net = object.__new__(los.Network_LOS)
    net.zone_system = 1
    net.sharrow_enabled = False
    net.skim_dicts = {"taz": skim}
    net.skim_time_periods = state.network_settings.skim_time_periods
    state.set("skim_dict", skim)
    state.set("network_los", net)
    return net


def configure(folder, seed, variant):
    configs = folder / "configs"
    configs.mkdir(parents=True, exist_ok=True)
    (folder / "output").mkdir(exist_ok=True)
    (folder / "data").mkdir(exist_ok=True)
    write_yaml(configs / "settings.yaml", {"rng_base_seed": seed, "sharrow": False,
        "chunk_size": 0, "skip_failed_choices": variant == "skipbad",
        "chunk_training_mode": "explicit" if variant.startswith("chunk") and variant != "chunk_ignored" else "disabled",
        "use_explicit_error_terms": variant == "eet", "models": []})
    write_yaml(configs / "network_los.yaml", {"zone_system": 1,
        "skim_time_periods": {"time_window": 1440, "period_minutes": 60,
                              "periods": [0, 12, 24], "labels": ["AM", "PM"]}})
    rows = [["spaces", "@np.log(df.spaces)", "attraction"],
            ["cost", "cost", "cost"],
            ["drive", "@ol_skims['DIST']", "drive"],
            ["transit", "@ldt_skims['TRANSIT']", "transit"],
            ["out period", "out_period == 'AM'", ".1"],
            ["in period", "in_period == 'PM'", ".1"],
            ["full", "pnr_lot_full", "full"]]
    pd.DataFrame(rows, columns=["Description", "Expression", "utility"]).to_csv(configs / "lot.csv", index=False)
    pd.DataFrame([["attraction", .8], ["cost", -.4], ["drive", -.3],
                  ["transit", -.08], ["full", -999.]],
                 columns=["coefficient_name", "value"]).to_csv(configs / "lot_coeffs.csv", index=False)
    settings = {"SPEC": "lot.csv", "COEFFICIENTS": "lot_coeffs.csv", "LOGIT_TYPE": "MNL",
                "LANDUSE_PNR_SPACES_COLUMN": "spaces", "PARK_AND_RIDE_MODES": ["PNR"],
                "TRACE_PNR_CAPACITIES_PER_ITERATION": False,
                "ITERATE_WITH_TOUR_MODE_CHOICE": variant.startswith("iter"),
                "MAX_ITERATIONS": 5, "ACCEPTED_TOLERANCE": .8}
    if variant in ("landfilter", "emptyfilter"):
        settings["LANDUSE_COL_FOR_PNR_ELIGIBLE_DEST"] = "eligible"
        # The invalid skim must not be read: land-use eligibility takes priority.
        settings["TRANSIT_SKIMS_FOR_ELIGIBILITY"] = ["ignored_missing"]
    elif variant == "skimfilter":
        settings["TRANSIT_SKIMS_FOR_ELIGIBILITY"] = ["TRANSIT__AM", "TRANSIT__PM"]
    if variant == "prefilter":
        pd.DataFrame([["eligibility", "keep", "df.age >= 25"]],
                     columns=["Description", "Target", "Expression"]).to_csv(configs / "pre.csv", index=False)
        pd.DataFrame([["alt cost", "cost", "df.cost * 2"]],
                     columns=["Description", "Target", "Expression"]).to_csv(configs / "alt_pre.csv", index=False)
        settings.update({"preprocessor": {"SPEC": "pre", "DF": "df", "TABLES": ["absent_optional"]},
                         "alts_preprocessor": {"SPEC": "alt_pre", "DF": "df"},
                         "CHOOSER_FILTER_EXPR": "keep & (start >= 8)"})
    if variant in ("chunk", "chunk_ignored"): settings["explicit_chunk"] = .25
    if variant == "chunk_fraction": settings["explicit_chunk"] = .28
    if variant == "chunk_absolute": settings["explicit_chunk"] = 10.2
    if variant == "filterquery": settings["CHOOSER_FILTER_EXPR"] = "age < 0"
    if variant == "iter_random": settings["RESAMPLE_STRATEGY"] = "random"
    if variant == "iter_one": settings["MAX_ITERATIONS"] = 1
    if variant == "iter_two": settings["MAX_ITERATIONS"] = 2
    if variant == "badskim": settings["TRANSIT_SKIMS_FOR_ELIGIBILITY"] = ["missing"]
    if variant == "badquery": settings["CHOOSER_FILTER_EXPR"] = "missing > 0"
    if variant == "unknown": settings["MISSPELLED_SETTING"] = 1
    if variant == "badstrategy": settings["RESAMPLE_STRATEGY"] = "earliest"
    if variant == "nospaces": settings.pop("LANDUSE_PNR_SPACES_COLUMN")
    if variant == "nocoef": settings["COEFFICIENTS"] = "missing.csv"
    if variant in ("badutil", "skipbad"):
        pd.DataFrame([["no utility", "spaces > 0", "full"]], columns=["Description", "Expression", "utility"]).to_csv(configs / "lot.csv", index=False)
    if variant == "badutil":
        pd.DataFrame([["NaN utility", "@df.spaces * np.nan", "1"]], columns=["Description", "Expression", "utility"]).to_csv(configs / "lot.csv", index=False)
    write_yaml(configs / "park_and_ride_lot_choice.yaml", settings)
    # Test-only mode model: PNR is preferred while a lot is available.
    pd.DataFrame([["base", "1", "3", "0"],
                  ["unavailable lot", "pnr_zone_id < 0", "-999", "0"]],
                 columns=["Description", "Expression", "PNR", "WALK"]).to_csv(configs / "mode.csv", index=False)
    pd.DataFrame([["unused", 0.]], columns=["coefficient_name", "value"]).to_csv(configs / "mode_coeffs.csv", index=False)
    pd.DataFrame([["unused", "unused"]], columns=["coefficient_name", "work"]).to_csv(configs / "mode_template.csv", index=False)
    write_yaml(configs / "tour_mode_choice.yaml", {"SPEC": "mode.csv", "COEFFICIENTS": "mode_coeffs.csv", "COEFFICIENT_TEMPLATE": "mode_template.csv",
        "LOGIT_TYPE": "NL", "NESTS": {"name": "root", "coefficient": 1., "alternatives": ["PNR", "WALK"]}, "MODE_CHOICE_LOGSUM_COLUMN_NAME": "mode_logsum"})


@contextmanager
def capture_math():
    saved_eval, saved_probs, saved_choices = interact.eval_interaction_utilities, logit.utils_to_probs, logit.make_choices
    saved_eet = logit.make_choices_utility_based
    capture = {"utilities": [], "probabilities": [], "uniforms": [], "active_ids": [], "chunk_sizes": []}
    def evaluate(*args, **kwargs):
        result = saved_eval(*args, **kwargs)
        capture["chunk_sizes"].append(len(result[0]) // result[0].index.nunique())
        capture["utilities"].extend(result[0].to_numpy().reshape(-1).tolist())
        return result
    def probs(*args, **kwargs):
        result = saved_probs(*args, **kwargs)
        capture["probabilities"].extend(result.to_numpy().reshape(-1).tolist())
        return result
    def choices(*args, **kwargs):
        result = saved_choices(*args, **kwargs)
        capture["uniforms"].extend(result[1].to_numpy().reshape(-1).tolist())
        capture["active_ids"].extend(result[0].index.tolist())
        return result
    def eet_choices(*args, **kwargs):
        result = saved_eet(*args, **kwargs)
        capture["uniforms"].extend(result[1].to_numpy().reshape(-1).tolist())
        capture["active_ids"].extend(result[0].index.tolist())
        return result
    interact.eval_interaction_utilities, logit.utils_to_probs, logit.make_choices = evaluate, probs, choices
    logit.make_choices_utility_based = eet_choices
    try: yield capture
    finally:
        interact.eval_interaction_utilities, logit.utils_to_probs, logit.make_choices = saved_eval, saved_probs, saved_choices
        logit.make_choices_utility_based = saved_eet


def run_case(out, name, seed, variant):
    folder = out / name
    configure(folder, seed, variant)
    land, tours, households = tables()
    if variant == "duplicates": tours.index = pd.Index(np.repeat([17, 31, 92], 12), name="tour_id")
    if variant == "emptyfilter": land["eligible"] = False
    if variant == "empty": tours = tours.iloc[:0]
    if variant == "zeroalts": land["spaces"] = 0.
    if variant == "singlelot": land["spaces"] = [0., 5., -2., 0., 0.]
    if variant == "iter_spare": land["spaces"] = [0., 200., -2., 200., 200.]
    if variant == "iter_scaling": land["spaces"] = [float("nan"), 1.1, -2., 7.9, 0.]
    matrix = matrices()
    state = workflow.State.make_default(folder)
    state.rng().set_base_seed(seed)
    for key, frame in {"land_use": land, "tours": tours, "households": households}.items():
        state.add_table(key, frame.copy())
        frame.to_parquet(folder / f"input_{key}.parquet")
    # A named duplicate-index call uses its own temporary channel, not tours.
    unique_tours = tours.loc[~tours.index.duplicated()]
    state.rng().add_channel("tours", unique_tours)
    net = network(state, land, matrix)
    write_json(folder / "skims.json", {name: value.reshape(-1).tolist() for name, value in matrix.items()})
    snapshots, resampled = [], []
    old_select = ParkAndRideCapacity.select_new_choosers
    def select(capacity, state, choosers):
        result = old_select(capacity, state, choosers)
        snapshots.append({"zone_ids": land.index.tolist(),
            "capacities": capacity.scaled_pnr_capacity_df.pnr_capacity.tolist(),
            "occupancies": (capacity.shared_pnr_occupancy_df.pnr_occupancy +
                capacity.choices_synced.loc[capacity.choices_synced.index.isin(result.index)].pnr_zone_id.value_counts().reindex(land.index).fillna(0).astype(int)).tolist(),
            "after_removal": capacity.shared_pnr_occupancy_df.pnr_occupancy.tolist(),
            "capacitated": land.index.isin(capacity.capacitated_zones).tolist()})
        resampled.append(result.index.tolist())
        return result
    record = {"seed": seed, "variant": variant, "synthetic": True}
    try:
        settings = lot.ParkAndRideLotChoiceSettings.read_settings_file(state.filesystem, "park_and_ride_lot_choice.yaml")
        state.rng().begin_step("park_and_ride_lot_choice")
        with capture_math() as math:
            choices = lot.run_park_and_ride_lot_choice(state, tours.copy(), land, net, model_settings=settings)
        record.update({"chooser_ids": choices.index.tolist(), "choices": choices.tolist(), "math": math})
        if len(unique_tours): record["probe"] = state.rng().random_for_df(unique_tours, n=2).reshape(-1).tolist()
        state.rng().end_step("park_and_ride_lot_choice")
        if name == "base1":
            state.rng().begin_step("park_and_ride_lot_choice")
            lot.park_and_ride_lot_choice(state, tours.copy(), tours.copy(), land, net)
            state.get_dataframe("tours").to_parquet(folder / "after_registered.parquet")
            record["registered_probe"] = state.rng().random_for_df(tours, n=2).reshape(-1).tolist()
            state.rng().end_step("park_and_ride_lot_choice")
        if variant.startswith("iter"):
            tours["pnr_zone_id"] = choices
            tours.to_parquet(folder / "before_iteration.parquet")
            state.add_table("tours", tours.copy())
            persons = pd.DataFrame(index=pd.Index(tours.person_id, name="person_id"))
            ParkAndRideCapacity.select_new_choosers = select
            state.rng().begin_step("tour_mode_choice_simulate")
            tour_mode.tour_mode_choice_simulate(state, tours.copy(), persons, net)
            final = state.get_dataframe("tours")
            final.to_parquet(folder / "after_iteration.parquet")
            record["iteration"] = {"snapshots": snapshots, "resampled": resampled,
                "probe": state.rng().random_for_df(tours, n=2).reshape(-1).tolist()}
            state.rng().end_step("tour_mode_choice_simulate")
        record["status"] = "ok"
    except Exception as error:
        record.update({"status": "error", "error_type": type(error).__name__, "error": str(error)})
    finally:
        ParkAndRideCapacity.select_new_choosers = old_select
    write_json(folder / "expected.json", record)
    print(f"{name}: {record['status']}", flush=True)
    return record["status"]


def capacity_control(out, name, seed, strategy):
    """Known occupancy tests ceil(tolerance*capacity), zero-capacity exclusion,
    mode filtering, latest ties, and probability-zero random draw offsets."""
    folder = out / name
    configure(folder, seed, "base")
    config = folder / "configs/park_and_ride_lot_choice.yaml"
    values = yaml.safe_load(config.read_text())
    values["RESAMPLE_STRATEGY"] = strategy
    write_yaml(config, values)
    land, tours, households = tables()
    land["spaces"] = [0., 40., -2., 40., float("nan")]
    tours["tour_mode"] = ["PNR"] * 24 + ["WALK"] * 12
    tours["pnr_zone_id"] = [11] * 8 + [29] * 11 + [61] * 5 + [11] * 12
    state = workflow.State.make_default(folder)
    state.rng().set_base_seed(seed)
    for table, frame in {"land_use": land, "tours": tours, "households": households}.items():
        state.add_table(table, frame.copy())
        frame.to_parquet(folder / f"input_{table}.parquet")
    state.rng().add_channel("tours", tours)
    matrix = matrices()
    net = network(state, land, matrix)
    write_json(folder / "skims.json", {key: value.reshape(-1).tolist() for key, value in matrix.items()})
    settings = lot.ParkAndRideLotChoiceSettings.read_settings_file(state.filesystem, "park_and_ride_lot_choice.yaml")
    capacity = ParkAndRideCapacity(state, settings)
    state.rng().begin_step("tour_mode_choice_simulate")
    capacity.set_choices(tours)
    before = capacity.shared_pnr_occupancy_df.pnr_occupancy.tolist()
    selected = capacity.select_new_choosers(state, tours)
    # All positive-space lots are flagged full, so this must return -1 and
    # leave RNG offsets untouched even after some occupants are removed.
    choices = lot.run_park_and_ride_lot_choice(state, tours.copy(), land, net, settings, pnr_capacity_cls=capacity)
    record = {"seed": seed, "strategy": strategy,
        "capacities": capacity.scaled_pnr_capacity_df.pnr_capacity.tolist(),
        "before": before, "after": capacity.shared_pnr_occupancy_df.pnr_occupancy.tolist(),
        "flags": land.index.isin(capacity.capacitated_zones).tolist(),
        "selected": selected.index.tolist(), "choices": choices.tolist(),
        "probe": state.rng().random_for_df(tours, n=2).reshape(-1).tolist()}
    state.rng().end_step("tour_mode_choice_simulate")
    write_json(folder / "expected.json", record)
    return "ok"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures/lot_choice")
    args = parser.parse_args()
    pin = subprocess.check_output(["git", "-C", str(UPSTREAM), "rev-parse", "HEAD"], text=True).strip()
    assert pin == PIN and activitysim.__version__ == "1.6.0", (pin, activitysim.__version__)
    args.out.mkdir(parents=True, exist_ok=True)
    cases = [("base0", 0, "base"), ("base1", 1, "base"),
        *[(variant, 0, variant) for variant in ["landfilter", "skimfilter", "prefilter", "chunk", "chunk_fraction", "chunk_absolute", "chunk_ignored",
            "duplicates", "emptyfilter", "filterquery", "singlelot", "eet", "skipbad", "iter_latest", "iter_random",
            "iter_one", "iter_two", "iter_spare", "iter_scaling"]],
        ("random1", 1, "iter_random"),
        *[(variant, 0, variant) for variant in ["empty", "zeroalts", "badskim", "badquery", "unknown", "badstrategy", "nospaces", "nocoef", "badutil"]]]
    manifest = {"source": "ActivitySim 1.6.0", "commit": pin, "synthetic_specifications": True,
                "cases": {name: run_case(args.out.resolve(), name, seed, variant) for name, seed, variant in cases},
                "sources": {str(p.relative_to(UPSTREAM)): hashlib.sha256(p.read_bytes()).hexdigest() for p in [
                    UPSTREAM / "activitysim/abm/models/park_and_ride_lot_choice.py",
                    UPSTREAM / "activitysim/abm/models/util/park_and_ride_capacity.py",
                    UPSTREAM / "activitysim/abm/models/tour_mode_choice.py"]}}
    errors = {"empty", "zeroalts", "badskim", "badquery", "unknown", "badstrategy", "nospaces", "nocoef", "badutil"}
    assert all(status == ("error" if name in errors else "ok") for name, status in manifest["cases"].items()), manifest["cases"]
    for name, seed, strategy in [("threshold_latest", 0, "latest"), ("threshold_random0", 0, "random"), ("threshold_random1", 1, "random")]:
        manifest["cases"][name] = capacity_control(args.out.resolve(), name, seed, strategy)
    write_json(args.out / "manifest.json", manifest)


if __name__ == "__main__": main()
