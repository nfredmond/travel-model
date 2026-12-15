"""Capture ActivitySim's prototype population, destination samples and accessibility.

Use the pinned Python environment and --out fixtures/disaggregate_accessibility.
The published MTC extended test supplies the templates and specifications.
Variants change inputs only. Wrappers record actual return values before
ActivitySim merges or drops the intermediate data. No model is replaced.
"""

from __future__ import annotations

import argparse
from contextlib import ExitStack, contextmanager
import gc
import hashlib
import importlib
import json
import logging
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch

import activitysim
import activitysim.abm
from activitysim.core import workflow
import numpy as np
import pandas as pd
import yaml

PIN = "8ca6741c83e44e70fbfe718cb91066dece989805"
PACKAGE = Path(activitysim.__file__).resolve().parent
MTC = PACKAGE / "examples/prototype_mtc"
EXT = PACKAGE / "examples/prototype_mtc_extended"
INIT = "initialize_proto_population"
ACCESS = "compute_disaggregate_accessibility"
TRANSFER = "initialize_households"
LABEL = "disaggregate_accessibility.yaml"
SOURCES = {
    "test": EXT / "test/configs",
    "extended": EXT / "configs",
    "base": MTC / "configs",
}
SUCCESS = {
    "published": {"chain": True},
    "published_shadow": {"shadow": True, "chain": True},
    "seed1_shadow": {"seed": 1, "shadow": True},
    "students": {"students": True},
    "all_destinations": {"dest": 0, "students": True},
    "short_sample": {"dest": 1, "seed": 677},
    "weighted": {"orig": 0.32, "dest": 4, "weight_seed": 6},
    "partial_transfer": {"orig": 17, "dest": 2, "weight_seed": 3, "partial": True},
    "product": {"product": True},
    "product_reordered": {"product": True, "reorder": True, "orig": 0.32, "weight_seed": 6, "dest": 3},
}
BAD = {
    "no_household_match": (INIT, "AssertionError", "households/persons templates"),
    "no_person_match": (INIT, "AssertionError", "persons/tours templates"),
    "missing_weight": (INIT, "KeyError", "absent_weight"),
    "missing_join": (TRANSFER, "KeyError", "absent_category"),
    "product_bad_join": (INIT, "KeyError", "absent_person_key"),
    "product_bad_filter": (INIT, "AttributeError", "absent_field"),
}


def sha(file):
    return hashlib.sha256(file.read_bytes()).hexdigest()


def write_frame(folder, name, frame):
    """The index sometimes appears a second time in the data columns."""
    data = frame.rename_axis("__row_id").reset_index()
    data.to_parquet(folder / f"{name}.parquet", index=False)
    return {"name": name, "index": frame.index.name or "", "rows": len(frame)}


