"""Run the pinned, unmodified ActivitySim 1.6.0 extended input checks.

reference/upstream/activitysim/.venv/Scripts/python.exe reference/activitysim/build_input_checker_fixtures.py --out fixtures/input_checker

This independent fixture set never updates the shared prototype_mtc manifest.
Discrete outcomes use the existing exact boolean/integer parity criterion.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib
import json
import logging
import re
from pathlib import Path
import subprocess
import sys

import activitysim
import numpy as np
import pandas as pd
import yaml

ROOT = Path(__file__).resolve().parents[2]
UPSTREAM = ROOT / "reference/upstream/activitysim"
PIN = "8ca6741c83e44e70fbfe718cb91066dece989805"
EXAMPLE = UPSTREAM / "activitysim/examples/prototype_mtc_extended"


def baseline():
    # Ordinary row labels exercise upstream's household-ID reindex behavior.
    return {
        "households": pd.DataFrame(dict(household_id=[1, 2], home_zone_id=[0, 1],
            hhsize=[2, 1], income=[0, 90000], auto_ownership=[0, 6], HHT=[0, 7],
            num_workers=[1, 0])),
        "persons": pd.DataFrame(dict(person_id=[0, 1, 2], household_id=[1, 1, 2],
            age=[18, 5, 100], sex=[1, 2, 3], ptype=[1, 8, 5], pemploy=[1, 4, 3])),
        "land_use": pd.DataFrame(dict(zone_id=[0, 1], DISTRICT=[0, 1], SD=[0, 1],
            county_id=[1, 9], area_type=[0, 5], TOTHH=[1, 1], TOTPOP=[2, 1],
            TOTEMP=[0, 6], RETEMPN=[0, 1], FPSEMPN=[0, 1], HEREMPN=[0, 1],
            OTHEMPN=[0, 1], AGREMPN=[0, 1], MWTEMPN=[0, 1]))}


def cases():
    yield "valid_boundaries", baseline()
    tables = baseline()
    for t in tables.values():
        t.drop(t.index, inplace=True)
    yield "empty", tables
    for table, column, values in [
        ("households", "household_id", [0, -1]),
        ("households", "home_zone_id", [-1, 999]),
        ("households", "hhsize", [0, -1, 3]),
        ("households", "income", [-1]),
        ("households", "auto_ownership", [-1, 7]),
        ("households", "HHT", [-1, 8]),
        ("households", "num_workers", [2]),
        ("persons", "person_id", [-1]),
        ("persons", "household_id", [999]),
        ("persons", "age", [-1, 101, 17]),
        ("persons", "sex", [0, 4]),
        ("persons", "ptype", [0, 9, 2, 3, 4, 5, 6, 7, 8]),
        ("land_use", "county_id", [0, 10]),
        ("land_use", "area_type", [-1, 6]),
        ("land_use", "TOTHH", [-1, 2]),
        ("land_use", "TOTPOP", [3]),
        ("land_use", "TOTEMP", [-1, 1]),
    ] + [("land_use", c, [-1]) for c in
         ["zone_id", "DISTRICT", "SD", "RETEMPN", "FPSEMPN", "HEREMPN", "OTHEMPN", "AGREMPN", "MWTEMPN"]]:
        for value in values:
            tables = baseline()
            tables[table].loc[0, column] = value
            yield f"{table}_{column}_{value}", tables
    for table, column in [("households", "household_id"), ("persons", "person_id"), ("land_use", "zone_id")]:
        tables = baseline()
        tables[table].loc[1, column] = tables[table].loc[0, column]
        yield f"duplicate_{table}", tables
    for table, columns in {"households": ["income", "num_workers", "home_zone_id"],
                           "persons": ["age", "pemploy", "household_id"],
                           "land_use": ["TOTEMP", "TOTPOP", "zone_id"]}.items():
        for column in columns:
            tables = baseline()
            tables[table].drop(columns=column, inplace=True)
            yield f"missing_{table}_{column}", tables
    already_missing = {("households", c) for c in ["income", "num_workers", "home_zone_id"]} | {("persons", c) for c in ["age", "pemploy", "household_id"]} | {("land_use", c) for c in ["TOTEMP", "TOTPOP", "zone_id"]}
    for table, df in baseline().items():
        for column in df:
            if (table, column) not in already_missing:
                tables = baseline()
                tables[table].drop(columns=column, inplace=True)
                yield f"missing_{table}_{column}", tables
    for dtype in ["float64", "int32", "object"]:
        tables = baseline()
        tables["persons"]["age"] = tables["persons"]["age"].astype(dtype)
        if dtype == "object":
            tables["persons"]["age"] = ["bad", "5", "100"]
        yield f"age_dtype_{dtype}", tables
    tables = baseline()
    tables["persons"]["age"] = [np.nan, 5, 100]
    yield "null_age", tables
    tables = baseline()
    tables["households"] = tables["households"].iloc[::-1].reset_index(drop=True)
    yield "shuffled_households", tables
    tables = baseline()
    tables["land_use"]["zone_id"] = [100, 200]
    tables["households"]["home_zone_id"] = [100, 200]
    yield "nonconsecutive_zones", tables
    tables = baseline()
    tables["persons"] = tables["persons"].iloc[:2].copy()
    yield "household_without_person", tables
    for ptype, ages in [(1, [17, 18]), (2, [17, 18]), (3, [17, 18]),
                        (4, [17, 18, 64, 65]), (5, [64, 65]),
                        (6, [15, 16, 17, 18]), (7, [5, 6, 16, 17]),
                        (8, [0, 5, 6])]:
        for age in ages:
            tables = baseline()
            tables["persons"].loc[0, ["ptype", "age"]] = [ptype, age]
            yield f"person_type_{ptype}_age_{age}", tables
    for table, column, value in [("persons", "age", 16.5), ("persons", "sex", 1.5), ("households", "income", "bad")]:
        tables = baseline()
        if isinstance(value, str):
            tables[table][column] = tables[table][column].astype(str)
        else:
            tables[table][column] = tables[table][column].astype("float64")
        tables[table].loc[0, column] = value
        yield f"malformed_{table}_{column}", tables


def encode(tables):
    result = {}
    for name, df in tables.items():
        columns = {}
        for column in df:
            columns[column] = {"dtype": str(df[column].dtype), "values":
                [None if pd.isna(x) else x.item() if hasattr(x, "item") else x for x in df[column]]}
        result[name] = {"index": df.index.tolist(), "columns": columns}
    return result


def reader_evidence(out, checker, settings):
    """Exercise actual upstream file loading and its unmodified entry point."""
    from activitysim.core import workflow
    evidence = {}
    for case in ["valid", "invalid", "missing", "malformed"]:
        work = out.resolve() / "reader" / case
        for directory in ["configs", "data", "output", "data_model"]:
            (work / directory).mkdir(parents=True, exist_ok=True)
        tables = baseline()
        if case == "invalid":
            tables["persons"].loc[0, "age"] = -1
        if case == "malformed":
            tables["persons"]["age"] = ["bad", "5", "100"]
        for name, table in tables.items():
            file = work / "data" / f"{name}.csv"
            if case == "missing" and name == "persons":
                if file.exists():
                    file.unlink()
            else:
                table.to_csv(file, index=False)
        top = {"recode_pipeline_columns": False, "input_table_list": [
            {"tablename": name, "filename": f"{name}.csv"} for name in tables]}
        (work / "configs/settings.yaml").write_text(yaml.safe_dump(top))
        (work / "configs/input_checker.yaml").write_text(yaml.safe_dump({**settings, "table_list": settings["table_list"][:3]}))
        state = workflow.State.make_default(work)
        state.filesystem.data_model_dir = (EXAMPLE / "data_model",)
        checker.TABLE_STORE.clear()
        try:
            checker.create_table_store(state, {"table_list": settings["table_list"][:3]})
            evidence[case] = {"read": True, "dtypes": {t: {c: str(d) for c, d in checker.TABLE_STORE[t].dtypes.items()} for t in tables}}
        except (FileNotFoundError, AssertionError) as error:
            evidence[case] = {"read": False, "exception": type(error).__name__, "message": str(error)}
        try:
            checker.input_checker(state)
            evidence[case]["entry_point"] = {"passed": True}
        except Exception as error:
            evidence[case]["entry_point"] = {"passed": False, "exception": type(error).__name__, "message": str(error)}
        finally:
            for handler in checker.file_logger.handlers[:]:
                handler.close()
                checker.file_logger.removeHandler(handler)
        checker.TABLE_STORE.clear()
        state.close_open_files()
    assert evidence["valid"]["read"] and not evidence["missing"]["read"]
    return evidence



def network_cases(out, checker, checks, settings, normalize):
    """The published fourth class reads a raw CSV and the actual OMX manifest."""
    from activitysim.core import workflow
    from tempfile import TemporaryDirectory
    network = "example_hwy_data"
    entry = settings["table_list"][3]
    assert entry["name"] == network and entry["validation"]["class"] == "NetworkLinks"
    base = EXAMPLE.parent / "prototype_mtc"
    table = pd.DataFrame({
        "ID": [0, 1, 2], "Dir": [-1, 0, 1], "Length": [0., 2.5, 1.],
        "AB_LANES": [0, 10, 1], "BA_LANES": [10, 0, 2],
        "FENAME": ["A, B", "State #2", "First Street"]})
    cases = {"valid": table, "missing_skim": table}
    for key, bad in {
        "ID": [-1, 1], "Dir": [-2, 2], "Length": [-0.001],
        "AB_LANES": [-1, 11], "BA_LANES": [-1, 11],
    }.items():
        for i, value in enumerate(bad):
            case = table.copy()
            case.loc[0, key] = value
            cases[f"{key}_edge_{i}"] = case
    for col in table:
        cases[f"{col}_absent"] = table.drop(columns=col)
        cases[f"{col}_null"] = table.mask(
            pd.DataFrame({key: [key == col, False, False] for key in table}))
    for col in ["FENAME", "Length"]:
        case = table.copy()
        case[col] = [0, 1, 2]
        cases[f"{col}_integer"] = case
    cases["wide_ids"] = table.assign(ID=[0, 2**53, 2**53 + 1])
    cases["duplicate_both"] = table.assign(ID=[3, 3, 3], AB_LANES=[2, -1, 12])
    results = []
    with TemporaryDirectory(prefix="tm-hwy-checks-") as temp:
        work = Path(temp)
        (work / "output").mkdir()
        for name, frame in cases.items():
            directory = out.resolve() / "network" / name
            directory.mkdir(parents=True, exist_ok=True)
            frame.to_csv(directory / f"{network}.csv", index=False)
            if name == "missing_skim":
                # Input checks scan the actual spec with csv.reader, including
                # quoted rows, comment rows and both kinds of quote marks.
                (directory / "tour_mode_choice.csv").write_text(
                    "Label,Description,Expression\n"
                    "1,,@od_skims['SOV_TIME']\n"
                    '2,,"@skims[""ABSENT_TEST""]"\n'
                    "#,,@skims['ABSENT_COMMENT']\n", encoding="utf-8")
            state = workflow.State.make_default(
                work, configs_dir=list(map(str, [directory, EXAMPLE / "test/configs",
                                                 EXAMPLE / "configs", base / "configs"])),
                data_dir=[str(directory), str(base / "data")], output_dir=str(work / "output"))
            checker.TABLE_STORE.clear()
            checker.create_table_store(state, {"table_list": [entry]})
            checker.cur_table = network
            errors, warnings = {network: []}, {network: []}
            checker.validate_with_pandera(checks, network, entry["validation"], errors, warnings)
            raw = []
            for group in errors[network]:
                for error in group.schema_errors:
                    raw.append({"table": network, "severity": "error",
                                "column": str(error.schema.name), "check": str(error.check),
                                "reason": str(error.reason_code), "message": str(error)})
            for warning in warnings[network]:
                if issubclass(warning.category, UserWarning):
                    raw.append({"table": network, "severity": "warning", "message": str(warning.message)})
            events = normalize(raw)
            passed = not any(e["severity"] == "error" for e in raw)
            try:
                assert passed == (not checker.report_errors(
                    state, {"table_list": [entry]}, warnings, errors))
                formatter_error = None
            except (IndexError, KeyError) as exc:
                formatter_error = type(exc).__name__
            results.append({"name": name, "expected": events, "passed": passed,
                            "raw": raw, "messages": checker._log_infos[network],
                            "formatter_error": formatter_error})
            state.close_open_files()
    checker.TABLE_STORE.clear()
    assert not results[0]["expected"]
    assert results[1]["expected"] == ["example_hwy_data|check_all_skims_exist|warning"]
    assert "ABSENT_TEST" in str(results[1]["messages"])
    assert "ABSENT_COMMENT" in str(results[1]["messages"])
    return results


def main():
    parser = argparse.ArgumentParser(__doc__)
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures/input_checker")
    args = parser.parse_args()
    assert activitysim.__version__ == "1.6.0"
    assert Path(activitysim.__file__).resolve().is_relative_to(UPSTREAM.resolve())
    assert subprocess.check_output(["git", "-C", str(UPSTREAM), "rev-parse", "HEAD"], text=True).strip() == PIN
    checker = importlib.import_module("activitysim.abm.models.input_checker")
    checker.logger.setLevel(logging.CRITICAL)
    checker.file_logger.setLevel(logging.CRITICAL)
    sys.path.insert(0, str(EXAMPLE / "data_model"))
    checks = importlib.import_module("input_checks")
    method_names = {
        "households": ["check_persons_per_household", "check_home_zone_in_landuse", "dummy_example", "dummy_warning_example", "check_workers_per_household"],
        "persons": ["check_persons_in_households", "check_households_have_persons", "check_worker_college_student_age", "check_nonworker_age", "check_retiree_age", "check_driving_student_age", "check_nondriving_student_age", "check_preschooler_student_age"],
        "land_use": ["check_tot_employment", "check_hh_per_zone", "check_pop_per_zone"],
    }
    custom_names = {}
    for table, cls in [("households", checks.Household), ("persons", checks.Person), ("land_use", checks.Landuse)]:
        custom_names[table] = {check.name: method for check, method in zip(cls.to_schema().checks, method_names[table], strict=True)}

    custom_names["example_hwy_data"] = {
        checks.NetworkLinks.to_schema().checks[0].name: "check_all_skims_exist"}

    def normalize(raw):
        events = set()
        for event in raw:
            table, message = event["table"], event["message"]
            rule = next((method for label, method in custom_names[table].items() if label in message or label in event.get("check", "")), None)
            if rule is None:
                column = event.get("column")
                missing = re.search(r"column '([^']+)' not in dataframe", message)
                warning_column = re.search(r"Column '([^']+)'", message)
                if missing:
                    rule = missing[1] + ".missing"
                else:
                    if warning_column:
                        column = warning_column[1]
                    check = event.get("check", "") + " " + message
                    suffix = "dtype" if "WRONG_DATATYPE" in event.get("reason", "") else (
                        "nullable" if "not_nullable" in check else
                        "unique" if "field_uniqueness" in check else
                        "enum" if "isin(" in check else
                        "min" if "greater_than" in check else
                        "max" if "less_than" in check else None)
                    assert suffix is not None, event
                    rule = column + "." + suffix
            events.add(f"{table}|{rule}|{event['severity']}")
        return sorted(events)
    settings = yaml.safe_load((EXAMPLE / "configs/input_checker.yaml").read_text())
    fixture = {"version": activitysim.__version__, "commit": PIN,
               "criterion": "exact", "cases": []}
    for name, tables in cases():
        checker.TABLE_STORE.clear()
        checker.TABLE_STORE.update(tables)
        errors = {t: [] for t in tables}
        warnings = {t: [] for t in tables}
        raw = []
        for entry in settings["table_list"][:3]:
            table = entry["name"]
            checker.cur_table = table
            checker._log_infos[table] = []
            checker.validate_with_pandera(checks, table, entry["validation"], errors, warnings)
            for group in errors[table]:
                for error in group.schema_errors:
                    raw.append({"table": table, "severity": "error", "column": str(error.schema.name),
                        "check": str(error.check), "reason": str(error.reason_code), "message": str(error)})
            for warning in warnings[table]:
                # Ignore Python/library deprecation warnings, retain Pandera validation warnings.
                if issubclass(warning.category, UserWarning):
                    raw.append({"table": table, "severity": "warning", "message": str(warning.message)})
        expected = normalize(raw)
        passed = not any(e["severity"] == "error" for e in raw)
        try:
            reported_passed = not checker.report_errors(None, {"table_list": settings["table_list"][:3]}, warnings, errors)
            assert passed == reported_passed
            report_exception = None
        except (IndexError, KeyError) as error:
            # Preserve evidence of upstream's fragile text formatter. Do not
            # alter the source or let formatting erase real schema failures.
            report_exception = {"type": type(error).__name__, "message": str(error)}
        fixture["cases"].append({"name": name, "tables": encode(tables), "raw": raw,
            "expected": expected, "passed": passed, "report_exception": report_exception})
    for file in [EXAMPLE / "data_model/input_checks.py", EXAMPLE / "data_model/enums.py",
                 UPSTREAM / "activitysim/abm/models/input_checker.py"]:
        fixture.setdefault("sha256", {})[str(file.relative_to(UPSTREAM))] = hashlib.sha256(file.read_bytes()).hexdigest()
    args.out.mkdir(parents=True, exist_ok=True)
    fixture["reader_evidence"] = reader_evidence(args.out, checker, settings)
    fixture["network"] = network_cases(args.out, checker, checks, settings, normalize)
    (args.out / "cases.json").write_text(json.dumps(fixture, indent=2, allow_nan=False) + "\n")
    print(f"Wrote {len(fixture['cases'])} schema cases and {len(fixture['network'])} highway cases to {args.out}")


if __name__ == "__main__":
    main()
