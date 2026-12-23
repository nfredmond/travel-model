"""Rebuild a local count comparison from the CSV and a finished study.

For developer use with Python 3.11+. This checks coverage, units, match
decisions and arithmetic. The source file must already have passed the
application's plan review. Only the planner can establish site identity,
representativeness, completeness and independent use of the observations.
"""
import argparse
import csv
import hashlib
import json
import math
import statistics
from collections import defaultdict
from pathlib import Path

from audit_region import check_manifest, read_json, require, rows


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def measure(actual, expected, name):
    if expected is None:
        require(actual is None, f"{name} should be unavailable")
    else:
        require(type(actual) in (int, float) and math.isfinite(actual)
                and math.isclose(actual, expected, rel_tol=1e-12, abs_tol=1e-9),
                f"{name} differs from the independent calculation")


def check_stats(record, pairs, *, line=False):
    usable = [(x, y) for x, y in pairs if y is not None]
    require(record["submitted"] == len(pairs) and record["matched"] == len(usable),
            "Observation coverage mismatch")
    x = [a for a, _ in usable]
    y = [b for _, b in usable]
    errors = [b - a for a, b in usable]
    bias_pct = 100 * math.fsum(errors) / sum(x) if sum(x) else None
    if line:
        complete = len(usable) == len(pairs)
        for key, target in (("observed", sum(x)), ("modeled", math.fsum(y)),
                            ("difference", math.fsum(errors)), ("percent_difference", bias_pct)):
            measure(record[key], target if complete else None, key)
    else:
        def mean(seq):
            return statistics.fmean(seq) if usable else None
        rms = math.sqrt(mean(e * e for e in errors)) if usable else None
        for key, target in (("mean_observed", mean(x)), ("mean_modeled", mean(y)),
                            ("mean_bias", mean(errors)), ("mae", mean(map(abs, errors))),
                            ("percent_bias", bias_pct), ("rmse", rms),
                            ("percent_rmse", 100 * rms / mean(x) if sum(x) else None)):
            measure(record[key], target, key)


def observed(path):
    with path.open(encoding="utf-8-sig", newline="") as source:
        for row in csv.DictReader(source):
            clean = {k.strip(): v.strip() for k, v in row.items()}
            for key in ("hours", "link_id", "a_node", "b_node", "osm_way_id", "weekday_vehicles"):
                clean[key] = int(clean[key])
            yield clean


def comparison(run, csv_file, report):
    require(report["schema"] == "travel-model.weekday-counts.v1", "Unknown report schema")
    require(report["csv_sha256"] == digest(csv_file), "Observation file has changed")
    require(report["results_sha256"] == check_manifest(run), "Different run")
    require(report["original_manifest_sha256"] == digest(run / "manifest.json"), "Different manifest")
    network = run / "inputs/network_links.csv"
    require(report["network_sha256"] == digest(network), "Different network")
    prior = read_json(run / "run.json")
    summary = read_json(run / "summary.json")
    for key, expected in (("model_build", prior["build"]), ("seed", str(prior["seed"])),
                          ("model_status", prior["model_status"]), ("region", summary["region"]),
                          ("adjusted", summary.get("constant_adjustment") is not None)):
        require(report[key] == expected, f"Different study metadata for {key}")
    for key, field in (("assignment", "assignment_converged"), ("feedback", "feedback_stable"),
                       ("converged", "converged")):
        require(report["convergence"][key] == summary["convergence"].get(field),
                f"Different convergence flag for {key}")
    data = list(observed(csv_file))
    require(len(data) == report["submitted"] == len(report["rows"]) > 0, "Missing observations")
    wanted = {r["link_id"] for r in data}
    links = {int(r["link_id"]): r for r in rows(network) if int(r["link_id"]) in wanted}
    volumes = {int(r["link_id"]): r for r in rows(run / "results/link_volumes.csv")
               if int(r["link_id"]) in wanted}
    crossings = {}
    stations = run / "results/external_stations.csv"
    if stations.exists():
        for station in rows(stations):
            for link in station["crossing_links"].split():
                crossings.setdefault(int(link), int(station["station_id"]))
    groups, lines = defaultdict(list), defaultdict(list)
    matched = 0
    for index, (raw, row) in enumerate(zip(data, report["rows"], strict=True), 1):
        require(all(row[k] == v for k, v in raw.items()), f"Different input at observation {index}")
        i, role, direction = raw["link_id"], raw["role"], raw["direction"]
        road, link = volumes.get(i), links.get(i)
        station = crossings.get(i)
        kind = road["class"] if road else None
        require(row["road_class"] == kind and row["boundary_station"] == station,
                f"Road class or station mismatch at observation {index}")
        assignable = road["assignable"] == "true" if road and "assignable" in road else None
        require(row["assignable"] is assignable, f"Assignment flag at observation {index}")
        ok = bool(road and link and assignable is not False and link["inside_region"] == "true"
                  and (direction == "AB" or link["two_way"] == "true")
                  and (role != "holdout" or station is None)
                  and all(raw[k] == int(link[k]) == int(road[k]) for k in ("a_node", "b_node"))
                  and raw["osm_way_id"] in map(int, link["osm_way_ids"].split(";")))
        require((row["excluded"] is None) == ok and (ok or bool(row["excluded"])),
                f"Inconsistent match at observation {index}")
        actual = raw["weekday_vehicles"]
        expected = None
        if ok:
            matched += 1
            ab, ba = float(road["daily_ab"]), float(road["daily_ba"] or 0)
            expected = {"AB": ab, "BA": ba, "total": ab + ba}[direction]
        error = expected - actual if ok else None
        measure(row["modeled"], expected, f"Volume at observation {index}")
        measure(row["difference"], error, f"Difference at observation {index}")
        measure(row["percent_difference"], 100 * error / actual if ok and actual else None,
                f"Percent at observation {index}")
        basis = "two_way" if direction == "total" else "directional"
        for road_class in {None, kind}:
            groups[role, basis, road_class].append((actual, expected))
        if raw["screenline"]:
            lines[role, raw["screenline"], raw["date"]].append((actual, expected))
    require(report["matched"] == matched, "Wrong match count")
    for items, saved, fields in ((groups, report["summaries"], ("role", "basis", "road_class")),
                                 (lines, report["screenlines"], ("role", "name", "date"))):
        for rec in saved:
            key = tuple(rec[k] for k in fields)
            require(key in items, "Duplicate or unexpected group")
            check_stats(rec, items.pop(key), line=items is lines)
        require(not items, "Missing group")
    return {"observations": len(data), "matched": matched, "summaries": len(report["summaries"]),
            "screenlines": len(report["screenlines"])}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("run", "csv", "report"):
        parser.add_argument(key, type=Path)
    args = parser.parse_args()
    print(json.dumps(comparison(args.run, args.csv, read_json(args.report)), indent=2))