def prepare(folder, case, opts):
    override = folder / "override"
    override.mkdir(exist_ok=True)
    settings = {"inherit_settings": True, "rng_base_seed": opts.get("seed", 0),
                "use_shadow_pricing": opts.get("shadow", False)}
    (override / "settings.yaml").write_text(yaml.safe_dump(settings), encoding="utf-8")
    config = yaml.safe_load((EXT / "configs" / LABEL).read_text(encoding="utf-8"))
    for key, field in (("dest", "DESTINATION_SAMPLE_SIZE"), ("orig", "ORIGIN_SAMPLE_SIZE"),
                       ("weight_seed", "BASE_RANDOM_SEED")):
        if key in opts:
            config[field] = opts[key]
    if opts.get("partial"):
        config["MERGE_ON"]["by"].append("age")
        config["KEEP_COLS"] = ["shopping_accessibility", "workplace_location_accessibility"]
    if opts.get("product") or case.startswith("product_"):
        # Activate the alternative CREATE_TABLES definition included as
        # comments in the published example. Keep the filter expression.
        text = (EXT / "configs" / LABEL).read_text(encoding="utf-8")
        example = text[text.index("# CREATE_TABLES:"):text.index("# Merge on variables")]
        product = yaml.safe_load("\n".join(line.removeprefix("#") for line in example.splitlines()))
        config["FROM_TEMPLATES"] = False
        config.update(product)
        definition = config["CREATE_TABLES"]
        if opts.get("reorder"):
            definition["PROTO_PERSONS"]["VARIABLES"]["pnum"] = [2, 1]
            definition["PROTO_HOUSEHOLDS"]["VARIABLES"]["veh"] = [2, 0, 1]
            definition["PROTO_TOURS"]["VARIABLES"]["purpose"] = [3, 1, 2]
        if case == "product_bad_join":
            definition["PROTO_TOURS"]["JOIN_ON"] = {"person_num": "absent_person_key"}
        if case == "product_bad_filter":
            definition["PROTO_TOURS"]["filter_rows"] = ["df.absent_field > 0"]
    if case == "missing_weight":
        config["ORIGIN_WEIGHTING_COLUMN"] = "absent_weight"
    if case == "missing_join":
        config["MERGE_ON"]["by"].append("absent_category")
    if case not in ("published", "published_shadow", "seed1_shadow"):
        (override / LABEL).write_text(yaml.safe_dump(config, sort_keys=False), encoding="utf-8")
    for name in ("persons", "tours"):
        filename = f"proto_{name}_template.csv"
        frame = pd.read_csv(EXT / "configs" / filename)
        if name == "persons" and opts.get("students"):
            # The published templates include no students. Include each school
            # segment and an employed student to exercise the shared RNG channel.
            frame.loc[:3, ["age", "ptype", "pstudent", "pemploy"]] = [
                (9, 7, 1, 3), (17, 6, 1, 3), (19, 3, 2, 3), (23, 3, 2, 2)]
        elif case == "no_household_match" and name == "persons":
            frame = frame[frame.proto_household_id != 1]
        elif case == "no_person_match" and name == "tours":
            frame = frame[frame.proto_person_id != 1]
        else:
            continue
        frame.to_csv(override / filename, index=False)
    return settings


@contextmanager
def capture(state, folder, result):
    """Record full samples, the actual uniforms and offsets before channel removal."""
    rng = state.get_rn_generator()
    original_random = rng.random_for_df
    original_drop = rng.drop_channel

    def random(df, n=1):
        draws = original_random(df, n)
        if df.index.name in ("proto_person_id", "proto_tour_id"):
            tag = f"draws_{len(result['uniforms'])}"
            values = np.ascontiguousarray(draws, dtype=np.float64).reshape(len(df), n)
            frame = pd.DataFrame(values.view(np.int64), index=df.index,
                                 columns=[str(i) for i in range(n)])
            result["uniforms"].append(write_frame(folder, tag, frame))
        return draws

    def drop(channel_name):
        if channel_name.startswith("proto_"):
            found = rng.channels[channel_name].row_states[["offset"]].astype("int64")
            result["offsets"].append(write_frame(folder, "offsets_" + channel_name, found))
        return original_drop(channel_name)

    def tap(function, kind):
        def write_sample(*args, **kwargs):
            sample = function(*args, **kwargs)
            name = f"sample_{kind}_{args[1]}"
            result["samples"].append(write_frame(folder, name, sample))
            return sample
        return write_sample

    with ExitStack() as stack:
        stack.enter_context(patch.object(rng, "random_for_df", random))
        stack.enter_context(patch.object(rng, "drop_channel", drop))
        for module, kind in (("location_choice", "location"), ("util.tour_destination", "destination")):
            mod = importlib.import_module("activitysim.abm.models." + module)
            name = f"run_{kind}_logsums"
            stack.enter_context(patch.object(mod, name, tap(getattr(mod, name), kind)))
        yield



@contextmanager
def capture_transfer(folder, result):
    module = importlib.import_module("activitysim.abm.tables.disaggregate_accessibility")
    original = module.find_nearest_accessibility_zone

    def transfer(*args, **kwargs):
        matches = original(*args, **kwargs)
        keys = ["home_zone_id", "nearest_accessibility_zone_id", "auto_ownership",
                "income_segment", "age"]
        result["matches"] = write_frame(folder, "matches", matches[keys])
        return matches

    with patch.object(module, "find_nearest_accessibility_zone", transfer):
        yield


