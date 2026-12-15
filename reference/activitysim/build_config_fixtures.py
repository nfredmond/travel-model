"""Write what ActivitySim 1.6.0 reads from the prototype_mtc configuration, for the tm-abm parity tests.

Run from the repository root with the pinned ActivitySim interpreter (see reference/setup.py):

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_config_fixtures.py

It writes, under fixtures/prototype_mtc/configs/ (or --out):

    yaml/<name>.json        PyYAML's parse of every YAML file in the example's configs folder,
                            read exactly as ActivitySim reads it (yaml.load with yaml.SafeLoader on a
                            file opened in text mode), in a typed encoding that keeps ints, floats,
                            booleans, strings, and null apart (see `encode`).
    yaml_index.json         The file list, and every plain scalar whose type or value would differ
                            under the YAML 1.2 core schema.
    settings_resolved.json  ActivitySim's merged top-level settings for two config folder lists: the
                            trace fixture run (its override folder, then the example configs) and the
                            example configs alone. Both the raw merged dictionary that
                            FileSystem.read_settings_file returns and the validated Settings model.
    period_labels.json      Network_LOS.skim_time_period_label for a grid of times, through both its
                            scalar path and its Series path (as strings and as categoricals).
    inputs_recode/*.parquet The households, persons, and land_use tables as read_input_table returns
                            them under the example's own settings (recode_pipeline_columns: True),
                            which no traced run uses.

Nothing here runs a model step. The upstream clone is not modified.
"""

from __future__ import annotations

import argparse
import json
import math
import re
import shutil
import sys
from collections import OrderedDict
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pandas as pd
import yaml

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from build_fixtures import EXAMPLE  # noqa: E402

REPO = HERE.parent.parent
CONFIGS = EXAMPLE / "configs"
DATA = EXAMPLE / "data"
TRACE_OVERRIDE = REPO / "fixtures" / "prototype_mtc" / "trace" / "_runs" / "instrumented" / "configs_override"


# ----------------------------------------------------------------------------------------
# typed JSON encoding
# ----------------------------------------------------------------------------------------


def encode(x):
    """Encode a Python value as JSON without losing its type.

    ["null"], ["bool", b], ["int", "<decimal digits>"], ["float", "<repr>"] (repr round-trips;
    "inf", "-inf", "nan" for non-finite), ["str", s], ["seq", [...]], ["map", [[k, v], ...]]
    (keys keep their own type and the mapping keeps insertion order), ["path", posix string].
    """
    if x is None:
        return ["null"]
    if isinstance(x, bool):
        return ["bool", x]
    if isinstance(x, int):
        return ["int", str(x)]
    if isinstance(x, float):
        if math.isnan(x):
            return ["float", "nan"]
        if math.isinf(x):
            return ["float", "inf" if x > 0 else "-inf"]
        return ["float", repr(x)]
    if isinstance(x, str):
        return ["str", x]
    if isinstance(x, Path):
        return ["path", x.as_posix()]
    if isinstance(x, (list, tuple)):
        return ["seq", [encode(v) for v in x]]
    if isinstance(x, dict):
        return ["map", [[encode(k), encode(v)] for k, v in x.items()]]
    raise TypeError(f"no encoding for {type(x).__name__}: {x!r}")


def write_json(path: Path, obj) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, indent=1), encoding="utf-8")


# ----------------------------------------------------------------------------------------
# YAML: PyYAML's parse, and where YAML 1.2 would differ
# ----------------------------------------------------------------------------------------

# YAML 1.2 core schema (https://yaml.org/spec/1.2.2/#1032-tag-resolution).
CORE_NULL = re.compile(r"^(?:~|null|Null|NULL|)$")
CORE_BOOL = re.compile(r"^(?:true|True|TRUE|false|False|FALSE)$")
CORE_INT10 = re.compile(r"^[-+]?[0-9]+$")
CORE_INT8 = re.compile(r"^0o[0-7]+$")
CORE_INT16 = re.compile(r"^0x[0-9a-fA-F]+$")
CORE_FLOAT = re.compile(r"^[-+]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)(?:[eE][-+]?[0-9]+)?$")
CORE_INF = re.compile(r"^[-+]?\.(?:inf|Inf|INF)$")
CORE_NAN = re.compile(r"^\.(?:nan|NaN|NAN)$")


def core12(text: str):
    """(type, value) for a plain scalar under the YAML 1.2 core schema."""
    if CORE_NULL.match(text):
        return "null", None
    if CORE_BOOL.match(text):
        return "bool", text.lower() == "true"
    if CORE_INT10.match(text):
        return "int", int(text)
    if CORE_INT8.match(text):
        return "int", int(text[2:], 8)
    if CORE_INT16.match(text):
        return "int", int(text[2:], 16)
    if CORE_FLOAT.match(text):
        return "float", float(text)
    if CORE_INF.match(text):
        return "float", float("-inf") if text.startswith("-") else float("inf")
    if CORE_NAN.match(text):
        return "float", float("nan")
    return "str", text


