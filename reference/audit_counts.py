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


def check_layer(run, report, layer, role):
    """Compare a GIS layer with the independently checked rows and original geometry."""
    require(layer["type"] == "FeatureCollection" and layer["schema"] == "travel-model.weekday-links.v1",
            "Unknown count layer")
    require(role == layer["role"], "Different observation role")
    all_rows = [r for r in report["rows"] if r["role"] == role]
    good = [r for r in all_rows if r["excluded"] is None]
    require(len(all_rows) == layer["submitted"] and len(layer["features"]) == layer["matched"] == len(good) > 0,
            "Map coverage differs from the report")
    roads = read_json(run / "results/link_volumes.geojson")
    require(roads["attribution"] == layer["attribution"] and roads["license"] == layer["road_license"],
            "Road credit or license changed")
    lookup = {f["properties"]["link_id"]: f["geometry"] for f in roads["features"]}
    for site, feature in zip(good, layer["features"], strict=True):
        p = feature["properties"]
        require(p["sampling_group"] == site["group"], "Different sampling group")
        for name in ("site", "source", "screenline", "role", "date", "hours", "direction",
                     "weekday_vehicles", "osm_way_id", "link_id", "a_node", "b_node", "boundary_station"):
            require(p[name] == site[name], f"Different layer attribute {name}")
        for name in ("modeled", "difference", "percent_difference"):
            measure(p[name], site[name], name)
        measure(p["absolute_error"], abs(site["difference"]), "absolute error")
        for name in ("model_status", "model_build", "seed", "results_sha256", "csv_sha256", "adjusted"):
            require(p[name] == report[name], f"Changed layer identity {name}")
        require(p["shares_boundary_way"] is bool(site["shared_boundary_ways"]), "Changed station flag")
        line = lookup[site["link_id"]]
        shape = feature["geometry"]
        require(feature["type"] == "Feature" and line["type"] == shape["type"] == "LineString",
                "Incorrect road geometry type")
        coords = line["coordinates"]
        if site["direction"] == "BA":
            coords = coords[::-1]
        require(len(coords) == len(shape["coordinates"]) >= 2, "Vertex count differs")
        for point, original in zip(shape["coordinates"], coords, strict=True):
            require(len(point) == 2 and all(abs(x-y) <= 1e-12 for x, y in zip(point, original, strict=True)),
                    "Coordinate or travel direction differs")
    return len(good)


def comparison(run, csv_file, report):
    require(report["schema"] == "travel-model.weekday-counts.v1", "Unknown report schema")
    require(report["csv_sha256"] == digest(csv_file), "Observation file has changed")
    require(report["results_sha256"] == check_manifest(run), "Different run")
    require(report["original_manifest_sha256"] == digest(run / "manifest.json"), "Different manifest")
    network = run / "inputs/network_links.csv"
    require(report["network_sha256"] == digest(network), "Different network")
    require(report["road_map_sha256"] == digest(run / "results/link_volumes.geojson"), "Different road map")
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
    boundary_ways = {int(way) for road in rows(network) if int(road["link_id"]) in crossings
                     for way in road["osm_way_ids"].split(";")}
    groups, lines = defaultdict(list), defaultdict(list)
    unavailable = defaultdict(list)
    matched = 0
    for index, (raw, row) in enumerate(zip(data, report["rows"], strict=True), 1):
        require(all(row[k] == v for k, v in raw.items()), f"Different input at observation {index}")
        i, role, direction = raw["link_id"], raw["role"], raw["direction"]
        road, link = volumes.get(i), links.get(i)
        station = crossings.get(i)
        ways = set(map(int, link["osm_way_ids"].split(";"))) if road and link else set()
        require(row["shared_boundary_ways"] == sorted(ways & boundary_ways),
                f"Missing or unexpected boundary connection at observation {index}")
        kind = road["class"] if road else None
        require(row["road_class"] == kind and row["boundary_station"] == station,
                f"Road class or station mismatch at observation {index}")
        assignable = road["assignable"] == "true" if road and "assignable" in road else None
        require(assignable is not False or float(road["daily_total"]) == 0,
                f"Traffic on an unavailable link at observation {index}")
        require(row["assignable"] is assignable, f"Assignment flag at observation {index}")
        eligible = bool(road and link and link["inside_region"] == "true"
                  and (direction == "AB" or link["two_way"] == "true")
                  and (role != "holdout" or station is None)
                  and all(raw[k] == int(link[k]) == int(road[k]) for k in ("a_node", "b_node"))
                  and raw["osm_way_id"] in map(int, link["osm_way_ids"].split(";")))
        ok = eligible and assignable is not False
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
            if eligible and assignable is False:
                unavailable[role, basis, road_class].append(i)
        if raw["screenline"]:
            lines[role, raw["screenline"], raw["date"]].append((actual, expected))
    require(report["matched"] == matched, "Wrong match count")
    for items, saved, fields in ((groups, report["summaries"], ("role", "basis", "road_class")),
                                 (lines, report["screenlines"], ("role", "name", "date"))):
        for rec in saved:
            key = tuple(rec[k] for k in fields)
            require(key in items, "Duplicate or unexpected group")
            if items is groups:
                ids = unavailable[key]
                require(rec.get("unassignable_links") == len(set(ids))
                        and rec.get("unassignable_observations") == len(ids),
                        "Wrong number of excluded links or movements outside assignment")
            check_stats(rec, items.pop(key), line=items is lines)
        require(not items, "Missing group")
    return {"observations": len(data), "matched": matched, "summaries": len(report["summaries"]),
            "screenlines": len(report["screenlines"])}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("run", "csv", "report"):
        parser.add_argument(key, type=Path)
    for role in ("calibration", "holdout"):
        parser.add_argument("--" + role, type=Path, help="matched GeoJSON layer for this role")
    args = parser.parse_args()
    report = read_json(args.report)
    result = comparison(args.run, args.csv, report)
    for role in ("calibration", "holdout"):
        layer = getattr(args, role)
        if layer:
            result[role + "_links"] = check_layer(args.run, report, read_json(layer), role)
    print(json.dumps(result, indent=2))