def extended_chain(state, folder, result, output):
    """Continue through trip simulation and all published output steps."""
    from build_fixtures import SE_SIDE_TABLES, normalize_side_tables
    from export_trip_matrices import export_file
    steps = list(state.settings.models)
    assert len(steps) == 39 and steps[4] == TRANSFER and steps[-1] == "write_tables"
    for step in steps[5:]:
        print("  Extended model", step, flush=True)
        state.run.by_name(step)
    normalized = output / "escort_copies"
    normalize_side_tables(output / "pipeline.parquetpipeline", normalized)
    inventory = state.checkpoint.get_inventory()
    records = []
    for _, row in inventory.iterrows():
        step = row["checkpoint_name"]
        path = folder / "checkpoints" / step
        written = []
        for name, version in row.items():
            if name in ("checkpoint_name", "timestamp") or version != step:
                continue
            # The first three checkpoints have their own detailed captures.
            if step in (INIT, ACCESS):
                continue
            if name in SE_SIDE_TABLES:
                frame = pd.read_parquet(normalized / name / f"{step}.parquet")
            else:
                frame = state.checkpoint.load_dataframe(name, step)
            path.mkdir(parents=True, exist_ok=True)
            written.append(write_frame(path, name, frame))
        records.append({"step": step, "tables": written})
    assert [r["step"] for r in records] == steps
    result["chain"] = records
    result["matrices"] = [export_file(file, folder / "trip_matrices")
                          for file in sorted(output.glob("trips_*.omx"))]
    assert len(result["matrices"]) == 5
    result["used_skims"] = sorted(map(str, state.get_injectable("skim_dict").get_skim_usage()))
    for name in ("data_dict.csv", "data_dict.txt", "skim_usage.txt"):
        shutil.copyfile(output / name, folder / name)
    for name in ("trips", "vehicles", "proto_disaggregate_accessibility"):
        file = f"final_{name}.csv"
        shutil.copyfile(output / file, folder / file)
        suffix = "-shadowpriced" if state.settings.use_shadow_pricing and name != "vehicles" else ""
        ref = pd.read_csv(EXT / f"test/regress/final_{name}{suffix}.csv")
        actual = pd.read_csv(folder / file)
        assert set(ref.columns) == set(actual.columns)
        pd.testing.assert_frame_equal(actual[ref.columns], ref, check_dtype=False,
                                      check_categorical=False, atol=1e-8, rtol=1e-6)


def one(work, case, settings, out):
    folder = out / case
    folder.mkdir(exist_ok=True)
    inputs = prepare(folder, case, settings)
    dirs = [folder / "override", *(out / sub for sub in SOURCES)]
    result = {"id": case, "settings": inputs, "variants": settings, "steps": [],
              "uniforms": [], "samples": [], "offsets": []}
    output = work / case
    output.mkdir()
    state = workflow.State.make_default(
        work, configs_dir=list(map(str, dirs)), data_dir=[str(work / "data")],
        output_dir=str(output))
    state.filesystem.data_model_dir = (work / "data_model",)
    assert state.settings.rng_base_seed == inputs["rng_base_seed"]
    assert state.settings.use_shadow_pricing is inputs["use_shadow_pricing"]
    assert state.settings.households_sample_size == 10
    for name in ("input_checker", INIT, ACCESS, "initialize_landuse", TRANSFER):
        try:
            with ExitStack() as stack:
                if name == ACCESS:
                    stack.enter_context(capture(state, folder, result))
                if name == TRANSFER:
                    stack.enter_context(capture_transfer(folder, result))
                state.run.by_name(name)
        except Exception as exc:
            if case not in BAD:
                raise
            target, error, why = BAD[case]
            if name != target or type(exc).__name__ != error or why not in str(exc):
                raise
            result["reject"] = {"step": name, "error": error, "reason": why}
            return result
        frames = []
        if name == INIT:
            frames = ["land_use", "accessibility", "proto_households", "proto_persons",
                      "proto_tours", "proto_persons_merged", "workplace_destination_size",
                      "school_destination_size"]
        if name == ACCESS:
            frames = [key for key in state.existing_table_status if key.endswith("_accessibility")]
            assert "proto_disaggregate_accessibility" in frames
            assert len(result["samples"]) >= 6
            assert len(result["offsets"]) == 3
            assert bool(result["uniforms"]) == (settings.get("dest") != 0)
            assert ("school_location_accessibility" in frames) == bool(settings.get("students"))
        if name == TRANSFER:
            frames = ["persons", "households", "disaggregate_accessibility", "persons_merged"]
        if frames:
            tables = [write_frame(folder, key, state.get_dataframe(key)) for key in frames]
            result["steps"].append({"name": name, "tables": tables,
                                    "channels": list(state.get_rn_generator().channels)})
    assert case not in BAD, f"ActivitySim unexpectedly accepted {case}"
    if case == "published":
        # Independent of the captures, ask the source project's own test file
        # to confirm the extended example before comparing Rust results.
        ref = pd.read_csv(EXT / "test/regress/final_proto_disaggregate_accessibility.csv",
                          index_col="proto_person_id")
        actual = state.get_dataframe("proto_disaggregate_accessibility")
        pd.testing.assert_frame_equal(actual[ref.columns], ref, check_dtype=False,
                                      check_categorical=False, atol=1e-8, rtol=1e-6)
        result["published_columns"] = len(ref.columns)
    if settings.get("partial"):
        merged = state.get_dataframe("disaggregate_accessibility")
        assert merged.isna().any().any() and merged.notna().any().any()
    if settings.get("chain"):
        extended_chain(state, folder, result, output)
    state.close_open_files()
    return result


