"""Run ActivitySim 1.6.0 output steps on small, deliberately unordered inputs.

The independent oracle is State.run.by_name, including its actual checkpoint
store. A row contains a zone identifier above 2**53. Never pass it through
floating point when capturing the expected result. No upstream model edits.
"""

from __future__ import annotations

import argparse
import gc
import json
import logging
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory

import activitysim
import activitysim.abm
from activitysim.core import workflow
from activitysim.core.configuration.network import NetworkSettings
import pandas as pd
import yaml

from build_disaggregate_fixtures import PACKAGE, PIN, MTC

DICT = "write_data_dictionary"
TABLES = "write_tables"
NO_DICT = {"txt_format": None, "csv_format": ""}
INCLUDE = {"action": "include"}


def table(name, index, ids, **columns):
    return {"name": name, "index": index, "ids": ids, "fields": list(columns), "columns": columns}


def data():
    # Positional source of the decode map is intentionally not in ID order.
    zones = table("districts", "zone_id", [2, 0, 1],
                  _original_zone_id=[9007199254740993, 106, 350],
                  district=["Bay, West", 'Long "name"', "Café #1"],
                  zone_type=[1, 0, 2])
    households = table("households", "household_id", [90, 30, 60],
                       home_zone_id=[0, 1, 2], adults=[2, 1, 1])
    persons = table("persons", "person_id", [3, 1, 2, 4],
                    household_id=[90, 30, 30, 60], zone=[0, -1, 2, 1],
                    departure=[5, 0, 2, 3], strings=["", "0", None, "a\nb"],
                    optional=[None, -1.0, 1.0, 2.0], available=[True, False, False, True])
    links = table("transfers", "transfer_id", [100, 40, 20, 50, 10],
                  person_id=[3, 2, 1, 4, 2], household_id=[90, 30, 30, 60, 30],
                  dollars=[0.1, 400.0, -0.1, 3.875, 9.25])
    later = table("persons", "person_id", persons["ids"], **persons["columns"],
                  assigned=[2, 1, 2, 0], travel_mode=["bus", "bike", "auto", "walk"])
    return {"original": [zones, households, persons, links], "changed": [later]}


def selected(name, **decode):
    return {"tablename": name, "decode_columns": decode}


def include(*tables, **options):
    return {**INCLUDE, "tables": list(tables), **options}


def people(**decode):
    return include(selected("persons", **decode))


def cases():
    return {
        "no_output": {},
        "null_output": {"tables": None, "reject": "ValidationError"},
        "empty_list": {"tables": include()},
        "all_tables": {"tables": INCLUDE},
        "skip": {"tables": {"action": "skip", "tables": ["persons", "absent"], "prefix": ""}},
        "unknown": {"tables": include("absent", "persons", prefix="test_")},
        "sorted": {"tables": {**INCLUDE, "sort": True}},
        "recode_off": {"tables": people(zone="bad.specification"), "recode": False},
        "recode": {"tables": include(
            selected("households", home_zone_id="districts.zone_id"),
            selected("persons", departure="time_period", assigned="districts.district",
                     zone="nonnegative | districts.zone_id",
                     optional="nullable_nonnegative | districts.zone_type"),
            selected("districts", zone_id="districts.zone_id"), sort=True)},
        "local_map": {"tables": include(selected("districts", zone_id="zone_id"), sort=True)},
        "bare_index": {"tables": people(zone="districts.zone_type", assigned="persons.person_id")},
        "absent_column": {"tables": people(absent="districts.zone_id")},
        "checkpoint_inventory": {"tables": include("checkpoints", "households")},
        "dictionary": {"dictionary": {"tables": ["persons", "absent", "households", "districts"]}},
        "dictionary_all": {"dictionary": {}},
        "dictionary_csv": {"dictionary": {"txt_format": "", "csv_format": "schema.csv"}},
        "dictionary_text": {"dictionary": {"txt_format": "fields.txt", "csv_format": False}},
        "dictionary_small": {"dictionary": {"tables": ["households"]}},
        "bad_filter": {"tables": people(zone="positive | districts.zone_id"), "reject": "ValueError"},
        "bad_field": {"tables": people(zone="districts.missing"), "reject": "KeyError"},
        "bad_table": {"tables": people(zone="absent.zone_id"), "reject": "ValueError"},
        "bad_period_field": {"tables": people(absent="time_period"), "reject": "KeyError"},
        "missing_code": {"tables": people(optional="districts.zone_id"), "reject": "IntCastingNaNError"},
        "large_code": {"tables": people(departure="districts.zone_id"), "reject": "IndexError"},
        "missing_dictionary": {"dictionary": {"tables": ["absent"]}, "reject": "ValueError"},
        "bad_action": {"tables": {"action": "write", "tables": ["persons"]}, "reject": "TypeError"},
        "missing_skip": {"tables": {"action": "skip"}, "reject": "TypeError"},
    }