TAG_TYPES = {
    "tag:yaml.org,2002:null": "null",
    "tag:yaml.org,2002:bool": "bool",
    "tag:yaml.org,2002:int": "int",
    "tag:yaml.org,2002:float": "float",
    "tag:yaml.org,2002:str": "str",
    "tag:yaml.org,2002:merge": "merge",
    "tag:yaml.org,2002:timestamp": "timestamp",
}


def same_value(a, b) -> bool:
    if isinstance(a, float) and isinstance(b, float) and math.isnan(a) and math.isnan(b):
        return True
    return type(a) is type(b) and a == b


def yaml12_differences(name: str, text: str) -> list[dict]:
    """Every plain scalar that PyYAML (YAML 1.1) and the YAML 1.2 core schema read differently."""
    out = []
    loader = yaml.SafeLoader(text)
    constructor = yaml.SafeLoader("")
    try:
        root = loader.get_single_node()
    finally:
        loader.dispose()
    seen = set()
    stack = [root] if root is not None else []
    while stack:
        node = stack.pop()
        if id(node) in seen:
            continue
        seen.add(id(node))
        if isinstance(node, yaml.MappingNode):
            for k, v in node.value:
                stack.extend([v, k])
        elif isinstance(node, yaml.SequenceNode):
            stack.extend(reversed(node.value))
        elif isinstance(node, yaml.ScalarNode) and node.style is None:
            t11 = TAG_TYPES.get(node.tag, node.tag)
            v11 = node.value if t11 in ("merge", "timestamp") else constructor.construct_object(node, deep=True)
            t12, v12 = core12(node.value)
            if t11 != t12 or not same_value(v11, v12):
                out.append(
                    {
                        "file": name,
                        "line": node.start_mark.line + 1,
                        "text": node.value,
                        "yaml_1_1": [t11, repr(v11)],
                        "yaml_1_2_core": [t12, repr(v12)],
                    }
                )
    out.sort(key=lambda d: (d["file"], d["line"], d["text"]))
    return out


def build_yaml(out: Path) -> dict:
    files = sorted(p for p in CONFIGS.glob("*.yaml") if p.is_file())
    index = {"configs_dir": CONFIGS.relative_to(REPO).as_posix(), "files": [], "yaml12_differences": []}
    for path in files:
        # The way FileSystem.read_settings_file reads it (core/configuration/filesystem.py:747-748).
        with open(path) as f:
            value = yaml.load(f, Loader=yaml.SafeLoader)
        write_json(out / "yaml" / f"{path.stem}.json", {"file": path.name, "value": encode(value)})
        raw = path.read_bytes()
        index["files"].append({"file": path.name, "bytes": len(raw), "ascii": all(b < 128 for b in raw)})
        index["yaml12_differences"].extend(yaml12_differences(path.name, path.read_text(encoding="utf-8")))
    index["pyyaml"] = {"version": yaml.__version__, "loader": "yaml.SafeLoader (pure Python)"}
    write_json(out / "yaml_index.json", index)
    return {"files": len(files), "yaml12_differences": len(index["yaml12_differences"])}


# ----------------------------------------------------------------------------------------
# resolved top-level settings
# ----------------------------------------------------------------------------------------


def resolved_settings(configs_dirs: list[Path]) -> dict:
    from activitysim.core import workflow

    state = workflow.State().initialize_filesystem(configs_dir=tuple(configs_dirs), data_dir=(DATA,))
    raw = state.filesystem.read_settings_file(state.filesystem.settings_file_name, mandatory=True, include_stack=False)
    sources = []
    for p in raw.pop("source_file_paths", []):
        p = Path(p)
        sources.append([[i for i, d in enumerate(configs_dirs) if p.parent == d][0], p.name])
    state.load_settings()
    validated = state.settings.model_dump()
    validated.pop("source_file_paths", None)
    return {
        "configs_dirs": [d.relative_to(REPO).as_posix() for d in configs_dirs],
        "source_files": sources,
        "raw": encode(raw),
        "validated": encode(validated),
    }


def build_settings(out: Path) -> dict:
    cases = {"example_only": [CONFIGS]}
    if (TRACE_OVERRIDE / "settings.yaml").exists():
        cases = {"trace_run": [TRACE_OVERRIDE, CONFIGS], **cases}
    else:
        print(f"note: {TRACE_OVERRIDE} not found; build the trace fixtures first for the trace_run case")
    result = {name: resolved_settings(dirs) for name, dirs in cases.items()}
    write_json(out / "settings_resolved.json", result)
    return {"cases": list(result)}