def capture_workflows(out):
    version = subprocess.check_output(
        ["git", "-C", str(PACKAGE), "rev-parse", "HEAD"], text=True).strip()
    if version != PIN or activitysim.__version__ != "1.6.0":
        raise RuntimeError(f"Expected ActivitySim 1.6.0 at {PIN}")
    out.mkdir(parents=True, exist_ok=True)
    (out / "data").mkdir()
    roadway = MTC / "data/example_hwy_data.csv"
    shutil.copyfile(roadway, out / "data" / roadway.name)
    manifest = {"commit": version, "cases": [], "configs": {}, "highway_sha256": sha(roadway)}
    with TemporaryDirectory(prefix="tm-accessibility-") as temp:
        work = Path(temp)
        for src, sub in ((MTC / "data", "data"), (EXT / "data_model", "data_model")):
            shutil.copytree(src, work / sub, ignore=shutil.ignore_patterns("__pycache__"))
        for sub, source in SOURCES.items():
            shutil.copytree(source, out / sub, dirs_exist_ok=True)
            for path in source.rglob("*"):
                if path.is_file():
                    manifest["configs"][f"{sub}/{path.relative_to(source).as_posix()}"] = sha(path)
        sys.path.insert(0, str(work / "data_model"))
        initial = os.getcwd()
        try:
            os.chdir(work)
            for name, opts in {**SUCCESS, **dict.fromkeys(BAD, {})}.items():
                print(f"Extended accessibility case {name}", flush=True)
                manifest["cases"].append(one(work, name, opts, out))
        finally:
            os.chdir(initial)
            sys.path.pop(0)
            # Input checker logging keeps a handle to each temporary
            # input_checker.log open on Windows until process shutdown.
            logging.shutdown()
            gc.collect()
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"Captured {len(SUCCESS)} workflows and {len(BAD)} reference failures")


def build(out):
    # ActivitySim resolves the first matching override. Generate in empty
    # directories so a stale override can never change the reference run.
    out.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(prefix="tm-disagg-build-", dir=out.parent) as temporary:
        stage = Path(temporary)
        capture_workflows(stage)
        existing = {p.relative_to(out) for p in out.rglob("*") if p.is_file()}
        files = {p.relative_to(stage) for p in stage.rglob("*") if p.is_file()}
        if stale := existing - files:
            raise RuntimeError(f"Unexpected old fixtures in {out}, use a clean directory: {sorted(stale)[:4]}")
        # Install the manifest last. An interrupted rebuild cannot be
        # mistaken for a successful run by the verification script.
        for path in sorted(files, key=lambda p: (p.name == "manifest.json", p)):
            (out / path).parent.mkdir(parents=True, exist_ok=True)
            os.replace(stage / path, out / path)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, type=Path)
    build(parser.parse_args().out.resolve())