def frame(item):
    return pd.DataFrame(item["columns"], index=pd.Index(item["ids"], name=item["index"]))


def capture(root, work, name, case, inputs):
    step = DICT if "dictionary" in case else TABLES
    folder = root / name
    folder.mkdir()
    settings = {"models": [step], "sharrow": False, "checkpoints": True,
                "recode_pipeline_columns": case.get("recode", True)}
    if "tables" in case:
        settings["output_tables"] = case["tables"]
    (folder / "settings.yaml").write_text(yaml.safe_dump(settings, sort_keys=False), encoding="utf-8")
    (folder / "write_data_dictionary.yaml").write_text(
        yaml.safe_dump(case.get("dictionary", NO_DICT), sort_keys=False), encoding="utf-8")
    out = work / name
    out.mkdir()
    try:
        state = workflow.State.make_default(work, configs_dir=[str(folder), str(root)],
                                            data_dir=[str(work)], output_dir=str(out))
    except Exception as exc:
        if case.get("reject") == type(exc).__name__ == "ValidationError" and "output_tables" in str(exc):
            return {"name": name, "step": step, "files": [], "reject": "ValidationError"}
        raise
    state.network_settings = NetworkSettings.read_settings_file(state.filesystem, "network_los.yaml")
    for checkpoint, tables in inputs.items():
        for item in tables:
            df = frame(item)
            state.add_table(item["name"], df)
            if item["name"] in ("households", "persons"):
                state.tracing.register_traceable_table(item["name"], df)
        state.checkpoint.add(checkpoint)
    before = {key: state.get_dataframe(key).copy(deep=True) for key in state.registered_tables()}
    assert list(before) == ["districts", "households", "persons", "transfers"]
    result = {"name": name, "step": step, "files": []}
    try:
        state.run.by_name(step)
    except Exception as exc:
        if type(exc).__name__ != case.get("reject"):
            raise
        result["reject"] = type(exc).__name__
    else:
        assert not case.get("reject"), f"{name} was accepted"
        for f in sorted(out.iterdir()):
            # The runner writes process memory telemetry apart from both output steps.
            if f.name == "mem.csv" or f.suffix not in (".csv", ".txt"):
                continue
            if f.name == "final_checkpoints.csv":
                # Exclude actual wall time. Preserve the Arrow representation,
                # record count, checkpoint order, field order and every version.
                text, count = re.subn(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.(\d{6,9})",
                                      lambda m: "2000-01-01 00:00:00." + "0" * len(m[1]),
                                      f.read_text(encoding="utf-8"))
                assert count == 2
                (folder / f.name).write_text(text, encoding="utf-8")
            else:
                shutil.copyfile(f, folder / f.name)
            result["files"].append(f.name)
    for key, prior in before.items():
        pd.testing.assert_frame_equal(state.get_dataframe(key), prior, check_exact=True)
    state.close_pipeline()
    return result


def build(out):
    commit = subprocess.check_output(["git", "-C", str(PACKAGE), "rev-parse", "HEAD"], text=True).strip()
    if commit != PIN or activitysim.__version__ != "1.6.0":
        raise RuntimeError("Wrong ActivitySim checkout")
    out.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(prefix="tm-output-fixture-", dir=out.parent) as temporary:
        root = Path(temporary)
        shutil.copyfile(MTC / "configs/network_los.yaml", root / "network_los.yaml")
        inputs = data()
        manifest = {"commit": commit, "inputs": inputs, "cases": []}
        with TemporaryDirectory(prefix="tm-output-work-") as work:
            try:
                for name, case in cases().items():
                    print("ActivitySim output", name, flush=True)
                    manifest["cases"].append(capture(root, Path(work), name, case, inputs))
            finally:
                logging.shutdown()
                gc.collect()
        (root / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
        generated = {f.relative_to(root) for f in root.rglob("*") if f.is_file()}
        old = {f.relative_to(out) for f in out.rglob("*") if f.is_file()}
        if old - generated:
            raise RuntimeError(f"Found stale output fixtures in {out}, rebuild in a fresh folder")
        for relative in sorted(generated, key=lambda p: (p.name == "manifest.json", p)):
            (out / relative).parent.mkdir(exist_ok=True, parents=True)
            os.replace(root / relative, out / relative)
    print("Captured", len(manifest["cases"]), "cases")


if __name__ == "__main__":
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--out", type=Path, required=True)
    build(args.parse_args().out.resolve())
