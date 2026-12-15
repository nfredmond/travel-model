"""Setup-only parity for the unmodified ActivitySim 1.6.0 summary workflow.

reference/upstream/activitysim/.venv/Scripts/python.exe reference/activitysim/build_summary_pipeline.py --out fixtures/summary_pipeline --include-staged

Writes only summary_pipeline or a dedicated descendant of this repo's target.
No upstream files, source fixtures, pipeline checkpoints or registry are changed.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib
import json
import inspect
import re
import subprocess
import sys
import warnings
from pathlib import Path
from types import SimpleNamespace

import activitysim
import numpy as np
import pandas as pd
import yaml

from activitysim.core import los, skim_dictionary
from activitysim.core.skim_dict_factory import SkimData
from build_summary_fixtures import pack, evaluate

ROOT = Path(__file__).resolve().parents[2]
UPSTREAM = ROOT / "reference/upstream/activitysim"
CONFIG = UPSTREAM / "activitysim/examples/prototype_mtc/configs"
PIN = "8ca6741c83e44e70fbfe718cb91066dece989805"
MODULE = importlib.import_module("activitysim.abm.models.summarize")
INPUTS = ["persons", "persons_merged", "households", "households_merged", "trips", "tours_merged", "land_use"]
DONOR_FILES = ["network_los.yaml", "summarize.yaml", "summarize.csv", "summarize_preprocessor.csv"]
PERIODS = yaml.safe_load((CONFIG / "network_los.yaml").read_text())["skim_time_periods"]


class Files:
    def __init__(self, folder): self.folder = folder
    def get_config_file_path(self, name): return self.folder / name


def network(matrices, zone_ids):
    """Use the actual SkimDict, wrappers and Network_LOS period-label method."""
    state = SimpleNamespace(network_settings=SimpleNamespace(skim_time_periods=SimpleNamespace(**PERIODS)))
    offsets = {tuple(n.split("__")) if "__" in n else n: i for i, (n, _) in enumerate(matrices)}
    info = SimpleNamespace(offset_map=np.array(zone_ids), omx_shape=(len(zone_ids), len(zone_ids)), dtype_name="float32", block_offsets=offsets)
    data = np.asarray([v for _, v in matrices], dtype=np.float32).reshape(len(matrices), len(zone_ids), len(zone_ids))
    skims = skim_dictionary.SkimDict(state, "TAZ", info, SkimData(data))
    class Network:
        skim_time_period_label = los.Network_LOS.skim_time_period_label
        skim_time_periods = SimpleNamespace(**PERIODS)
        def get_default_skim_dict(self): return skims
    return Network(), skims


def synthetic():
    modes = list(yaml.safe_load((CONFIG / "summarize.yaml").read_text())["trips_merged"]["AGGREGATE"][0]["map"])
    modes += ["UNKNOWN", None]
    n = len(modes)
    ids = np.arange(n) + 1001
    incomes = np.resize(np.array([-10., 0., 25000., 50000., 75000., 100000., 999999., 1000000., 12345.67, np.nan, 25000.001]), n)
    persons = pd.DataFrame(dict(household_id=np.arange(n)+101, home_zone_id=np.arange(n)%6+1,
        workplace_zone_id=(np.arange(n)+2)%6+1, income=incomes), index=pd.Index(ids, name="person_id"))
    hh = pd.DataFrame(dict(income=incomes), index=pd.Index(np.arange(n)+101, name="household_id"))
    tours = pd.DataFrame(dict(person_id=ids, household_id=np.arange(n)+101,
        tour_mode=[m if m is not None else "WALK" for m in modes], tour_type=np.resize(["work", "school", "shopping"],n),
        tour_category=np.resize(["mandatory", "non_mandatory"],n), number_of_participants=np.arange(n)%3+1,
        start=np.arange(n)%18+1, end=np.arange(n)%18+6, origin=np.arange(n)%6+1, destination=(np.arange(n)+1)%6+1,
        income=incomes, home_zone_id=persons.home_zone_id.to_numpy(), workplace_zone_id=persons.workplace_zone_id.to_numpy()),
        index=pd.Index(np.arange(n)+11, name="tour_id"))
    tours["primary_purpose"] = tours.tour_type
    trips = pd.DataFrame(dict(tour_id=np.repeat(tours.index.to_numpy(),2), person_id=np.repeat(ids,2), household_id=np.repeat(np.arange(n)+101,2),
        trip_mode=np.repeat(modes,2), primary_purpose=np.repeat(tours.tour_type.to_numpy(),2),
        origin=np.arange(2*n)%6+1, destination=(np.arange(2*n)+2)%6+1,
        depart=np.resize([1,3,4,5,6,9,10,14,15,18,19,24],2*n)), index=pd.Index(np.arange(2*n)[::-1]+10001,name="trip_id"))
    land = pd.DataFrame(dict(TOTPOP=[20,50,10,100,60,5], TOTACRE=[10.,10.,10.,10.,10.,10.]), index=pd.Index(np.arange(6)+1,name="zone_id"))
    return dict(persons=persons, persons_merged=persons.copy(), households=hh, households_merged=hh.copy(), trips=trips, tours_merged=tours, land_use=land)


def staged(name):
    folder = ROOT / "fixtures/prototype_mtc" / name / "output"
    def read(table, index): return pd.read_csv(folder / f"final_{table}.csv", index_col=index)
    hh = read("households", "household_id")
    persons = read("persons", "person_id")
    land = read("land_use", "zone_id")
    tours = read("tours", "tour_id")
    trips = read("trips", "trip_id")
    # ActivitySim's table broadcasts retain chooser values on collisions.
    def extend(left, right, on):
        extra = right.drop(columns=right.columns.intersection(left.columns))
        return left.join(extra, on=on, how="left")
    hm = extend(hh, land, "home_zone_id")
    pm = extend(persons, hm, "household_id")
    tm = extend(tours, pm, "person_id")
    return dict(persons=persons, persons_merged=pm, households=hh, households_merged=hm, trips=trips, tours_merged=tm, land_use=land)


def run_case(out, name, tables, matrices, zone_ids, settings, rows, config):
    step_root = out / "actual_step" / name
    net, skims = network(matrices, zone_ids)
    state = SimpleNamespace(filesystem=Files(config), settings=SimpleNamespace(expression_profile=False, sharrow=False, downcast_int=False, downcast_float=False),
        get_output_file_path=lambda n: str(step_root / n), get_rn_generator=lambda: None, get_global_constants=lambda: {},
        get_injectable=lambda n: skims,
        tracing=SimpleNamespace(trace_targets=lambda df: None, write_csv=lambda *a,**k: None))
    captured = {}
    def trace(frame, event, arg):
        if event == "return" and frame.f_globals is MODULE.__dict__ and frame.f_code.co_name == "summarize":
            captured.update({k:v.copy(deep=True) for k,v in frame.f_locals["locals_d"].items() if k in INPUTS + ["trips_merged","tours"]})
    before = {k: v.copy(deep=True) for k,v in tables.items()}
    supplied = {k:v.copy(deep=True) for k,v in tables.items()}
    old_profile = sys.getprofile()
    try:
        sys.setprofile(trace)
        MODULE.summarize(state, net, **supplied, model_settings=MODULE.SummarizeSettings(**settings))
    finally:
        sys.setprofile(old_profile)
    assert captured, "did not observe the real summarize return"
    for key in tables: pd.testing.assert_frame_equal(tables[key],before[key])
    expected = evaluate(rows,captured)
    for e in expected:
        written = (step_root / settings["OUTPUT"] / f"{e['output']}.csv").read_text()
        assert written == e["csv"].replace("\r\n","\n"), (name,e["output"])
    # A second unmodified step exercises the optional indexed development CSVs.
    export_root = step_root / "with_exports"
    state.get_output_file_path = lambda n: str(export_root / n)
    MODULE.summarize(state, net, **{k:v.copy(deep=True) for k,v in tables.items()},
        model_settings=MODULE.SummarizeSettings(**{**settings,"EXPORT_PIPELINE_TABLES":True}))
    prepared_csv = {}
    for key, df in captured.items():
        written = (export_root / settings["OUTPUT"] / "pipeline_tables" / f"{key}.csv").read_text()
        assert written == df.to_csv().replace("\r\n","\n"), (name,key,"export")
        prepared_csv[key] = written
    return dict(name=name, tables={k:pack(v) for k,v in tables.items()}, prepared={k:pack(v) for k,v in captured.items()},
        expected=expected, prepared_csv=prepared_csv, skims=dict(zone_ids=zone_ids, matrices=[(n,[None if not np.isfinite(x) else x for x in v]) for n,v in matrices]), settings=yaml.safe_dump(settings,sort_keys=False))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out",type=Path, default=ROOT / "fixtures/summary_pipeline")
    parser.add_argument("--include-staged",action="store_true",help="also read existing regress10 and sampled_seed0 final tables and donor OMX")
    args = parser.parse_args()
    out = args.out.resolve()
    assert out == (ROOT / "fixtures/summary_pipeline").resolve() or out.is_relative_to((ROOT / "target").resolve())
    assert activitysim.__version__ == "1.6.0"
    assert (pd.__version__, np.__version__) == ("2.3.2", "2.2.6")
    assert Path(activitysim.__file__).resolve().is_relative_to(UPSTREAM)
    assert subprocess.check_output(["git","-C",str(UPSTREAM),"rev-parse","HEAD"],text=True).strip() == PIN
    sources = ["activitysim/abm/models/summarize.py", "activitysim/core/expressions.py", "activitysim/core/assign.py",
        "activitysim/core/skim_dictionary.py", "activitysim/core/los.py"] + [f"activitysim/examples/prototype_mtc/configs/{f}" for f in DONOR_FILES]
    hashes = {}
    for relative in sources:
        data = (UPSTREAM / relative).read_bytes().replace(b"\r\n",b"\n")
        pinned = subprocess.check_output(["git","-C",str(UPSTREAM),"show",f"{PIN}:{relative}"]).replace(b"\r\n",b"\n")
        assert data == pinned, f"modified upstream source: {relative}"
        hashes[relative] = hashlib.sha256(data).hexdigest()
    out.mkdir(parents=True,exist_ok=True)
    for filename in DONOR_FILES:
        (out / filename).write_bytes((CONFIG / filename).read_bytes())
    settings = yaml.safe_load((CONFIG / "summarize.yaml").read_text())
    spec = pd.read_csv(CONFIG / "summarize.csv",comment="#")
    rows = [dict(line=i+2,output=r.Output,expression=r.Expression) for i,r in spec.iterrows()]
    pre = (CONFIG / "summarize_preprocessor.csv").read_text()
    keys = list(dict.fromkeys(re.findall(r"trip_odt_skims\['([^']+)'\]",pre)))
    matrices = [(f"{k}__{p}",[float(np.float32((ki+1)*0.127 + pi*0.031 + i*0.019)) for i in range(36)])
        for ki,k in enumerate(keys) for pi,p in enumerate(["EA","AM","MD","PM","EV"])]
    matrices += [(key,[float(np.float32((i+1)*0.137)) for i in range(36)]) for key in ["DISTBIKE","DISTWALK"]]
    cases=[]
    for name in ["all_modes_edges", "reordered", "constant_income", "categorical_unused", "categorical_mode", "categorical_mode_partial", "missing_skims"]:
        tables=synthetic()
        case_matrices = [(n,v.copy()) for n,v in matrices]
        if name == "reordered": tables={k:v.iloc[::-1].copy() for k,v in tables.items()}
        if name == "constant_income":
            for k in ["persons", "persons_merged", "households", "households_merged", "tours_merged"]: tables[k]["income"]=0.
        if name == "categorical_unused":
            cats=["work","school","shopping","unused"]
            tables["tours_merged"]["tour_type"]=pd.Categorical(tables["tours_merged"].tour_type,categories=cats,ordered=True)
        if name in ("categorical_mode", "categorical_mode_partial"):
            # The live model carries Arrow dictionary-encoded mode labels.
            # Check complete many-to-one maps and partial maps with an
            # unknown value, a missing code and an unused category.
            data = tables["trips"]["trip_mode"]
            if name == "categorical_mode":
                data = data.replace("UNKNOWN", "WALK")
            modes = list(reversed(data.dropna().unique()))
            if name == "categorical_mode_partial":
                modes.append("UNUSED")
            tables["trips"]["trip_mode"] = pd.Categorical(data, categories=modes, ordered=True)
        if name == "missing_skims":
            for n,v in case_matrices:
                if n == "DISTWALK" or n.startswith("SOV_DIST__"): v[2] = np.nan
        cases.append(run_case(out,name,tables,case_matrices,list(range(1,7)),settings,rows,out))
    if args.include_staged:
        import openmatrix as omx
        omx_path = UPSTREAM / "activitysim/examples/prototype_mtc/data/skims.omx"
        with omx.open_file(omx_path,"r") as store:
            donor=[(name,np.asarray(store[name][:],dtype=np.float32).ravel().astype(float).tolist()) for name in store.list_matrices() if name in [n for n,_ in matrices]]
        for name in ["regress10","sampled_seed0"]:
            cases.append(run_case(out,"staged_"+name,staged(name),donor,list(range(1,26)),settings,rows,out))
    metadata=dict(source="ActivitySim 1.6.0",commit=PIN,pandas=pd.__version__,numpy=np.__version__,source_sha256=hashes,
        pandas_tile_sha256=hashlib.sha256(Path(inspect.getfile(pd.core.reshape.tile)).read_bytes()).hexdigest(),
        actual_shipped_step_executed=True,actual_export_step_executed=True,unmodified_donor_settings=True,periods=PERIODS,rows=len(rows),preprocessor_rows=len(pd.read_csv(CONFIG / "summarize_preprocessor.csv",comment="#")),
        citations=[f"https://github.com/ActivitySim/activitysim/blob/{PIN}/{f}" for f in sources],
        boundary="Unmodified donor summary YAML/CSV and annotation CSV through actual summarize, assign and skim wrappers. Synthetic inputs plus explicitly named staged final tables, no demand model rerun.")
    temporary = out / "pipeline.json.tmp"
    temporary.write_text(json.dumps(dict(metadata=metadata,cases=cases),indent=2,allow_nan=False)+"\n")
    temporary.replace(out / "pipeline.json")
    print(f"ActivitySim 1.6.0: {len(cases)} complete donor workflows, {sum(len(c['expected']) for c in cases)} summary outputs; all CSVs verified")


if __name__ == "__main__":
    warnings.simplefilter("ignore",FutureWarning)
    main()
