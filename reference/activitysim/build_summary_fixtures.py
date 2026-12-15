"""Execute pinned ActivitySim 1.6.0 summarize on identical prepared inputs.

reference/upstream/activitysim/.venv/Scripts/python.exe reference/activitysim/build_summary_fixtures.py --out fixtures/summary_tables

This setup-only builder writes a separate fixture directory. It does not alter
the common fixture manifest. The shipped summarize function writes every CSV;
an independent ordered evaluation retains indexes and numeric types for Rust.
Skim-derived columns are explicit inputs here. This does not prove the skim
preprocessor or every YAML classification option.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib
import json
import subprocess
from pathlib import Path
from types import SimpleNamespace

import activitysim
import numpy as np
import pandas as pd

ROOT = Path(__file__).resolve().parents[2]
UPSTREAM = ROOT / "reference/upstream/activitysim"
PIN = "8ca6741c83e44e70fbfe718cb91066dece989805"
MODULE = importlib.import_module("activitysim.abm.models.summarize")
SPEC = UPSTREAM / "activitysim/examples/prototype_mtc/configs/summarize.csv"


def cell(v):
    if pd.isna(v):
        return None
    if isinstance(v, (bool, np.bool_)):
        return bool(v)
    if isinstance(v, (int, np.integer)):
        return int(v)
    if isinstance(v, (float, np.floating)):
        if not np.isfinite(v):
            raise ValueError("nonfinite fixtures need an explicit encoding")
        return float(v)
    return str(v)


def pack(df):
    is_series = isinstance(df, pd.Series)
    series_name = None if not is_series or df.name is None else str(df.name)
    if is_series:
        df = df.to_frame()
    multi = isinstance(df.index, pd.MultiIndex)
    return dict(columns=[cell(v) for v in df.columns],
                rows=([[] for _ in range(len(df))] if len(df.columns) == 0 else
                      [[cell(v) for v in r] for r in df.itertuples(index=False, name=None)]),
                index=[[cell(v) for v in k] if multi else [cell(k)] for k in df.index],
                index_names=[None if v is None else str(v) for v in df.index.names],
                series=is_series, name=series_name,
                categories={str(i): [cell(v) for v in df[c].cat.categories]
                            for i, c in enumerate(df.columns)
                            if isinstance(df[c].dtype, pd.CategoricalDtype)})


def baseline():
    persons = pd.DataFrame(dict(household_id=[10, 10, 20, 30, 40, 50, 60, 60],
        home_zone_id=[3, 3, 1, 2, 4, 5, 6, 6],
        workplace_zone_id=[2, 2, 1, 3, 4, 5, 6, 6],
        income=[0, 25000, 50000, 75000, 100000, 120000, 30000, 1000]),
        index=pd.Index([101, 102, 201, 301, 401, 501, 601, 602], name="person_id"))
    persons["income_category"] = MODULE.manual_breaks(persons.income,
        [0, 25000, 50000, 75000, 100000, 999999],
        ["Very Low", "Low", "Medium", "High", "Very High"])
    tours = pd.DataFrame(dict(person_id=[101, 201, 301, 401, 501, 601],
        household_id=[10, 20, 30, 40, 50, 60],
        tour_mode=["DRIVEALONEFREE", "BIKE", "WALK", "SHARED2FREE", "WALK_LOC", "WALK"],
        tour_type=["work", "school", "shopping", "work", "school", "shopping"],
        tour_category=["mandatory", "mandatory", "non_mandatory", "mandatory", "mandatory", "non_mandatory"],
        number_of_participants=[1, 1, 2, 3, 1, 1],
        start=[8, 9, 10, 8, 9, 10], end=[17, 15, 12, 16, 14, 12],
        origin=[3, 1, 2, 4, 5, 6], destination=[2, 2, 3, 5, 6, 1]),
        index=pd.Index([11, 22, 33, 44, 55, 66], name="tour_id"))
    trips = pd.DataFrame(dict(tour_id=[11, 11, 22, 22, 33, 33, 44, 44, 55, 55, 66, 66],
        person_id=[101, 101, 201, 201, 301, 301, 401, 401, 501, 501, 601, 601],
        household_id=[10, 10, 20, 20, 30, 30, 40, 40, 50, 50, 60, 60],
        trip_mode=["DRIVEALONEFREE", "DRIVEALONEFREE", "BIKE", "BIKE", "WALK", "WALK", "SHARED2FREE", "SHARED2FREE", "WALK_LOC", "WALK_LOC", "WALK", "WALK"],
        primary_purpose=["work", "work", "school", "school", "shopping", "shopping", "work", "work", "school", "school", "shopping", "shopping"],
        origin=[3, 2, 1, 2, 2, 3, 4, 5, 5, 6, 6, 1],
        destination=[2, 3, 2, 1, 3, 2, 5, 4, 6, 5, 1, 6],
        depart=[8, 17, 9, 15, 10, 12, 8, 16, 9, 14, 10, 12],
        auto_distance=[1.25, 2.5, 0., 0., 0., 0., 6.25, 4., 0., 0., 0., 0.],
        walk_distance=[0., 0., 0., 0., 0.25, 0.5, 0., 0., 0.1, 0.1, 1., 0.75],
        bike_distance=[0., 0., 2.25, 2.5, 0., 0., 0., 0., 0., 0., 0., 0.]),
        index=pd.Index([1009, 1001, 2009, 2001, 3009, 3001, 4009, 4001, 5009, 5001, 6009, 6001], name="trip_id"))
    # Tour and trip share primary_purpose in the shipped model.
    tours["primary_purpose"] = tours.tour_type
    merged = pd.merge(trips, tours.drop(columns=["person_id", "household_id"]),
                      left_on="tour_id", right_index=True, suffixes=("_trip", "_tour"), how="left")
    by_person = persons.reindex(merged.person_id)
    for c in ["home_zone_id", "workplace_zone_id"]:
        merged[c] = by_person[c].to_numpy()
    mode_map = {"DRIVEALONEFREE": "SOV", "SHARED2FREE": "HOV", "BIKE": "Non-Motorized", "WALK": "Non-Motorized", "WALK_LOC": "Transit"}
    merged["major_trip_mode"] = merged.trip_mode.map(mode_map).fillna(merged.trip_mode)
    households = pd.DataFrame(dict(income=[0, 50000, 75000, 100000, 120000, 30000]), index=pd.Index([10, 20, 30, 40, 50, 60], name="household_id"))
    land = pd.DataFrame(dict(TOTPOP=[20, 50, 10, 100, 60, 5], TOTACRE=[10., 10., 10., 10., 10., 10.]), index=pd.Index([3, 1, 2, 4, 5, 6], name="zone_id"))
    return dict(persons=persons, persons_merged=persons.copy(), households=households,
        households_merged=households.copy(), trips=trips, trips_merged=merged,
        tours=tours, tours_merged=tours.copy(), land_use=land)


def evaluate(rows, tables):
    locals_d = {**tables, **{n: getattr(MODULE, n) for n in ["quantiles", "spaced_intervals", "manual_breaks", "equal_intervals"]}}
    result = []
    for row in rows:
        value = eval(row["expression"], MODULE.__dict__, locals_d)
        if row["output"].startswith("_"):
            locals_d[row["output"]] = value
        else:
            result.append(dict(output=row["output"], table=pack(value), csv=value.to_csv(index=False)))
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures/summary_tables")
    args = parser.parse_args()
    out = args.out.resolve()
    assert out == (ROOT / "fixtures/summary_tables").resolve() or "target" in out.parts, "use dedicated fixture or disposable target directory"
    assert activitysim.__version__ == "1.6.0"
    assert subprocess.check_output(["git", "-C", str(UPSTREAM), "rev-parse", "HEAD"], text=True).strip() == PIN
    assert Path(activitysim.__file__).resolve().is_relative_to(UPSTREAM)
    for relative in ["activitysim/abm/models/summarize.py", "activitysim/examples/prototype_mtc/configs/summarize.csv"]:
        pinned = subprocess.check_output(["git", "-C", str(UPSTREAM), "show", f"{PIN}:{relative}"])
        # Git may check out CRLF on Windows; compare normalized source text.
        assert (UPSTREAM / relative).read_bytes().replace(b"\r\n", b"\n") == pinned.replace(b"\r\n", b"\n"), f"modified upstream source: {relative}"
    out.mkdir(parents=True, exist_ok=True)
    spec = pd.read_csv(SPEC, comment="#")
    rows = [dict(line=i+2, output=r.Output, expression=r.Expression) for i, r in spec.iterrows()]
    (out / "shipped_summarize.csv").write_bytes(SPEC.read_bytes())
    cases = []
    live_cases = []
    for name in ["shipped_typical", "shipped_reordered", "shipped_missing_and_unused_categories"]:
        tables = baseline()
        if name == "shipped_reordered":
            tables = {k: v.iloc[::-1].copy() for k, v in tables.items()}
        if name == "shipped_missing_and_unused_categories":
            tables["trips_merged"].loc[1009, "auto_distance"] = np.nan
            tables["trips_merged"].loc[1001, "home_zone_id"] = 99
            tables["persons_merged"].loc[102, "workplace_zone_id"] = np.nan
            tables["persons_merged"]["income_category"] = tables["persons_merged"].income_category.cat.add_categories(["Unused"])
        cases.append(dict(name=name, rows=rows, tables={k: pack(v) for k, v in tables.items()}, expected=evaluate(rows, tables)))
        live_cases.append(tables)

    edge = baseline()
    edge["trips_merged"] = edge["trips_merged"].iloc[:0]
    edge_rows = [r for r in rows if r["output"] in ["households_count", "trips_by_mode_count", "_total_vmt", "total_vmt", "persons_count", "person_tours", "person_trips", "tours_count", "trips_count", "tour_mode_to_trip_mode"]]
    cases.append(dict(name="empty_trips", rows=edge_rows, tables={k: pack(v) for k,v in edge.items()}, expected=evaluate(edge_rows,edge)))
    extra = baseline()
    extra["edge"] = pd.DataFrame(dict(k=[2., 1., 2., np.nan, 1., 3.],
        v=[1e16, 4., 1., 9., -2., np.nan], tag=["b", "a", "b", "missing", "a", "c"]),index=pd.Index([9, 8, 7, 6, 5, 4],name="id"))
    extra["big_ids"] = pd.DataFrame(dict(id=[9007199254740993, 9007199254740992],v=[1,2]))
    expressions = [
        ("counts", "edge.groupby('k').size().rename('n').reset_index()"),
        ("sums", "edge.groupby('k').v.sum().rename('sum').reset_index()"),
        ("minima", "edge.groupby('tag').v.min().reset_index()"),
        ("unique", "big_ids[['id']].nunique().rename('n')"),
        ("negative_pivot_level", "edge.groupby(['k','tag']).size().unstack(-2).reset_index()"),
        ("_a", "edge.groupby('k').v.sum()"),
        ("_b", "edge[edge.k < 2].groupby('k').size()"),
        ("aligned", "(_a/_b).fillna(0).rename('ratio').reset_index()"),
        ("labels", "pd.Series(1, name='with,comma')"),
    ]
    # Missing denominators yield NaN; avoid encoding infinity in this case.
    erows = [dict(line=i+2,output=o,expression=e) for i,(o,e) in enumerate(expressions)]
    cases.append(dict(name="edge_groups_alignment_large_ids",rows=erows,tables={k:pack(v) for k,v in extra.items()},expected=evaluate(erows,extra)))
    for n in [2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 256, 257]:
        for kind in (["unique", "ties", "missing", "equal"] if n == 257 else ["unique", "ties", "missing"]):
            values = np.array([(i * 17) % 11 if kind != "unique" else n-i for i in range(n)], dtype=float)
            if kind == "equal":
                values.fill(0.)
            if kind == "missing" and n >= 9:
                values[::9] = np.nan
            q = pd.DataFrame(dict(value=values), index=pd.Index(np.arange(n)[::-1]+10000, name="row_id"))
            qr = [dict(line=2,output="quantile_rank",expression="quantiles(q.value, 5, '{rank}').rename('rank').reset_index()")]
            cases.append(dict(name=f"quantile_network_{n}_{kind}",rows=qr,tables=dict(q=pack(q)),expected=evaluate(qr,dict(q=q))))

    # Execute the unmodified shipped summarize function as well as retaining
    # expression results. Dummy skims are unused because columns are inputs.
    class Skims:
        def wrap(self,*a,**k): return object()
        def wrap_3d(self,*a,**k): return object()
    class LOS:
        def get_default_skim_dict(self): return Skims()
        def skim_time_period_label(self,x): return np.repeat("AM",len(x))
    class Files:
        def get_config_file_path(self,n): return out / n
    for case, t in zip(cases, live_cases):
        step_root=out / "actual_step" / case["name"]
        state=SimpleNamespace(filesystem=Files(),settings=SimpleNamespace(expression_profile=False),get_output_file_path=lambda n: str(step_root / n))
        # Feed prepared columns through trips to retain the identical merged
        # data, including missing distances and changed home zones.
        prepared_trips=t["trips"].copy()
        for c in list(prepared_trips.columns)+["home_zone_id","workplace_zone_id","major_trip_mode"]:
            if c in t["trips_merged"]:
                prepared_trips[c]=t["trips_merged"][c]
        MODULE.summarize(state,LOS(),t["persons"],t["persons_merged"],t["households"],t["households_merged"],prepared_trips,t["tours_merged"],t["land_use"],
            model_settings=MODULE.SummarizeSettings(SPECIFICATION="shipped_summarize.csv",OUTPUT="summarize",EXPORT_PIPELINE_TABLES=False))
        for result in case["expected"]:
            actual=(step_root / "summarize" / f"{result['output']}.csv").read_text()
            assert actual == result["csv"].replace("\r\n", "\n"), (case["name"], result["output"])

    negative=[]
    for expression in ["missing_table.groupby('k').size()", "persons_merged[['missing_column']].count()", "persons_merged.groupby('missing_key').size()"]:
        try:
            evaluate([dict(output="bad",expression=expression)],baseline())
        except Exception as error:
            negative.append(dict(expression=expression,error_type=type(error).__name__))
        else:
            raise AssertionError(expression)
    metadata=dict(source="ActivitySim 1.6.0",commit=PIN,version=activitysim.__version__,pandas=pd.__version__,numpy=np.__version__,
        citations=[f"https://github.com/ActivitySim/activitysim/blob/{PIN}/activitysim/abm/models/summarize.py#L245-L437",
                   f"https://github.com/ActivitySim/activitysim/blob/{PIN}/activitysim/examples/prototype_mtc/configs/summarize.csv",
                   f"https://github.com/ActivitySim/activitysim/blob/{PIN}/activitysim/abm/models/summarize.py#L73-L230",
                   "https://github.com/numpy/numpy/blob/v2.2.6/numpy/_core/src/npysort/x86_simd_argsort.dispatch.cpp",
                   "https://github.com/intel/x86-simd-sort/blob/9a1b616d5cd4eaf49f7664fb86ccc1d18bad2b8d/src/xss-network-keyvaluesort.hpp"],
        spec_sha256=hashlib.sha256(SPEC.read_bytes()).hexdigest(),actual_shipped_step_executed=True,
        actual_step_cases=[case["name"] for case in cases[:len(live_cases)]],
        boundary="Prepared tables, including explicit skim-derived columns. Original summary expressions and unmodified summarize step. Does not claim preprocessor parity.")
    payload=dict(metadata=metadata,cases=cases,negative=negative)
    (out / "summaries.json").write_text(json.dumps(payload,indent=2,allow_nan=False)+"\n")
    print(f"ActivitySim 1.6.0: {len(cases)} cases; {sum(len(c['expected']) for c in cases)} outputs; {len(negative)} upstream failures; shipped step CSVs verified")


if __name__ == "__main__":
    main()
