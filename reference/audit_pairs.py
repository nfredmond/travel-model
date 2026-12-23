"""Independently check a paired adjustment report against complete saved runs.

Developer check for the v1 report and complete inputs. Fail closed if a
measurement is missing or changed. A failed audit is not a reason to drop
a seed. Inspect the source tables and the unavailable measures instead.
"""
import argparse
import hashlib
import json
import math
import statistics as stats
from collections import Counter
from pathlib import Path

from audit_comparison import TARGETS, check_targets, observed_targets
from audit_counts import digest, measure
from audit_region import check_manifest, mode_group, read_json, require


class SavedNumber(str):
    """Retain the source spelling, including exponents, for the byte check only."""


def signature(data):
    def compact(item):
        if isinstance(item, SavedNumber):
            return str(item)
        if isinstance(item, list):
            return "[" + ",".join(compact(v) for v in item) + "]"
        if isinstance(item, dict):
            return "{" + ",".join(compact(k) + ":" + compact(v) for k, v in item.items()) + "}"
        return json.dumps(item, ensure_ascii=False, allow_nan=False)

    return hashlib.sha256(compact(data).encode("utf-8")).hexdigest()


def check_inputs(report, pair, run):
    """Rebuild fingerprints from the already verified study, not report values."""
    files = read_json(run / "manifest.json")["files"]
    inputs = {f["path"]: f["sha256"] for f in files if f["path"].startswith("inputs/")
              and not f["path"].startswith("inputs/adjusted_constants/")}
    require(inputs and signature(dict(sorted(inputs.items()))) == pair["common_inputs_sha256"],
            f"Different starting inputs for seed {pair['seed']}")

    records = read_json(run / "provenance.json")["ledger"]["records"]
    fields = ("dataset_id", "vintage", "sha256", "size_bytes")
    inventory = [{k: r[k] for k in fields} for r in records]
    inventory.sort(key=lambda r: tuple(r.values()))
    require(inventory and signature(inventory) == report["sources_sha256"],
            "Different source files or vintages")

    # The engine writes structured JSON in the same field order it fingerprints.
    # Parsing a float and printing it with Python can change its exponent format.
    settings = json.loads((run / "run.json").read_bytes(), parse_float=SavedNumber)
    shared = {k: v for k, v in settings.items()
              if k not in ("seed", "run_key", "model_status", "constant_adjustment")}
    require(signature(shared) == report["settings_sha256"], "Different model settings")
    check = json.loads((run / "reality_check.json").read_bytes(), parse_float=SavedNumber)
    sections = check["traffic_detail"]["count_sections"]
    for row in sections:
        if row["model_volume"] is not None:
            row["model_volume"] = 0.0
    require(signature(sections) == report["hpms_frame_sha256"],
            "Different HPMS sections, counts, coverage or input use")


def target_gaps(check):
    tables = {(c["key"], t["key"]): t for c in check["comparisons"] for t in c["tables"]}

    def lookup(group, table, row, col):
        t = tables[group, table]
        index = [c["key"] for c in t["columns"]].index(col)
        entry, = [r for r in t["rows"] if r["key"] == row]
        return entry["cells"][index]["number"]

    values = {}
    for group, keys, field in [
            ("vehicles_available", ["0", "1", "2", "3", "4+"], "households"),
            ("commute_mode", ["drove_alone", "carpool", "transit", "bicycle", "walk"], "workers")]:
        # Reconstruct the two denominators from counts, not the application's shares.
        totals = [[lookup(group, "region", key, side + "_" + field) for key in keys]
                  for side in ("model", "acs")]
        model, acs = [[100 * n / sum(x) for n in x] for x in totals]
        for k, a, b in zip(keys, model, acs, strict=True):
            values[f"gap.{group}.{k}"] = abs(a - b)
    dist = ("commute_distance", "measures", "mean_straight")
    predicted = lookup(*dist, "model")
    observed = lookup(*dist, "lodes")
    values["gap.commute_distance.mean_straight"] = 100 * abs(predicted - observed) / observed
    return values


def traffic(check):
    sections = [s for s in check["traffic_detail"]["count_sections"]
                if s.get("direct_model_input") is False and s["model_volume"] is not None
                and 2 * s["matched_length_mi"] >= s["length_mi"]]
    require(sections, "No eligible HPMS sections")
    obs = [s["aadt"] for s in sections]
    err = [s["model_volume"] - s["aadt"] for s in sections]
    miles = [s["matched_length_mi"] for s in sections]

    def vmt(volumes):
        return math.fsum(a * b for a, b in zip(volumes, miles, strict=True))

    return len(obs), {
        "hpms_percent_rmse": 100 * math.sqrt(stats.fmean(e * e for e in err)) / stats.fmean(obs),
        "hpms_vmt_difference_pct": 100 * vmt(err) / vmt(obs),
    }


def transit_percent(summary):
    """Independently count transit trips before dividing by all person trips."""
    def count(x):
        return type(x) in (int, float) and math.isfinite(x) and x >= 0 and x == int(x)

    n = summary["totals"].get("person_trips")
    modes = summary.get("mode_shares") or {}
    trips = modes.get("person_trips_by_mode")
    shares = modes.get("person_trips")
    require(count(n) and n > 0, "No positive person trip count")
    require(isinstance(trips, dict) and isinstance(shares, dict), "Missing mode inventory")
    totals = Counter()
    for mode, value in trips.items():
        require(count(value), f"Invalid person trips for {mode}")
        totals[mode_group(mode)] += int(value)
    require(sum(totals.values()) == n and totals.keys() == shares.keys(),
            "Incomplete person trip inventory")
    for group, value in totals.items():
        require(type(shares[group]) in (int, float), f"Missing share for {group}")
        measure(shares[group], value / n, f"Mode share for {group}")
    return 100 * totals["transit"] / n


