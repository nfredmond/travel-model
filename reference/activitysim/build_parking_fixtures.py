"""Parking workflow fixtures from pinned ActivitySim 1.6.0 (8ca6741c).

Run: reference/upstream/activitysim/.venv/Scripts/python.exe
     reference/activitysim/build_parking_fixtures.py --out fixtures/parking_location

Only the selected output folder is written. Specifications and coefficients
are copied unchanged from shipped test/parking_location or prototype_arc.
Inputs are synthetic tests, not regional calibration. The shipped YAMLs omit
required AUTO_MODES; raw cases preserve that failure. Runnable cases supply
that missing setting explicitly, with no coefficient changes.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import hashlib
import importlib
from pathlib import Path
import shutil
import subprocess

import activitysim
import numpy as np
import pandas as pd
import yaml
import openmatrix as omx
from activitysim.core import logit, workflow

from build_lot_fixtures import network, write_json, write_yaml

ROOT = Path(__file__).resolve().parents[2]
UPSTREAM = ROOT / "reference/upstream/activitysim"
PIN = "8ca6741c83e44e70fbfe718cb91066dece989805"
parking = importlib.import_module("activitysim.abm.models.parking_location_choice")
interact = importlib.import_module("activitysim.core.interaction_simulate")
trip_matrices = importlib.import_module("activitysim.abm.models.trip_matrices")


def tables(arc=False):
    zones = [47, 11, 83, 29, 61]
    land = pd.DataFrame({
        "is_parking_zone": [True, True, False, True, False],
        "hstallsoth": [12., 4., 10., 0., 7.], "dstallsoth": [4., 0., 8., 22., 6.],
        "mstallsoth": [0., 3., 0., 1., 4.], "hparkcost": [2., 1.5, 2., 4., 1.],
        "dparkcost": [8., 12., 7., 10., 15.], "mparkcost": [4., 5., 6., 2., 7.],
        "numfreehrs": [0., 1., 0., 0., 2.],
        "areatype": [1, 1, 1, 2, 3], "PROPFREE": [.8, .3, 0., .5, .2],
        "PARKTOT": [50., 40., 30., 20., 10.], "PARKLNG": [15., 12., 1., 9., 2.],
        "PARKRATE": [1., .5, 3., 2., 1.5], "is_CBD": [True, True, True, False, False],
    }, index=pd.Index(zones, name="zone_id"))
    i = np.arange(36)
    trips = pd.DataFrame({
        "origin": np.asarray(zones)[(i+1)%5], "destination": np.asarray(zones)[i%5],
        "stop_period": 1+i%2, "depart": 8+i%12,
        "household_id": 100+i%4, "person_id": 500+i, "tour_id": 700+i,
        "trip_mode": np.where(i%4 == 0, 9, 1),
        "purpose": np.where(i%7 == 0, "home", np.where(i%2 == 0,"work","shopping")),
        "activity_duration_in_hours": (1+i%6).astype(float), "trip_num": 1, "trip_count": 2,
    }, index=pd.Index(2000+((i*13)%36)*7, name="trip_id"))
    if arc:
        trips["trip_mode"] = np.where(i%4 == 0, "WALK", "DRIVEALONEFREE")
    tours = pd.DataFrame({"tour_category": np.where(i%3==0,"non_mandatory","mandatory"),
                          "tour_type": np.where(i%2==0,"work","shopping")},
                         index=pd.Index(700+i,name="tour_id"))
    persons = pd.DataFrame({"ptype": 1+i%6, "free_parking_at_work": i%3==0},
                           index=pd.Index(500+i,name="person_id"))
    return land, trips, tours, persons


def matrices():
    a = np.arange(25).reshape(5,5)
    return {"DISTWALK": (.1+(a*7%12)/16.).astype(np.float32),
            "SOV_FREE_DISTANCE__MD": (.1+(a*3%15)/20.).astype(np.float32)}


def configure(folder, seed, variant):
    configs = folder / "configs"
    configs.mkdir(parents=True,exist_ok=True)
    (folder/"data").mkdir(exist_ok=True)
    (folder/"output").mkdir(exist_ok=True)
    arc = variant.startswith("arc")
    source = UPSTREAM / ("activitysim/examples/prototype_arc/configs" if arc else "test/parking_location/configs")
    for file in source.glob("parking_location_choice*"):
        shutil.copyfile(file, configs/file.name)
    settings = yaml.safe_load((configs/"parking_location_choice.yaml").read_text())
    if variant not in ("raw", "arcraw"):
        settings["AUTO_MODES"] = ["DRIVEALONEFREE", "DRIVEALONEPAY", "SHARED2FREE", "SHARED2PAY", "SHARED3FREE", "SHARED3PAY"] if arc else [str(i) for i in range(1,9)]
    global_settings = {"models": [], "rng_base_seed": seed, "sharrow": False,
        "chunk_size": 0, "chunk_training_mode": "disabled", "skip_failed_choices": False,
        "use_explicit_error_terms": "eet" in variant, "segment": "no_segmentation"}
    if variant == "missing_coeff": settings["COEFFICIENTS"] = "absent.csv"
    if variant == "unknown": settings["MISSPELLED_SETTING"] = 1
    if variant == "bad_spec": settings["SPEC"] = settings["SPECIFICATION"]
    if variant == "wrong_segment": global_settings["segment"] = "absent"
    if variant == "listpre":
        settings["preprocessor"] = [settings.pop("PREPROCESSOR"), {"SPEC": "extra_pre", "DF": "df"}]
        pd.DataFrame([["eligible", "is_park_eligible", "df.is_park_eligible & (df.activity_duration > 2)"]],
                     columns=["Description","Target","Expression"]).to_csv(configs/"extra_pre.csv",index=False)
    if variant in ("altpre", "emptyalts"):
        settings["alts_preprocessor"] = {"SPEC":"alt_pre", "DF":"df"}
        pd.DataFrame([["eligibility","is_parking_zone", "df.hstallsoth > 5" if variant == "altpre" else "df.hstallsoth < 0"]],
                     columns=["Description","Target","Expression"]).to_csv(configs/"alt_pre.csv",index=False)
    if variant == "lower_wins":
        settings["preprocessor"] = settings["PREPROCESSOR"]
        settings["PREPROCESSOR"] = {"SPEC":"absent", "DF":"df"}
    if variant == "annotate":
        settings["annotate_trips"] = {"SPEC":"after", "DF":"df"}
        pd.DataFrame([["parked","has_parking","df.parking_zone >= 0"]],
                     columns=["Description","Target","Expression"]).to_csv(configs/"after.csv",index=False)
    if variant.startswith("chunk"):
        settings["explicit_chunk"] = .28 if variant != "chunk_absolute" else 4.2
        if variant != "chunk_ignored": global_settings["chunk_training_mode"] = "explicit"
    if variant == "period": settings["TRIP_DEPARTURE_PERIOD"] = "depart"
    if variant == "sample_export":
        global_settings["want_dest_choice_sample_tables"] = True
        settings["DEST_CHOICE_SAMPLE_TABLE_NAME"] = "requested_samples"
        settings["PARKING_LOCATION_SAMPLE_TABLE_NAME"] = "parking_samples"
    write_yaml(configs/"settings.yaml",global_settings)
    write_yaml(configs/"parking_location_choice.yaml",settings)
    write_yaml(configs/"network_los.yaml",{"zone_system":1,"skim_time_periods":{
        "time_window":1440,"period_minutes":60,"periods":[0,6,12,24],"labels":["AM","MD","PM"]}})
    return arc


@contextmanager
def capture_math():
    old_eval, old_choices, old_eet = interact.eval_interaction_utilities, logit.make_choices, logit.make_choices_utility_based
    capture = {"utilities":[], "probabilities":[], "uniforms":[], "active_ids":[], "sample_ids":[], "chunk_sizes":[]}
    def evaluate(*args,**kwargs):
        result = old_eval(*args,**kwargs)
        capture["utilities"].extend(result[0].to_numpy().reshape(-1).tolist())
        capture["sample_ids"].extend(result[0].index.tolist())
        capture["chunk_sizes"].append(result[0].index.nunique())
        return result
    def choices(*args,**kwargs):
        result = old_choices(*args,**kwargs)
        capture["probabilities"].extend(args[1].to_numpy().reshape(-1).tolist())
        capture["uniforms"].extend(result[1].to_numpy().tolist())
        capture["active_ids"].extend(result[0].index.tolist())
        return result
    def eet(*args,**kwargs):
        result = old_eet(*args,**kwargs)
        capture["uniforms"].extend(result[1].to_numpy().astype(float).tolist())
        capture["active_ids"].extend(result[0].index.tolist())
        return result
    interact.eval_interaction_utilities, logit.make_choices, logit.make_choices_utility_based = evaluate,choices,eet
    try: yield capture
    finally: interact.eval_interaction_utilities, logit.make_choices, logit.make_choices_utility_based = old_eval,old_choices,old_eet


def run_case(out,name,seed,variant):
    folder = out/name
    arc = configure(folder,seed,variant)
    land,trips,tours,persons = tables(arc)
    if variant == "empty": trips = trips.iloc[:0]
    if variant == "filtered": trips["purpose"] = "home"
    if variant in ("nochoice", "nochoice_eet"):
        land[["hstallsoth","dstallsoth","mstallsoth"]] = 0.
    if variant == "onealt": land["is_parking_zone"] = land.index == 11
    if variant == "nanutility": land["hparkcost"] = np.nan
    if variant == "bad_filter": land["is_parking_zone"] = "yes"
    if variant == "duplicate": trips.index = pd.Index([17]*len(trips),name="trip_id")
    if variant == "sample_export":
        trips["purpose"] = "work"; trips["trip_mode"] = 1
    net_matrices = matrices()
    state = workflow.State.make_default(folder)
    state.rng().set_base_seed(seed)
    for key,frame in {"land_use":land,"trips":trips,"tours":tours,"persons":persons}.items():
        state.add_table(key,frame.copy())
        frame.to_parquet(folder/f"input_{key}.parquet")
    unique = trips.loc[~trips.index.duplicated()]
    state.rng().add_channel("trips",unique)
    net = network(state,land,net_matrices)
    net.los_settings = state.network_settings
    write_json(folder/"skims.json",{k:v.reshape(-1).tolist() for k,v in net_matrices.items()})
    record = {"seed":seed,"variant":variant,"synthetic_inputs":True,"shipped_spec":True}
    state.rng().begin_step("parking_location")
    try:
        settings = parking.ParkingLocationSettings.read_settings_file(state.filesystem,"parking_location_choice.yaml")
        merged = trips.join(tours,on="tour_id",rsuffix="_r")
        with capture_math() as math:
            parking.parking_location(state,trips.copy(),merged.copy(),land.copy(),net,model_settings=settings)
        result = state.get_dataframe("trips")
        result.to_parquet(folder/"after.parquet")
        record.update({"status":"ok","chooser_ids":result.index.tolist(),"choices":result[settings.ALT_DEST_COL_NAME].tolist(),"math":math})
        if len(unique): record["probe"] = state.rng().random_for_df(unique,n=2).reshape(-1).tolist()
    except Exception as error:
        record.update({"status":"error","error_type":type(error).__name__,"error":str(error)})
        if len(unique): record["error_probe"] = state.rng().random_for_df(unique,n=2).reshape(-1).tolist()
    finally: state.rng().end_step("parking_location")
    write_json(folder/"expected.json",record)
    print(f"{name}: {record['status']} {record.get('error_type','')}: {record.get('error','')[:180]}",flush=True)
    return record["status"]


def sparse_case(out,name,seed,eet):
    """Actual parking_destination_simulate on a deliberately ragged sample."""
    folder = out/name
    configure(folder,seed,"base")
    config = folder/"configs/settings.yaml"
    values = yaml.safe_load(config.read_text()); values["use_explicit_error_terms"] = eet
    write_yaml(config,values)
    land,trips,tours,persons = tables()
    state = workflow.State.make_default(folder)
    state.rng().set_base_seed(seed)
    for key,frame in {"land_use":land,"trips":trips,"tours":tours,"persons":persons}.items():
        state.add_table(key,frame.copy()); frame.to_parquet(folder/f"input_{key}.parquet")
    state.rng().add_channel("trips",trips)
    net_matrices = matrices(); net = network(state,land,net_matrices)
    net.los_settings = state.network_settings
    write_json(folder/"skims.json",{k:v.reshape(-1).tolist() for k,v in net_matrices.items()})
    settings = parking.ParkingLocationSettings.read_settings_file(state.filesystem,"parking_location_choice.yaml")
    selected = trips.sort_index().iloc[:6].copy()
    selected["ptype"] = 1; selected["activity_duration"] = 3.
    alt_positions = [[1,3],[0],[0,1,3],[3],[1,0],[0,3,1]]
    sample = pd.concat([land.iloc[pos].assign(parking_zone=land.index[pos]).set_axis(pd.Index([trip_id]*len(pos),name="trip_id")) for trip_id,pos in zip(selected.index,alt_positions)])
    # Force one no-choice row without changing the shipped specification.
    sample.loc[selected.index[2],["hstallsoth","dstallsoth","mstallsoth"]] = 0.
    selected.to_parquet(folder/"sparse_choosers.parquet"); sample.to_parquet(folder/"sparse_sample.parquet")
    skims = parking.wrap_skims(state,settings)
    local = {**state.get_global_constants(),**skims,"timeframe":"trip","PARKING":"parking_zone"}
    state.rng().begin_step("parking_location")
    with capture_math() as math:
        choices = parking.parking_destination_simulate(state,"no_segmentation",selected,sample,settings,skims,local,0,None,"parking_location",alts_context=logit.AltsContext.from_series(land.index))
    record = {"status":"ok","seed":seed,"sparse":True,"choices":choices.tolist(),"chooser_ids":choices.index.tolist(),"math":math,
              "probe":state.rng().random_for_df(trips,n=2).reshape(-1).tolist()}
    state.rng().end_step("parking_location")
    write_json(folder/"expected.json",record)
    print(f"{name}: ok",flush=True)
    return "ok"


def matrix_case(out,name,variant):
    """Run actual parking choices, then the unmodified upstream matrix writer."""
    folder = out/name
    arc = variant != "numeric"
    configure(folder,0,"arc" if arc else "base")
    settings_path = folder/"configs/settings.yaml"
    global_settings = yaml.safe_load(settings_path.read_text())
    global_settings["models"] = [] if variant == "neutral" else ["parking_location"]
    write_yaml(settings_path,global_settings)
    pd.DataFrame([
        ["all trips","all_trips","1"],
        ["drive trips","auto_trips","df.trip_mode.isin(['DRIVEALONEFREE', 'DRIVEALONEPAY', 'SHARED2FREE', 'SHARED2PAY', 'SHARED3FREE', 'SHARED3PAY'])"],
        ["AM trips","am_trips","df.depart <= 12"],
        ["true origin","annotated_origin","df.origin"],
        ["true destination","annotated_destination","df.destination"],
    ],columns=["Description","Target","Expression"]).to_csv(folder/"configs/matrix_pre.csv",index=False)
    matrix_settings = {"SAVE_TRIPS_TABLE":variant == "save", "HH_EXPANSION_WEIGHT_COL":"sample_rate",
        "preprocessor":{"SPEC":"matrix_pre","DF":"df"},
        "MATRICES":[{"file_name":"parking_trips.omx","tables":[
            {"name":"ALL","data_field":"all_trips"},
            {"name":"AUTO","data_field":"auto_trips"},
            {"name":"AM","data_field":"am_trips"},
            {"name":"TRUE_OD","data_field":"all_trips","origin":"annotated_origin","destination":"annotated_destination"},
            {"name":"PARK_ORIGIN","data_field":"all_trips","origin":"origin_parking_zone"},
        ]}]}
    write_yaml(folder/"configs/write_trip_matrices.yaml",matrix_settings)
    land,trips,tours,persons = tables(arc)
    i = np.arange(len(trips))
    trips["tour_id"] = 700+(i%4 if variant == "interleaved" else i//3)
    if variant == "original": land["_original_zone_id"] = land.index.to_numpy()*10
    households = pd.DataFrame({"sample_rate":[.5,.25,.5,.25]},index=pd.Index([100,101,102,103],name="household_id"))
    state = workflow.State.make_default(folder)
    state.rng().set_base_seed(0)
    for key,frame in {"land_use":land,"trips":trips,"tours":tours,"persons":persons,"households":households}.items(): state.add_table(key,frame.copy())
    state.rng().add_channel("trips",trips)
    skim_matrices = matrices(); net = network(state,land,skim_matrices); net.los_settings = state.network_settings
    write_json(folder/"skims.json",{k:v.reshape(-1).tolist() for k,v in skim_matrices.items()})
    settings = parking.ParkingLocationSettings.read_settings_file(state.filesystem,"parking_location_choice.yaml")
    state.rng().begin_step("parking_location")
    parking.parking_location(state,trips.copy(),trips.join(tours,on="tour_id"),land.copy(),net,model_settings=settings)
    state.rng().end_step("parking_location")
    trips = state.get_dataframe("trips").copy()
    if variant == "neutral":
        # A disabled parking model must not require its settings file, even
        # when an input table happens to contain prior parking choices.
        (folder/"configs/parking_location_choice.yaml").unlink()
    if variant == "custom":
        trips.rename(columns={settings.ALT_DEST_COL_NAME:"remote_park"},inplace=True)
        raw = yaml.safe_load((folder/"configs/parking_location_choice.yaml").read_text())
        raw["ALT_DEST_COL_NAME"] = "remote_park"
        write_yaml(folder/"configs/parking_location_choice.yaml",raw)
        state.add_table("trips",trips.copy())
    for key,frame in {"land_use":land,"trips":trips,"tours":tours,"persons":persons,"households":households}.items(): frame.to_parquet(folder/f"input_{key}.parquet")
    old_write = trip_matrices.write_matrices
    def capture_write(*args,**kwargs):
        kwargs["trips_df"].to_parquet(folder/"adjusted_matrix_trips.parquet")
        return old_write(*args,**kwargs)
    trip_matrices.write_matrices = capture_write
    try:
        state.rng().begin_step("write_trip_matrices")
        trip_matrices.write_trip_matrices(state,net,trips.copy())
        probe = state.rng().random_for_df(trips,n=2).reshape(-1).tolist()
        state.rng().end_step("write_trip_matrices")
    finally: trip_matrices.write_matrices = old_write
    state.get_dataframe("trips").to_parquet(folder/"after_matrix.parquet")
    path = folder/"output/parking_trips.omx"
    with omx.open_file(str(path),"r") as file:
        mapping = file.list_mappings()[0]
        zones = [int(z) for z,pos in sorted(file.mapping(mapping).items(),key=lambda item:item[1])]
        record = {"status":"ok","variant":variant,"probe":probe,"files":[{
            "file_name":"parking_trips.omx","mapping_name":mapping,"zones":zones,
            "matrices":{n:file[n][:].reshape(-1).tolist() for n in file.list_matrices()}}]}
    write_json(folder/"expected.json",record)
    print(f"{name}: ok (actual parking and matrix workflows)",flush=True)
    return "ok"


def main():
    parser = argparse.ArgumentParser(); parser.add_argument("--out",type=Path,default=ROOT/"fixtures/parking_location")
    args = parser.parse_args(); out = args.out.resolve(); out.mkdir(parents=True,exist_ok=True)
    pin = subprocess.check_output(["git","-C",str(UPSTREAM),"rev-parse","HEAD"],text=True).strip()
    assert pin == PIN and activitysim.__version__ == "1.6.0", (pin,activitysim.__version__)
    cases = [("base0",0,"base"),("base1",1,"base"),("arc0",0,"arc"),("arc1",1,"arc"),
             *[(v,0,v) for v in ["eet","nochoice_eet","nochoice","filtered","empty","onealt","listpre","altpre","lower_wins","annotate","period","chunk","chunk_absolute","chunk_ignored","sample_export",
                                    "raw","arcraw","unknown","bad_spec","missing_coeff","wrong_segment","emptyalts","nanutility","bad_filter","duplicate"]]]
    manifest = {"source":"ActivitySim 1.6.0","commit":pin,"synthetic_inputs":True,"coefficients":"unchanged shipped coefficients",
                "cases":{n:run_case(out,n,s,v) for n,s,v in cases},
                "unsupported_native":["sample_export"],
                "sources":{str(p.relative_to(UPSTREAM)):hashlib.sha256(p.read_bytes()).hexdigest() for p in [
                    UPSTREAM/"activitysim/abm/models/parking_location_choice.py",
                    UPSTREAM/"activitysim/core/interaction_sample_simulate.py",
                    UPSTREAM/"activitysim/examples/prototype_arc/configs/parking_location_choice.csv",
                    UPSTREAM/"test/parking_location/configs/parking_location_choice.csv",
                    UPSTREAM/"activitysim/examples/prototype_arc/configs/parking_location_choice_coeffs.csv",
                    UPSTREAM/"test/parking_location/configs/parking_location_choice_coeffs.csv",
                    UPSTREAM/"activitysim/examples/prototype_arc/configs/parking_location_choice_annotate_trips_preprocessor.csv",
                    UPSTREAM/"test/parking_location/configs/parking_location_choice_annotate_trips_preprocessor.csv",
                    UPSTREAM/"activitysim/examples/prototype_arc/configs/parking_location_choice.yaml",
                    UPSTREAM/"test/parking_location/configs/parking_location_choice.yaml"]}}
    for n,s,eet in [("sparse0",0,False),("sparse1",1,False),("sparse_eet",0,True)]: manifest["cases"][n] = sparse_case(out,n,s,eet)
    for variant in ["parking","neutral","save","numeric","interleaved","original","custom"]:
        name = f"matrix_{variant}"
        manifest["cases"][name] = matrix_case(out,name,variant)
    source = UPSTREAM/"activitysim/abm/models/trip_matrices.py"
    manifest["sources"][str(source.relative_to(UPSTREAM))] = hashlib.sha256(source.read_bytes()).hexdigest()
    failures = {"raw","arcraw","unknown","bad_spec","missing_coeff","wrong_segment","emptyalts","nanutility","bad_filter","duplicate"}
    assert all(status == ("error" if name in failures else "ok") for name,status in manifest["cases"].items()), manifest["cases"]
    write_json(out/"manifest.json",manifest)


if __name__ == "__main__": main()
