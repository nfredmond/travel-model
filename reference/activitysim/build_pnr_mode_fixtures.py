"""Actual ActivitySim 1.6.0 PNR mode and location-logsum comparisons.

Run from the repository root with reference/upstream/activitysim/.venv/Scripts/python.exe
reference/activitysim/build_pnr_mode_fixtures.py --out fixtures/pnr_mode

All specifications and inputs are synthetic tests. They do not supply a
regional model, calibrated coefficients, or defaults for the shipped pack.
Only --out is written. Shared lot-fixture helpers construct real skim objects.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import hashlib
import importlib
import inspect
from pathlib import Path
import subprocess

import activitysim
import numpy as np
import pandas as pd
import yaml
from activitysim.core import logit, simulate, workflow
from activitysim.core.configuration.logit import TourModeComponentSettings, TourLocationComponentSettings
from activitysim.abm.models.util import logsums
from activitysim.abm.models.util.park_and_ride_capacity import ParkAndRideCapacity

import build_lot_fixtures as base

ROOT, UPSTREAM, PIN = base.ROOT, base.UPSTREAM, base.PIN
tour_mode = importlib.import_module("activitysim.abm.models.tour_mode_choice")
atwork_mode = importlib.import_module("activitysim.abm.models.atwork_subtour_mode_choice")


def save_table(path, frame):
    # Tracing adds the index as a chooser column. Store it only once in Parquet.
    if frame.index.name in frame.columns:
        frame = frame.drop(columns=frame.index.name)
    frame.to_parquet(path)


def configure(folder, seed, kind, variant):
    base.configure(folder, seed, "base")
    configs = folder / "configs"
    pnr = yaml.safe_load((configs / "park_and_ride_lot_choice.yaml").read_text())
    pnr.update(ITERATE_WITH_TOUR_MODE_CHOICE=kind == "tour", MAX_ITERATIONS=5)
    if variant == "random": pnr["RESAMPLE_STRATEGY"] = "random"
    if variant.startswith("one"): pnr["MAX_ITERATIONS"] = 1
    if variant.startswith("zero"): pnr["MAX_ITERATIONS"] = 0
    if variant.startswith("disabled"): pnr["ITERATE_WITH_TOUR_MODE_CHOICE"] = False
    if variant in ("one_no_modes", "missing_modes"): pnr.pop("PARK_AND_RIDE_MODES")
    if variant == "missing_coef": pnr["COEFFICIENTS"] = "missing.csv"
    if variant == "bad_strategy": pnr["RESAMPLE_STRATEGY"] = "earliest"
    if variant == "filter": pnr["CHOOSER_FILTER_EXPR"] = "age >= 30"
    base.write_yaml(configs / "park_and_ride_lot_choice.yaml", pnr)
    include = variant != "nonpnr" and variant != "inherited"
    rows = [["constant", "1", "pnr", "walk", "car"],
            ["OD skim", "od_distance", "-.02", "-.06", "-.03"],
            ["random preprocessor", "wait", "-.002", "-.003", "-.001"]]
    if include:
        rows += [["unavailable", "pnr_zone_id < 0", "-999", "0", "0"],
                 ["all PNR legs", "lot_impedance", "-.005", "0", "0"]]
    pd.DataFrame(rows, columns=["Description", "Expression", "PNR", "WALK", "CAR"]).to_csv(configs / "mode.csv", index=False)
    pd.DataFrame([["p", 4.], ["w", .1], ["c", -.5], ["p2", 2.5]],
                 columns=["coefficient_name", "value"]).to_csv(configs / "mode_coeffs.csv", index=False)
    pd.DataFrame([["pnr", "p", "p2", "p2", "p"], ["walk", "w", "w", "w", "w"],
                  ["car", "c", "c", "c", "c"]],
                 columns=["coefficient_name", "work", "school", "univ", "atwork"]).to_csv(configs / "mode_template.csv", index=False)
    pre = [["OD", "od_distance", "od_skims['DIST']"],
           ["draw", "wait", "rng.lognormal_for_df(df, 0.1, 0.2)"]]
    if include:
        # Different directions and AM/PM values make every leg observable.
        pre += [[name, name, f"{name}['{key}'].fillna(0)"] for name, key in
                [("olt_skims", "TRANSIT"), ("ldt_skims", "TRANSIT"),
                 ("dlt_skims", "TRANSIT"), ("lot_skims", "TRANSIT"),
                 ("ol_skims", "DIST"), ("ld_skims", "DIST")]]
        # Avoid shadowing the wrappers with chooser columns inside assign_columns.
        pre = [[a, (b + "_value" if b.endswith("skims") else b), c] for a, b, c in pre]
        pre += [["combine", "lot_impedance", "olt_skims_value + 2 * ldt_skims_value + 3 * dlt_skims_value + 5 * lot_skims_value + 7 * ol_skims_value + 11 * ld_skims_value"]]
    pd.DataFrame(pre, columns=["Description", "Target", "Expression"]).to_csv(configs / "mode_pre.csv", index=False)
    settings = {"SPEC": "mode.csv", "COEFFICIENTS": "mode_coeffs.csv", "COEFFICIENT_TEMPLATE": "mode_template.csv",
        "LOGIT_TYPE": "NL", "NESTS": {"name": "root", "coefficient": 1., "alternatives": [
            {"name": "noncar", "coefficient": .65, "alternatives": ["PNR", "WALK"]}, "CAR"]},
        "MODE_CHOICE_LOGSUM_COLUMN_NAME": "mode_logsum",
        "preprocessor": {"SPEC": "mode_pre", "DF": "df"},
        "run_atwork_pnr_lot_choice": kind == "atwork" and include,
        "include_pnr_for_logsums": kind == "logsums" and include}
    if variant == "trip_logsums": settings["COMPUTE_TRIP_MODE_CHOICE_LOGSUMS"] = True
    if variant == "missing_mode_coef": settings["COEFFICIENTS"] = "missing.csv"
    base.write_yaml(configs / "tour_mode_choice.yaml", settings)
    location = {"SPEC": "lot.csv", "SAMPLE_SPEC": "lot.csv", "SAMPLE_SIZE": 3,
        "CHOOSER_ORIG_COL_NAME": "candidate_origin", "ALT_DEST_COL_NAME": "candidate_dest",
        "IN_PERIOD": {"work": 19, "school": 17}, "OUT_PERIOD": {"work": 8, "school": 10},
        "LOGSUM_PREPROCESSOR": "preprocessor"}
    base.write_yaml(configs / "location.yaml", location)
    if variant == "missing_lot_settings": (configs / "park_and_ride_lot_choice.yaml").unlink()
    if variant == "eet":
        path = configs / "settings.yaml"
        global_settings = yaml.safe_load(path.read_text())
        global_settings["use_explicit_error_terms"] = True
        base.write_yaml(path, global_settings)


@contextmanager
def capture(folder):
    """Observe real utility evaluation and choices, without replacing algorithms."""
    old_eval, old_choice = simulate.eval_utilities, logit.make_choices
    old_eet = logit.make_choices_utility_based
    old_select = ParkAndRideCapacity.select_new_choosers
    old_tour_run = tour_mode.run_tour_mode_choice_simulate
    old_atwork_run = atwork_mode.run_tour_mode_choice_simulate
    run_signature = inspect.signature(old_tour_run)
    active_purpose = ["work"]
    record = {"evaluations": [], "draws": [], "snapshots": []}
    signature = inspect.signature(old_eval)
    def evaluate(*args, **kwargs):
        bound = signature.bind(*args, **kwargs).arguments
        result = old_eval(*args, **kwargs)
        frame = bound["choosers"]
        filename = f"evaluated_{len(record['evaluations'])}.parquet"
        save_table(folder / filename, frame)
        # eval_utilities returns (utilities, expression_values) in 1.6.0.
        utilities = result[0] if isinstance(result, tuple) else result
        record["evaluations"].append({"file": filename,
            "ids": frame.index.tolist(), "alternatives": utilities.columns.tolist(),
            "purpose": active_purpose[0],
            "offsets": bound["state"].rng().channels["tours"].row_states.loc[frame.index, "offset"].astype(int).tolist(),
            "utilities": utilities.to_numpy().reshape(-1).tolist()})
        return result
    def run_mode(*args, **kwargs):
        active_purpose[0] = run_signature.bind(*args, **kwargs).arguments["tour_purpose"]
        return old_tour_run(*args, **kwargs)
    def choices(*args, **kwargs):
        result = old_choice(*args, **kwargs)
        probs = kwargs.get("probs", args[1] if len(args) > 1 else None)
        if record["evaluations"] and probs.columns.tolist() == record["evaluations"][-1]["alternatives"]:
            record["evaluations"][-1]["choice_draw"] = {"choices": result[0].tolist(), "uniforms": result[1].tolist()}
        record["draws"].append({"ids": result[0].index.tolist(), "choices": result[0].tolist(),
                                  "uniforms": result[1].to_numpy().reshape(-1).tolist()})
        return result
    def eet_choices(*args, **kwargs):
        result = old_eet(*args, **kwargs)
        utilities = kwargs.get("utilities", args[1] if len(args) > 1 else None)
        if record["evaluations"] and utilities.columns.tolist() == record["evaluations"][-1]["alternatives"]:
            record["evaluations"][-1]["choice_draw"] = {"choices": result[0].tolist(), "uniforms": result[1].tolist()}
        record["draws"].append({"ids": result[0].index.tolist(), "choices": result[0].tolist(),
                                  "uniforms": result[1].to_numpy().reshape(-1).tolist()})
        return result
    def select(capacity, state, choosers):
        before = capacity.shared_pnr_occupancy_df.pnr_occupancy.tolist()
        result = old_select(capacity, state, choosers)
        record["snapshots"].append({"selected": result.index.tolist(),
            "before_removal": before,
            "after_removal": capacity.shared_pnr_occupancy_df.pnr_occupancy.tolist(),
            "capacities": capacity.scaled_pnr_capacity_df.pnr_capacity.tolist(),
            "flags": capacity.scaled_pnr_capacity_df.index.isin(capacity.capacitated_zones).tolist()})
        return result
    simulate.eval_utilities, logit.make_choices = evaluate, choices
    logit.make_choices_utility_based = eet_choices
    ParkAndRideCapacity.select_new_choosers = select
    tour_mode.run_tour_mode_choice_simulate = run_mode
    atwork_mode.run_tour_mode_choice_simulate = run_mode
    try: yield record
    finally:
        simulate.eval_utilities, logit.make_choices = old_eval, old_choice
        logit.make_choices_utility_based = old_eet
        ParkAndRideCapacity.select_new_choosers = old_select
        tour_mode.run_tour_mode_choice_simulate = old_tour_run
        atwork_mode.run_tour_mode_choice_simulate = old_atwork_run


def run_case(out, name, seed, kind, variant):
    folder = out / name
    configure(folder, seed, kind, variant)
    land, tours, households = base.tables()
    households["home_zone_id"] = [47, 11, 83, 29]
    if variant.endswith("bad_rates"): households["sample_rate"] = float("nan")
    persons = pd.DataFrame({"household_id": tours.household_id.to_numpy(),
        "workplace_zone_id": np.asarray(land.index)[(np.arange(len(tours)) + 3) % 5],
        "is_university": np.arange(len(tours)) % 2 == 0},
        index=pd.Index(tours.person_id, name="person_id"))
    tours["tour_type"] = pd.Categorical(np.where(np.arange(len(tours)) % 3 == 0, "school", "work"),
                                         categories=["school", "work", "univ", "atwork"])
    if kind == "atwork":
        tours["tour_category"] = "atwork"
        tours["tour_type"] = pd.Categorical(["atwork"] * len(tours), categories=tours.tour_type.cat.categories)
        if variant == "inherited": tours["pnr_zone_id"] = [float("nan")] * len(tours)
        if variant == "mixed":
            tours.loc[tours.index[:12], "tour_category"] = "mandatory"
            tours["pnr_zone_id"] = np.int64(11)
            tours["tour_mode"] = pd.Categorical(["WALK"] * len(tours), categories=["", "PNR", "WALK", "CAR"])
            tours["mode_logsum"] = -3.25
    if kind == "tour" and variant != "nonpnr":
        # Initial lot choice is a preceding model step. Vary initial lot IDs.
        tours["pnr_zone_id"] = np.asarray([11, 29, 61])[np.arange(len(tours)) % 3]
    if kind == "logsums":
        tours = tours.rename(columns={"home_zone_id": "candidate_origin", "destination": "candidate_dest"})
        tours["tour_purpose"] = "work"
        if variant == "duplicates":
            tours.index = pd.Index(np.repeat(tours.index[:12], 3), name="tour_id")
    accessibility = pd.DataFrame(index=land.index)
    tables = {"land_use": land, "tours": tours, "households": households,
              "persons": persons, "accessibility": accessibility}
    state = workflow.State.make_default(folder)
    state.rng().set_base_seed(seed)
    for key, table in tables.items():
        state.add_table(key, table.copy())
        save_table(folder / f"input_{key}.parquet", table)
    unique = tours.loc[~tours.index.duplicated()]
    state.rng().add_channel("tours", unique)
    matrix = base.matrices()
    net = base.network(state, land, matrix)
    base.write_json(folder / "skims.json", {key: value.reshape(-1).tolist() for key, value in matrix.items()})
    # The caller normally supplies this temporary table. Match native joins.
    merged_persons = persons.join(households, on="household_id").join(land, on="home_zone_id")
    step = {"tour": "tour_mode_choice_simulate", "atwork": "atwork_subtour_mode_choice", "logsums": "location_choice"}[kind]
    record = {"kind": kind, "variant": variant, "seed": seed, "step": step}
    try:
        state.rng().begin_step(step)
        with capture(folder) as math:
            if kind == "tour":
                tour_mode.tour_mode_choice_simulate(state, tours.copy(), merged_persons, net)
                final = state.get_dataframe("tours")
            elif kind == "atwork":
                atwork_mode.atwork_subtour_mode_choice(state, tours.copy(), merged_persons, net)
                final = state.get_dataframe("tours")
            else:
                mode_settings = TourModeComponentSettings.read_settings_file(state.filesystem, "tour_mode_choice.yaml")
                location_settings = TourLocationComponentSettings.read_settings_file(state.filesystem, "location.yaml")
                final = tours.copy()
                values = logsums.compute_location_choice_logsums(state, final, "work", mode_settings,
                    location_settings, net, 0, "pnr_mode", "pnr_mode")
                record["logsums"] = values.tolist()
        record["math"] = math
        save_table(folder / "after.parquet", final)
        record["offsets"] = state.rng().channels["tours"].row_states.loc[unique.index, "offset"].astype(int).tolist()
        record["probe"] = state.rng().random_for_df(unique, n=3).reshape(-1).tolist()
        if kind == "tour" and "pnr_zone_id" in final:
            record["occupancy"] = final.loc[final.tour_mode == "PNR"].pnr_zone_id.value_counts().reindex(land.index).fillna(0).astype(int).tolist()
        record["status"] = "ok"
    except Exception as error:
        record.update(status="error", error_type=type(error).__name__, error=str(error))
    base.write_json(folder / "expected.json", record)
    print(f"{name}: {record['status']} {record.get('error', '')}", flush=True)
    return record["status"]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures/pnr_mode")
    args = parser.parse_args()
    pin = subprocess.check_output(["git", "-C", str(UPSTREAM), "rev-parse", "HEAD"], text=True).strip()
    assert pin == PIN and activitysim.__version__ == "1.6.0", (pin, activitysim.__version__)
    cases = [(f"tour_{variant}{seed}", seed, "tour", variant) for seed in [0, 1]
             for variant in ["latest", "random", "one", "zero", "disabled", "nonpnr", "eet", "one_no_modes", "zero_bad_rates", "disabled_bad_rates"]]
    cases += [(f"atwork_{variant}{seed}", seed, "atwork", variant) for seed in [0, 1]
              for variant in ["base", "nonpnr", "inherited", "filter", "eet", "mixed"]]
    cases += [(f"logsums_{variant}{seed}", seed, "logsums", variant) for seed in [0, 1]
              for variant in ["base", "duplicates", "filter", "nonpnr"]]
    failures = [(f"{kind}_{variant}", 0, kind, variant) for kind in ["tour", "atwork", "logsums"]
                for variant in ["missing_lot_settings", "missing_coef", "bad_strategy", "missing_mode_coef"]]
    failures += [(f"tour_{variant}", 0, "tour", variant) for variant in ["one_bad_rates", "missing_modes"]]
    cases += failures
    statuses = {name: run_case(args.out.resolve(), name, seed, kind, variant) for name, seed, kind, variant in cases}
    sources = ["abm/models/tour_mode_choice.py", "abm/models/atwork_subtour_mode_choice.py",
               "abm/models/util/logsums.py", "abm/models/util/mode.py", "abm/models/park_and_ride_lot_choice.py"]
    base.write_json(args.out / "manifest.json", {"source": "ActivitySim 1.6.0", "commit": pin,
        "synthetic_specifications": True, "cases": statuses,
        "sources": {path: hashlib.sha256((UPSTREAM / "activitysim" / path).read_bytes()).hexdigest() for path in sources}})
    errors = {row[0] for row in failures}
    assert all(value == ("error" if key in errors else "ok") for key, value in statuses.items()), statuses


if __name__ == "__main__": main()