# ----------------------------------------------------------------------------------------
# time period labels
# ----------------------------------------------------------------------------------------


def build_period_labels(out: Path) -> dict:
    from activitysim.core import los
    from activitysim.core.configuration.filesystem import FileSystem
    from activitysim.core.configuration.network import NetworkSettings

    fs = FileSystem.model_validate({"configs_dir": (CONFIGS,), "data_dir": (DATA,)})
    ns = NetworkSettings.read_settings_file(fs, "network_los.yaml", mandatory=True)
    tp = ns.skim_time_periods
    # Network_LOS keeps these two attributes; SkimDict sets time_label_dtype exactly this way
    # (core/skim_dictionary.py:208-216). Calling the upstream method on this stand-in avoids
    # loading skims.
    stub = SimpleNamespace(
        skim_time_periods=tp,
        skim_dicts={"taz": SimpleNamespace(time_label_dtype=pd.api.types.CategoricalDtype(list(OrderedDict.fromkeys(tp.labels)), ordered=True))},
    )
    label = los.Network_LOS.skim_time_period_label

    times = sorted(set([float(h) for h in range(-3, 51)] + [h + 0.5 for h in range(-3, 51)] + [2.999999, 3.000001, 23.999999, 24.000001, -0.000001, 0.000001]))
    scalar_int = []
    for h in range(-3, 51):
        try:
            scalar_int.append([h, str(label(stub, h))])
        except Exception as err:  # recorded, not hidden
            scalar_int.append([h, f"error: {type(err).__name__}"])
    scalar_float = []
    for t in times + [float("nan")]:
        try:
            scalar_float.append([repr(t), str(label(stub, t))])
        except Exception as err:
            scalar_float.append([repr(t), f"error: {type(err).__name__}"])
    series_input = pd.Series(times + [float("nan")], dtype="float64")
    as_str = label(stub, series_input)
    as_cat = label(stub, series_input, as_cat=True)
    int_series = pd.Series(np.arange(-3, 51, dtype=np.int64))
    int_as_str = label(stub, int_series)
    result = {
        "network_los": {"periods": list(tp.periods), "labels": list(tp.labels), "period_minutes": tp.period_minutes, "time_window": tp.time_window},
        "scalar_int": scalar_int,
        "scalar_float": scalar_float,
        "series_float": {"input": [repr(t) for t in series_input], "as_str": [str(v) for v in as_str], "as_cat_categories": [str(c) for c in as_cat.cat.categories], "as_cat_ordered": bool(as_cat.cat.ordered), "as_cat_codes": [int(c) for c in as_cat.cat.codes]},
        "series_int": {"input": [int(v) for v in int_series], "as_str": [str(v) for v in int_as_str]},
    }
    write_json(out / "period_labels.json", result)
    return {"times": len(times)}


# ----------------------------------------------------------------------------------------
# input tables with the example's own settings (recode on)
# ----------------------------------------------------------------------------------------


def build_inputs_recode(out: Path) -> dict:
    from activitysim.core import workflow
    from activitysim.core.input import read_input_table

    target = out / "inputs_recode"
    if target.exists():
        shutil.rmtree(target)
    target.mkdir(parents=True)
    state = workflow.State().initialize_filesystem(configs_dir=(CONFIGS,), data_dir=(DATA,))
    state.load_settings()
    assert state.settings.recode_pipeline_columns, "expected the example settings to recode"
    rows = {}
    land_use = read_input_table(state, "land_use")
    # abm/tables/landuse.py:21-22 sorts a non-monotonic index; recorded, not applied here.
    rows["land_use_index_monotonic"] = bool(land_use.index.is_monotonic_increasing)
    state.add_table("land_use", land_use)
    for name, df in [("land_use", land_use), ("households", read_input_table(state, "households")), ("persons", read_input_table(state, "persons"))]:
        df.to_parquet(target / f"{name}.parquet")
        rows[name] = {"rows": int(len(df)), "index": df.index.name, "columns": {c: str(t) for c, t in df.dtypes.items()}}
    write_json(target / "tables.json", rows)
    return {k: v["rows"] for k, v in rows.items() if isinstance(v, dict)}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", type=Path, default=REPO / "fixtures" / "prototype_mtc" / "configs")
    args = parser.parse_args()
    out: Path = args.out.resolve()
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    summary = {
        "yaml": build_yaml(out),
        "settings": build_settings(out),
        "period_labels": build_period_labels(out),
        "inputs_recode": build_inputs_recode(out),
    }
    from importlib.metadata import version

    summary["versions"] = {p: version(p) for p in ["activitysim", "pyyaml", "pandas", "numpy", "pydantic"]}
    write_json(out / "manifest.json", summary)
    print(json.dumps(summary, indent=1))
    print(f"wrote {out}")


if __name__ == "__main__":
    main()