def values(check, summary, report):
    n, data = traffic(check)
    require(report["hpms_compared_sections"] == n, "Different section coverage")
    data.update(target_gaps(check))
    for key in ("average_trip_miles", "road_demand_vehicle_trips_daily", "trips_per_person",
                "vehicle_miles_daily_assigned_inside_region",
                "vehicle_miles_daily_assigned_inside_region_residents"):
        data[key] = summary["totals"][key]
    data["transit_share_pct"] = transit_percent(summary)
    return data


def check_metric(metric, rows, seeds):
    key = metric["key"]
    require(metric["paired"] == len(rows) == len(metric["values"]), f"Missing pair for {key}")
    changes = []
    for row, seed, (a, b) in zip(metric["values"], seeds, rows, strict=True):
        require(row["seed"] == seed, "Incorrect observation order")
        changes.append(b - a)
        for name, value in (("borrowed", a), ("adjusted", b), ("change", b - a)):
            measure(row[name], value, f"{key} {seed} {name}")
    summary = metric["summary"]
    require(summary is not None, f"Missing pooled result for {key}")
    for name, expected in [
            ("mean_borrowed", stats.fmean(x for x, _ in rows)),
            ("mean_adjusted", stats.fmean(y for _, y in rows)),
            ("mean_change", stats.fmean(changes)), ("sd_change", stats.stdev(changes)),
            ("min_change", min(changes)), ("max_change", max(changes))]:
        measure(summary[name], expected, f"{key} {name}")
    # Check exact signs using the unrounded saved measurements. Reconstructed
    # shares can differ by a rounding bit when the true change is zero.
    for name, sign in (("increases", 1), ("decreases", -1)):
        require(summary[name] == sum(v["change"] * sign > 0 for v in metric["values"]),
                f"Wrong {name} for {key}")


def audit(report, folders):
    require(report["schema"] == "travel-model.adjustment-pairs.v1", "Unknown paired report")
    paired = {p["seed"]: p for p in report["pairs"]}
    cases = {}
    common_targets = None
    for run in folders:
        results = check_manifest(run)
        settings = read_json(run / "run.json")
        seed = settings["seed"]
        role = "adjusted" if "constant_adjustment" in settings else "borrowed"
        require(str(seed) in paired, f"Missing seed {seed}")
        check_inputs(report, paired[str(seed)], run)
        if role == "adjusted":
            require(settings["constant_adjustment"] == report["adjustment_settings"],
                    f"Different adjustment settings for seed {seed}")
        require((seed, role) not in cases, f"Repeated {role} folder for seed {seed}")
        require(report["model_build"] == settings["build"] and report["counties"] == settings["counties"]
                and report["pack_sha256"] == settings["model_pack"]["sha256_of_files"]
                and report["network_sha256"] == digest(run / "inputs/network_links.csv"),
                "Report describes a different study")
        summary = read_json(run / "summary.json")
        comparison = read_json(run / "reality_check.json")
        frame = observed_targets(comparison)
        require(frame.keys() == TARGETS.keys() and all(frame.values()),
                f"Incomplete target observations for seed {seed}")
        if common_targets is None:
            common_targets = frame
        require(frame == common_targets, f"Different target dates or values for seed {seed}")
        if role == "adjusted":
            confirmed = check_targets(summary["constant_adjustment"], comparison, summary["reality_check"])
            require(confirmed == len(TARGETS), f"Unconfirmed adjustment targets for seed {seed}")
        identity = dict(model_status=settings["model_status"], results_sha256=results,
                        manifest_sha256=digest(run / "manifest.json"))
        for k in ("converged", "assignment_converged", "feedback_stable"):
            identity[k] = summary["convergence"].get(k)
        cases[seed, role] = identity, values(comparison, summary, report)
    seeds = [str(i) for i in sorted({k[0] for k in cases})]
    require(len(seeds) >= 2 and len(cases) == 2 * len(seeds), "Incomplete input pairs")
    require(seeds == [p["seed"] for p in report["pairs"]], "Missing, reordered or unexpected seeds")
    matched = []
    for pair in report["pairs"]:
        seed = int(pair["seed"])
        a, b = [cases[seed, role] for role in ("borrowed", "adjusted")]
        require(pair["borrowed"] == a[0] and pair["adjusted"] == b[0],
                f"Different folder identity or convergence for seed {seed}")
        matched.append((a[1], b[1]))
    settled = all(info[k] is True for info, _ in cases.values()
                  for k in ("converged", "assignment_converged", "feedback_stable"))
    require(report["all_converged"] is settled, "Incorrect convergence statement")
    keys = set(matched[0][0])
    require(sorted(keys) == sorted(m["key"] for m in report["metrics"]), "Wrong metric inventory")
    for m in report["metrics"]:
        k = m["key"]
        check_metric(m, [(a[k], b[k]) for a, b in matched], seeds)
    def magnitude(case):
        return abs(case["hpms_vmt_difference_pct"]), case["hpms_percent_rmse"]

    for name, sign in (("closer_vmt_higher_rmse", 1), ("farther_vmt_lower_rmse", -1)):
        expected = []
        for seed, (a, b) in zip(seeds, matched, strict=True):
            va, ra = magnitude(a)
            vb, rb = magnitude(b)
            if sign * (va - vb) > 0 and sign * (rb - ra) > 0:
                expected.append(seed)
        require(report["traffic_tradeoffs"][name] == expected, f"Wrong seeds for {name}")
    return {"seeds": seeds, "verified_folders": len(cases), "measures_per_pair": len(keys),
            "all_converged": settled}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("runs", type=Path, nargs="+")
    args = parser.parse_args()
    print(json.dumps(audit(read_json(args.report), args.runs), indent=2))
