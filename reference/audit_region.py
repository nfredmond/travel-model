"""Reconcile one finished run against its public results and cached Census files.

Run with Python 3.11 or newer in the developer environment. No third-party
packages. Does not use the Rust readers or write into the cache or run.
All counts and values copied from the CSV into the map must agree exactly.
For sums in a different order allow 1e-10 relative or 1e-6 absolute error.
This checks bookkeeping. It cannot establish local predictive accuracy.
"""
from __future__ import annotations

import argparse
import array
import csv
import gzip
import hashlib
import heapq
import json
import math
import re
import sys
import zipfile
from collections import Counter, defaultdict
from pathlib import Path
from urllib.parse import urlsplit


PERIODS = ("EA", "AM", "MD", "PM", "EV")
# tm-run/src/lib.rs, Stage::ALL and Stage::id. The final attempt records
# one row per stage, even for a stage taken from an earlier attempt.
STAGES = ("fetch-data", "build-zones", "synthesize-population", "build-land-use",
          "build-networks", "connect-zones", "build-skims", "feedback-loop", "write-outputs")
# Travel Model One assignment hours, not the lengths of the departure-time bins.
CAPACITY_HOURS = dict(zip(PERIODS, (3, 4, 5, 4, 8), strict=True))
GAP_TARGETS = dict(zip(PERIODS, (0.003, 0.0005, 0.0005, 0.0005, 0.003), strict=True))
PCE = {"truck_single_unit": 1.5, "truck_combination": 2.0}
RESIDENT = ("drive_alone", "shared_ride_2", "shared_ride_3",
            "resident_external_auto", "resident_park_ride")


def require(condition, detail):
    if not condition:
        raise ValueError(detail)


def equal(actual, expected, where, *, exact=False):
    require(type(actual) in (int, float) and type(expected) in (int, float), f"{where} is not numeric")
    require(math.isfinite(actual) and math.isfinite(expected), f"{where} is not finite")
    ok = actual == expected if exact else math.isclose(
        actual, expected, abs_tol=1e-6, rel_tol=1e-10)
    require(ok, f"{where} has {actual}, expected {expected}")


def read_json(file):
    return json.loads(file.read_text(encoding="utf-8"))


def rows(file):
    with file.open(encoding="utf-8-sig", newline="") as source:
        yield from csv.DictReader(source)


def checked_path(root, rel, expected):
    file = (root / rel).resolve()
    require(file.is_relative_to(root.resolve()), f"Path outside the data folder {rel}")
    with file.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    require(digest == expected, f"SHA-256 mismatch for {rel}")
    return file


def check_sources(run, cache):
    """Verify the archived inventory against the exact cache, without making requests."""
    return check_source_records(read_json(run / "provenance.json")["ledger"]["records"], cache)


def check_source_records(records, cache):
    """Check a source inventory against the cache that supplied those files."""
    require(isinstance(records, list) and records, "No data source records")
    root = cache.resolve(strict=True)
    seen, publishers, undated = set(), set(), set()
    files = {}
    for number, record in enumerate(records, 1):
        require(isinstance(record, dict), f"Invalid source record {number}")
        for key in ("dataset_id", "title", "publisher", "source_url", "vintage", "vintage_method",
                    "retrieved_utc", "license", "attribution", "cache_path", "sha256"):
            require(isinstance(record.get(key), str) and record[key].strip(),
                    f"Missing {key} in source record {number}")
        url = urlsplit(record["source_url"])
        require(url.scheme in ("https", "http") and url.hostname and url.username is None,
                f"Invalid publisher URL in source record {number}")
        publishers.add(record["publisher"])
        name, vintage, rel = record["dataset_id"], record["vintage"], record["cache_path"]
        if not re.search(r"(?:19|20)[0-9]{2}", vintage):
            undated.add(name)
        # The native ledger identifies each record by dataset, vintage and path.
        # Two datasets can cite the same underlying file.
        identity = (name, vintage, rel)
        require(identity not in seen, f"Repeated data source record for {name}")
        seen.add(identity)
        require("\\" not in rel and ":" not in rel and not {"", ".", ".."}.intersection(rel.split("/")),
                f"Invalid cache path in source record {number}")
        file = root / rel
        require(file.resolve() == file and file.is_file(), f"Missing or redirected cache file {rel}")
        size = record.get("size_bytes")
        require(type(size) is int and size == file.stat().st_size, f"Wrong source file size for {rel}")
        if file not in files:
            checked_path(root, rel, record["sha256"])
            files[file] = (size, record["sha256"])
        require(files[file] == (size, record["sha256"]), f"Conflicting data source records for {rel}")
    return {"records": len(records), "files": len(files), "bytes": sum(s for s, _ in files.values()),
            "publishers": len(publishers), "no_year_in_vintage": sorted(undated)}


def model_digest(file, excluded):
    """Use JSON value boundaries to keep the original decimal and string bytes."""
    text = file.read_bytes().decode("utf-8")
    decoder = json.JSONDecoder()
    require(text.startswith("{\n") and text.endswith("\n}\n"),
            f"Unexpected output format in {file.name}")
    fields = {}
    pos = 2
    while pos < len(text) - 2:
        require(text.startswith('  "', pos), f"Expected a top-level field in {file.name}")
        key, colon = decoder.raw_decode(text, pos + 2)
        require(key not in fields, f"Duplicate field {key} in {file.name}")
        require(text.startswith(": ", colon), f"Expected a value for {key}")
        _, end = decoder.raw_decode(text, colon + 2)
        fields[key] = text[pos:end]
        if text[end:] == "\n}\n":
            break
        require(text.startswith(",\n", end), f"Unexpected text after {key}")
        pos = end + 2
    require(excluded <= fields.keys(), f"Expected {excluded} in {file.name}")
    body = ",\n".join(value for key, value in fields.items() if key not in excluded)
    return hashlib.sha256(("{\n" + body + "\n}\n").encode("utf-8")).hexdigest()


def model_paths(run):
    """Reconstruct the model inventory from the disk, independent of the manifest."""
    base = run.resolve(strict=True)
    folders = {"inputs", "results"}
    names = folders | {"run.json", "summary.json", "README.txt", "timings.json",
                       "notices.json", "provenance.json", "reality_check.json"}

    def walk(folder):
        for entry in sorted(folder.iterdir(), key=lambda item: item.name):
            if folder == run and entry.name not in names:
                continue
            rel = entry.relative_to(run)
            require(not entry.is_symlink() and entry.resolve(strict=True) == base / rel,
                    f"Redirected run path {rel}")
            if folder == run:
                require(entry.is_dir() == (entry.name in folders), f"Unexpected file type at {rel}")
            if entry.is_dir():
                yield from walk(entry)
            else:
                require(entry.is_file(), f"Expected an ordinary model file at {rel}")
                if not entry.name.endswith(".partial"):
                    yield rel.as_posix()

    return list(walk(run))


def check_manifest(run):
    record = run / "manifest.json"
    require(record.is_file() and not record.is_symlink() and
            record.resolve() == run.resolve() / record.name, "Expected an ordinary manifest")
    manifest = read_json(record)
    actual = model_paths(run)
    allowed = set(actual)
    varying = {"timings.json", "provenance.json", "notices.json", "reality_check.json"}
    projections = {
        "summary.json": ("sha256_without_reality_check", {"reality_check"}),
        "run.json": ("sha256_without_build", {"build", "run_key"}),
    }
    seen = set()
    digest = hashlib.sha256()
    for item in manifest["files"]:
        rel = item["path"]
        require(rel not in seen, f"Repeated manifest path {rel}")
        require(rel in allowed, f"Unexpected manifest path {rel}")
        fields = {"path", "sha256", "bytes", "repeats"}
        if rel in projections:
            fields.add(projections[rel][0])
        require(set(item) == fields, f"Unexpected checksum fields for {rel}")
        require(type(item["bytes"]) is int, f"Expected an integer byte count for {rel}")
        require(item["repeats"] is (rel not in varying), f"Unexpected repeat flag for {rel}")
        seen.add(rel)
        file = checked_path(run, rel, item["sha256"])
        equal(file.stat().st_size, item["bytes"], rel, exact=True)
        if item["repeats"]:
            checksum = item["sha256"]
            if rel in projections:
                key, excluded = projections[rel]
                checksum = model_digest(file, excluded)
                require(checksum == item[key], f"Projected checksum mismatch for {rel}")
            digest.update(f"{rel}\0{checksum}\n".encode("utf-8"))
    require(allowed == seen, f"Unlisted model files {sorted(allowed - seen)}")
    require(actual == [item["path"] for item in manifest["files"]], "Unexpected manifest order")
    require({"summary.json", "run.json", "results/link_volumes.csv", "results/link_volumes.geojson",
             "results/trips.csv", "results/zone_summary.csv", "inputs/zones.geojson", "README.txt",
             "notices.json", "timings.json", "provenance.json"} <= seen,
            "The manifest omits required files")
    description = read_json(run / "run.json")
    status = description.get("model_status")
    require(description.get("program") == "travel-model" and isinstance(status, str)
            and status.split()[:1] == ["uncalibrated"] and manifest.get("model_status") == status
            and read_json(run / "summary.json").get("model_status") == status,
            "Model name or uncalibrated status disagrees with the saved record")
    require(digest.hexdigest() == manifest["results_sha256"], "Results signature mismatch")
    return digest.hexdigest()


def check_observation_inputs(run):
    """Independently verify the working files needed to rebuild observations."""
    saved = read_json(run / "manifest.json")
    if "observation_inputs" not in saved:
        return {"verified": False, "reason": "The earlier build did not record these checksums."}
    records = saved["observation_inputs"]
    check_reconstruction_files(run, records)
    return {"verified": True, "files": len(records)}


def check_reconstruction_files(run, records, *, legacy=False):
    """An older comparison can have used a named cache and no saved fetch record."""
    required = {"work/state/zones.json", "work/state/network.json", "work/feedback/state.json"}
    optional = {"work/state/external.json"}
    (optional if legacy else required).update({"work/resume.json", "work/state/fetch.json"})
    require(isinstance(records, dict) and required <= records.keys() <= required | optional,
            "Incomplete or unexpected observation reconstruction inventory")
    for rel in sorted(required | optional):
        file = run / rel
        require(file.resolve() == run.resolve() / rel and not file.is_symlink(),
                f"Redirected reconstruction file {rel}")
        if rel not in records:
            require(not file.exists(), f"Unrecorded reconstruction file {rel}")
            continue
        item = records[rel]
        require(isinstance(item, dict) and set(item) == {"bytes", "sha256"} and
                type(item["bytes"]) is int, f"Malformed reconstruction record for {rel}")
        require(file.is_file(), f"Missing reconstruction file {rel}")
        checked_path(run, rel, item["sha256"])
        equal(file.stat().st_size, item["bytes"], rel, exact=True)


def check_replays(runs):
    """Check each saved result independently before calling it a repeat."""
    require(len(runs) >= 2, "A repeat check needs at least two run folders")
    timing_records = set()
    attempts = []
    for index, run in enumerate(runs):
        signature = check_manifest(run)
        model = read_json(run / "run.json")
        seed, build, key = model["seed"], model["build"], model["run_key"]
        require(type(seed) is int and seed >= 0 and isinstance(build, str) and build
                and isinstance(key, str) and key, "Missing run identity or seed")
        if index == 0:
            baseline = (seed, build, key, signature)
        else:
            require(seed == baseline[0], f"Different seed in repeat {index}")
            require(build == baseline[1], f"Different engine build in repeat {index}")
            require(key == baseline[2], f"Different model settings in repeat {index}")
            require(signature == baseline[3], f"Different model inputs or results in repeat {index}")

        # A copied folder can have the right signature without a second run.
        raw = (run / "timings.json").read_bytes()
        timing_id = hashlib.sha256(raw).digest()
        require(timing_id not in timing_records, "A repeated timing record cannot prove another run")
        timing_records.add(timing_id)
        timing = json.loads(raw)
        workers = timing["threads"]
        # tm_run::RunOptions records the requested setting. Zero selects workers automatically.
        require(type(workers) is int and workers >= 0, "Invalid worker count")
        stages = timing["timings"]["stages"]
        require(tuple(s["stage"] for s in stages) == STAGES, "Unexpected model stages or order")
        require(all(type(s["resumed"]) is bool for s in stages), "Invalid resumed stage flag")
        attempts.append({"threads": workers, "resumed_stages": [
            s["stage"] for s in stages if s["resumed"]]})
    return {"seed": baseline[0], "build": baseline[1], "results_sha256": baseline[3],
            "runs": attempts}


def check_pack(run, pack):
    """Verify the shipped donor separately from the run's internal consistency."""
    record = read_json(run / "run.json")
    saved = record["model_pack"]
    label = record["model_status"]
    require(label.casefold().split()[:1] == ["uncalibrated"],
            "The run has no uncalibrated label")
    for name in ("summary", "manifest"):
        require(read_json(run / f"{name}.json")["model_status"] == label,
                f"Different model status in {name}.json")

    # Rebuild the pack digest from relative UTF-8 names and individual hashes.
    # Do not assume the default config is the only one a run could have used.
    require(pack.is_dir(), "Missing model pack folder")
    paths = []
    for file in pack.rglob("*"):
        require(not file.is_symlink() and file.resolve().is_relative_to(pack.resolve()),
                "Unexpected link in model pack")
        if file.is_file():
            require(not file.name.endswith(".partial"), "Incomplete model pack file")
            paths.append(file.relative_to(pack).as_posix())
    digest = hashlib.sha256()
    for rel in sorted(paths):
        with (pack / rel).open("rb") as stream:
            checksum = hashlib.file_digest(stream, "sha256").hexdigest()
        digest.update(f"{rel}\0{checksum}\n".encode("utf-8"))
    require(digest.hexdigest() == saved["sha256_of_files"], "Model pack SHA-256 mismatch")
    metadata = read_json(pack / "pack.json")
    fields = ("name", "title", "status", "source", "license", "coefficients_origin",
              "estimation_survey", "region", "dollar_year", "known_limits", "notes")
    require(all(key in metadata for key in fields), "Incomplete donor description")
    require(saved["name"] == metadata["name"], "Donor name mismatch")
    require(saved.get("facts") == {key: metadata[key] for key in fields},
            "Saved model pack facts are missing or differ from the supplied donor")
    return {"name": saved["name"], "sha256": digest.hexdigest(), "files": len(paths),
            "fields": len(fields), "model_status": label}


def check_capacity(row, classes, length, lanes, above):
    """Rebuild passenger car equivalents and overloaded lane miles from the CSV."""
    key = row["link_id"]
    assigned = []
    total_lanes = 0
    for direction in ("ab", "ba") if row["two_way"] == "true" else ("ab",):
        count = float(row[f"lanes_{direction}"])
        capacity = float(row[f"capacity_vph_{direction}"])
        require(math.isfinite(count) and count > 0 and math.isfinite(capacity) and capacity > 0,
                f"Invalid lanes or capacity on link {key}")
        total_lanes += count
        for period, hours in CAPACITY_HOURS.items():
            voc = float(row[f"voc_{direction}_{period}"])
            vehicles = float(row[f"volume_{direction}_{period}"])
            pce = voc * capacity * hours
            # Each vehicle counts as 1 to 2 passenger cars. Empty means zero
            # in both units, including very small (fractional) assigned loads.
            require((vehicles == 0) == (voc == 0) and
                    vehicles * (1 - 1e-10) <= pce <= 2 * vehicles * (1 + 1e-10),
                    f"Impossible passenger car equivalents on link {key} {direction} {period}")
            assigned.append(pce)
            if row["inside_region"] == "true" and voc > 1:
                above[period] += count * length
    equal(total_lanes, lanes, f"Lanes on link {key}", exact=True)
    equal(math.fsum(assigned), math.fsum(v * PCE.get(c, 1) for c, v in classes.items()),
          f"Daily passenger car equivalents on link {key}")
    return total_lanes * length


def check_road_identity(link, row, props):
    """A matched site needs the same physical road, endpoints and travel direction."""
    key = row["link_id"]
    require(all(row[k] == link[k] for k in ("link_id", "a_node", "b_node", "two_way", "inside_region")),
            f"Input and output road identity differ on link {key}")
    for k in ("a_node", "b_node"):
        require(type(props.get(k)) is int and props[k] == int(row[k]), f"Map {k} differs on link {key}")
    for k in ("assignable", "inside_region"):
        require(row[k] in ("true", "false") and props.get(k) is (row[k] == "true"),
                f"Map {k} differs on link {key}")
    require(row["assignable"] == "true" or float(row["daily_total"]) == 0,
            f"Assigned traffic on a road marked unavailable at link {key}")
    ways = [int(v) for v in link["osm_way_ids"].split(";")]
    require(props.get("osm_way_ids") == ways and all(type(v) is int for v in props["osm_way_ids"]),
            f"Map OSM way IDs differ on link {key}")


def check_roads(results, summary):
    collection = read_json(results / "link_volumes.geojson")
    features = {str(f["properties"]["link_id"]): f["properties"]
                for f in collection["features"]}
    count = len(features)
    require(count and count == len(collection["features"]), "Missing or duplicate map links")
    sums = Counter()
    link_traffic = {}
    mismatches = Counter()
    maxima = Counter()
    above = Counter()
    require(summary["roads"]["capacity_hours_by_period"] == CAPACITY_HOURS,
            "Assignment capacity hours differ from Travel Model One")
    network = None
    for row in rows(results / "link_volumes.csv"):
        key = row["link_id"]
        require(key in features, f"Duplicate or unmapped table link {key}")
        props = features.pop(key)
        require(row.get("two_way") in ("true", "false"), f"Invalid two_way on link {key}")
        two_way = row["two_way"] == "true"
        require(props.get("two_way") is two_way, f"Map two_way missing or wrong on link {key}")
        if "assignable" in row or "assignable" in props:
            require("assignable" in row, f"Missing assignment flag in table on link {key}")
            if network is None:
                network = rows(results.parent / "inputs/network_links.csv")
            link = next(network, None)
            require(link is not None, f"Missing network record for link {key}")
            check_road_identity(link, row, props)
        for field, value in row.items():
            if field.endswith("_ba") or "_ba_" in field:
                require((value not in (None, "")) == two_way,
                        f"Reverse direction field {field} disagrees with two_way on link {key}")
            elif (field.endswith("_ab") or "_ab_" in field) and value in (None, ""):
                raise ValueError(f"Missing forward direction field {field} on link {key}")
        values = {k: float(v or 0) for k, v in row.items()
                  if k.startswith(("volume_", "voc_", "daily_"))}
        require(all(math.isfinite(v) and v >= 0 for v in values.values()),
                f"Invalid traffic value on link {key}")
        daily = values["daily_total"]
        expected = dict(daily_volume=daily, daily_ab=values["daily_ab"],
                        daily_ba=values["daily_ba"], max_voc=float(row["max_voc"]))
        for p in PERIODS:
            expected[f"volume_{p}"] = values[f"volume_ab_{p}"] + values[f"volume_ba_{p}"]
            expected[f"voc_{p}"] = max(values[f"voc_ab_{p}"], values[f"voc_ba_{p}"])
            maxima[p] = max(maxima[p], expected[f"voc_{p}"])
        for field, value in expected.items():
            require(math.isfinite(value) and value >= 0, f"Invalid {field} on link {key}")
            if type(props.get(field)) not in (int, float) or props[field] != value:
                mismatches[field] += 1
                if props.get(field) == 0 and value > 0:
                    mismatches[f"{field}_false_zero"] += 1
        for field in ("ref", "name", "class", "model_status"):
            require(props[field] == row[field], f"{field} differs on link {key}")
        require(row["model_status"] == summary["model_status"], f"Status differs on link {key}")
        equal(sum(expected[f"volume_{p}"] for p in PERIODS), daily, f"Periods on link {key}")
        for direction in ("ab", "ba"):
            equal(sum(values[f"volume_{direction}_{p}"] for p in PERIODS),
                  values[f"daily_{direction}"], f"Direction {direction} on link {key}")
        equal(max(expected[f"voc_{p}"] for p in PERIODS), expected["max_voc"],
              f"Highest ratio on link {key}", exact=True)
        classes = {k[6:]: v for k, v in values.items()
                   if k.startswith("daily_") and k not in ("daily_ab", "daily_ba", "daily_total")}
        equal(sum(classes.values()), daily, f"Vehicle classes on link {key}")
        length = float(row["length_mi"])
        require(math.isfinite(length) and length >= 0, f"Invalid length on link {key}")
        require(row["inside_region"] in ("true", "false"), f"Invalid inside flag on link {key}")
        lane_miles = check_capacity(row, classes, length, props["lanes"], above)
        link_traffic[key] = daily
        sums["all_links"] += daily * length
        if row["inside_region"] == "true":
            sums["lane_miles"] += lane_miles
            sums["inside_region"] += daily * length
            sums["inside_region_residents"] += sum(classes.get(c, 0) for c in RESIDENT) * length
            sums["park_ride"] += classes.get("resident_park_ride", 0) * length
    if network is not None:
        require(next(network, None) is None, "The input network has extra links")
    require(not features, f"{len(features)} links are only in the map")
    require(not mismatches, f"Map differs from road table {dict(mismatches)}")
    require(collection.get("unrounded_traffic") is True, "Map lacks its precision flag")
    for k in ("all_links", "inside_region", "inside_region_residents"):
        equal(summary["totals"][f"vehicle_miles_daily_assigned_{k}"], sums[k], f"Vehicle miles {k}")
    if summary.get("park_ride"):
        equal(summary["park_ride"]["assigned_miles_inside_region"], sums["park_ride"], "Lot miles")
    ratios = summary["roads"]["volume_to_capacity_by_period"]
    require([r["period"] for r in ratios] == list(PERIODS), "Unexpected road ratio periods")
    for row in ratios:
        period = row["period"]
        equal(row["highest"], maxima[period], period, exact=True)
        share = above[period] / sums["lane_miles"] if sums["lane_miles"] else 0
        equal(row["share_of_lane_miles_over_1_inside_region"], share,
              f"Lane miles over capacity in {period}")
    return link_traffic


def check_convergence(summary, settings):
    """Recompute each stopping decision from the reported changes and gaps."""
    def finite(x):
        return type(x) in (int, float) and math.isfinite(x)

    c = summary["convergence"]
    options = settings["feedback"]
    limit = options["converge_percent"]
    cap = options["max_iterations"]
    shares = options["sample_shares"]
    require(finite(limit) and limit > 0 and finite(c["threshold_percent"])
            and c["threshold_percent"] == limit, "Invalid feedback threshold")
    require(type(cap) is int and cap > 0 and isinstance(shares, list)
            and all(finite(s) and 0 < s <= 1 for s in shares), "Invalid feedback schedule")
    require(c["assignment_gap_targets"] == GAP_TARGETS, "Unexpected assignment gap targets")
    phases = {None: cap}
    if "constant_adjustment" in settings:
        adjusted = settings["constant_adjustment"]["loop_iterations_after"]
        require(type(adjusted) is int and adjusted > 0, "Invalid adjusted iteration cap")
        phases = {"borrowed constants": cap, "adjusted constants": adjusted}
    rows = c["iterations"]
    require(isinstance(rows, list) and rows, "No feedback iterations")
    n = 0
    for phase, maximum in phases.items():
        previous_full = None
        averaged = 0
        for attempt in range(1, maximum + 1):
            require(n < len(rows), f"Feedback stopped early in {phase or 'single'} loop")
            row = rows[n]
            n += 1
            label = f"Iteration {n}"
            require(type(row["iteration"]) is int and row["iteration"] == n
                    and row.get("phase") == phase, f"{label} out of sequence or in wrong phase")
            expected = 1
            if phase != "adjusted constants" and attempt < maximum and attempt <= len(shares):
                expected = shares[attempt - 1]
            share = row["sample_share"]
            require(finite(share) and share == expected, f"{label} unexpected sample share")
            full = share == 1
            averaged = averaged + 1 if full == previous_full else 1
            require(type(row["iterations_averaged"]) is int and row["iterations_averaged"] == averaged,
                    f"{label} wrong number of assignments averaged")
            comparable = full and previous_full is True
            previous_full = full
            changes = [row["volume_change_percent"], row["skim_change_percent"]]
            from_zero = row.get("volume_change_from_zero", False)
            require(type(from_zero) is bool, f"{label} invalid zero baseline flag")
            tested = comparable and not from_zero
            if from_zero:
                require(comparable and changes[0] is None and finite(changes[1]) and changes[1] >= 0,
                        f"{label} invalid zero baseline comparison")
            elif tested:
                require(all(finite(x) and x >= 0 for x in changes), f"{label} invalid changes")
            else:
                require(changes == [None, None], f"{label} compares nonconsecutive full assignments")
            stable = tested and max(changes) < limit
            assignments = row["assignment"]
            require([a["period"] for a in assignments] == list(PERIODS),
                    f"{label} missing or misordered period")
            met = True
            for a in assignments:
                period = a["period"]
                gap = a["final_relative_gap"]
                require(gap is None or (finite(gap) and gap >= 0), f"{label} invalid gap for {period}")
                passed = gap is not None and gap <= GAP_TARGETS[period]
                require(a["converged"] is passed, f"{label} incorrect assignment status for {period}")
                met = met and passed
            stopped = stable and met
            require(row["converged"] is stopped, f"{label} wrong convergence decision")
            if stopped:
                break
    require(n == len(rows), "Extra iterations after the stopping point")
    for field, expected in (("tested", tested), ("feedback_stable", stable),
                            ("assignment_converged", met), ("converged", stopped)):
        require(c[field] is expected, f"Incorrect final {field} flag")
    count = c["full_population_iterations_averaged_in_link_volumes"]
    require(full and type(count) is int and count == averaged, "Wrong final link volume average")
    return {"iterations": n, "tested": tested, "feedback_stable": stable,
            "assignment_converged": met, "converged": stopped, "full_iterations_averaged": count}


def road_minutes(link, direction, hours, load):
    """Apply the delay curve from network_links.csv to an assigned PCE load."""
    raw = float(link[f"{direction}_time_min"])
    capacity = hours * float(link[f"{direction}_capacity_vph"])
    require(raw >= 0 and capacity > 0 and math.isfinite(raw + capacity), "Invalid road cost or capacity")
    t = max(raw, 1e-5)
    ratio = load / capacity
    curve = link.get("volume_delay_curve", "bpr")
    if curve == "bpr":
        alpha = float(link[f"{direction}_bpr_alpha"])
        beta = float(link[f"{direction}_bpr_beta"])
        require(alpha >= 0 and beta > 0 and math.isfinite(alpha + beta), "Invalid BPR coefficients")
        return t * (1 + alpha * ratio ** beta) if load > 0 else t
    require(curve == "akcelik", f"Unknown delay curve {curve}")
    delay = float(link[f"{direction}_akcelik_delay_h2"])
    require(math.isfinite(delay) and delay >= 0, "Invalid Akcelik delay")
    z = ratio - 1
    return t + 15 * (z + math.sqrt(z * z + 16 * delay * ratio))


def skim_minutes(graph, access):
    """One multi-source search per origin. A connector can only start or finish a trip."""
    for origin, departures in access.items():
        best = {}
        queue = list(departures)
        heapq.heapify(queue)
        while queue:
            minutes, node = heapq.heappop(queue)
            if node in best:
                continue
            best[node] = minutes
            for following, cost in graph.get(node, ()):
                if following not in best:
                    heapq.heappush(queue, (minutes + cost, following))
        times = {}
        for destination, arrivals in access.items():
            if origin == destination:
                continue
            t = min((best.get(node, math.inf) + cost for cost, node in arrivals), default=math.inf)
            require(math.isfinite(t), f"Cannot drive from zone {origin} to {destination}")
            times[destination] = t
        require(times, "Need two zones to check intrazonal travel time")
        # The diagonal is half the nearest other zone's time before the minimum.
        times[origin] = min(times.values()) / 2
        for destination in access:
            yield max(0.01, times[destination])


def reachable_roads(network, attachments):
    """Physical links on a directed walk between any two car access points.

    This identifies potential access, before considering travel costs, zone
    pair demand or the restrictions on intermediate station crossings.
    """
    forward, reverse = defaultdict(set), defaultdict(set)
    for r in network:
        a, b = int(r["a_node"]), int(r["b_node"])
        require(r["two_way"] in ("true", "false"), "Missing road direction")
        forward[a].add(b)
        reverse[b].add(a)
        if r["two_way"] == "true":
            forward[b].add(a)
            reverse[a].add(b)

    def reachable(edges):
        reached, pending = set(), set(attachments)
        while pending:
            reached.update(pending)
            pending = set().union(*(edges.get(i, ()) for i in pending)) - reached
        return reached

    starts, ends = reachable(forward), reachable(reverse)
    return {r["link_id"] for r in network
            if int(r["a_node"]) in starts and int(r["b_node"]) in ends}


def check_eligibility(run, network, traffic):
    built = read_json(run / "work/state/network.json")["car"]["links"]
    require(len(built) == len(traffic), "Saved road list has a different size")
    core = {str(link["id"]) for link in built if link["core"]}
    extra = set()
    external = run / "work/state/external.json"
    if external.is_file():
        nodes = {int(r["node_id"]) for r in rows(run / "inputs/zone_connectors.csv") if r["mode"] == "car"}
        for station in rows(run / "results/external_stations.csv"):
            nodes.update(map(int, station["nodes"].split()))
        extra = reachable_roads(network, nodes) - core
        require(sorted(map(int, extra)) == read_json(external)["usable_edge_links"],
                "Station-connected links differ from connector reachability")
    for link, row in zip(built, traffic, strict=True):
        key = row["link_id"]
        require(str(link["id"]) == key and row["assignable"] in ("true", "false")
                and (key in core or key in extra) == (row["assignable"] == "true"),
                f"Assignment eligibility differs on link {key}")


def check_feedback_state(run, summary):
    """Cross-check working state and reconstruct a final pair of raw assignments."""
    c = summary["convergence"]
    state = read_json(run / "work/feedback/state.json")
    count = c["full_population_iterations_averaged_in_link_volumes"]
    require(state["finished"] is True and state["average_is_full"] is True
            and type(state["averaged"]) is int and state["averaged"] == count and count > 0
            and state["converged"] is c["converged"]
            and state["iterations"] == c["iterations"], "Feedback state disagrees with summary")
    means, final = state["volumes"], state["last_full_assigned"]
    require(len(means) == len(PERIODS) and final and len(final) == len(PERIODS),
            "Missing final period assignments")
    network = list(rows(run / "inputs/network_links.csv"))
    traffic = list(rows(run / "results/link_volumes.csv"))
    require(network and len(traffic) == len(network), "Different input and output road counts")
    classes = [k[6:] for k in traffic[0] if k.startswith("daily_")
               and k not in ("daily_ab", "daily_ba", "daily_total")]
    ordered = ["drive_alone", "shared_ride_2", "shared_ride_3", "external_auto",
               "commercial_light", "truck_single_unit", "truck_combination",
               "resident_external_auto", "resident_park_ride"]
    require(classes == ordered[:len(classes)] and len(classes) in (3, 8, 9),
            "Unexpected assignment class list or order")
    weights = [PCE.get(k, 1) for k in classes]
    for record in means + final:
        require(record["pce"] == weights and all(type(w) in (int, float) for w in record["pce"]),
                "Passenger car equivalents differ from class list")
        for d in ("ab", "ba"):
            require(len(record[d]) == len(classes) and all(len(v) == len(network) for v in record[d]),
                    "Assignment dimensions do not match the road table")
    if "assignable" in traffic[0]:
        check_eligibility(run, network, traffic)
    for i, (link, row) in enumerate(zip(network, traffic, strict=True)):
        key = link["link_id"]
        require(link["two_way"] in ("true", "false")
                and all(link[k] == row[k] for k in ("link_id", "a_node", "b_node", "two_way")),
                f"Road ID, endpoints or directions differ on link {key}")
        for d in ("ab", "ba") if link["two_way"] == "true" else ("ab",):
            for source, field in (("capacity_vph", "capacity_vph"), ("time_min", "free_flow_min")):
                equal(float(link[f"{d}_{source}"]), float(row[f"{field}_{d}"]),
                      f"Road {field} on link {key} {d}", exact=True)
        for k, name in enumerate(classes):
            daily = math.fsum(v[d][k][i] for v in means for d in ("ab", "ba"))
            equal(daily, float(row[f"daily_{name}"]), f"Class average on link {key} for {name}")
    nodes = {int(link[k]) for link in network for k in ("a_node", "b_node")}
    access = {}
    for z in rows(run / "inputs/zone_crosswalk.csv"):
        zone = int(z["zone_id"])
        require(zone not in access, f"Duplicate zone {zone} in crosswalk")
        access[zone] = []
    for a in rows(run / "inputs/zone_connectors.csv"):
        if a["mode"] == "car":
            t = float(a["time_min"])
            require(math.isfinite(t) and t > 0, "Invalid connector travel time")
            zone, node = int(a["zone_id"]), int(a["node_id"])
            require(zone in access and node in nodes, f"Unknown connector endpoint {zone} to {node}")
            access[zone].append((t, node))
    require(access and all(access.values()), "Missing car connectors")
    old_volumes, volume_deltas, old_times, time_deltas = [], [], [], []
    for p, mean, latest in zip(PERIODS, means, final, strict=True):
        hours = CAPACITY_HOURS[p]
        before, after = defaultdict(list), defaultdict(list)
        for i, (link, row) in enumerate(zip(network, traffic, strict=True)):
            a, b = int(link["a_node"]), int(link["b_node"])
            for d, start, end in (("ab", a, b), ("ba", b, a)):
                avg = [v[i] for v in mean[d]]
                last = [v[i] for v in latest[d]]
                label = f"link {link['link_id']} {d} {p}"
                require(all(type(x) in (int, float) and math.isfinite(x) and x >= 0
                            for x in avg + last), f"Invalid vehicle load on {label}")
                if d == "ba" and link["two_way"] == "false":
                    require(not any(avg + last), f"Reverse traffic on a one-way {label}")
                    continue
                equal(math.fsum(avg), float(row[f"volume_{d}_{p}"]), f"Directional average on {label}")
                load = math.fsum(x * w for x, w in zip(avg, weights, strict=True))
                implied = float(row[f"voc_{d}_{p}"]) * hours * float(link[f"{d}_capacity_vph"])
                equal(implied, load, f"Directional passenger car equivalents on {label}")
                equal(road_minutes(link, d, hours, load), float(row[f"time_min_{d}_{p}"]),
                      f"Congested time on {label}")
                if count == 1:
                    require(avg == last, f"Single assignment differs from its average on {label}")
                elif count > 2:
                    # A longer average cannot reveal the preceding assignment. The sum
                    # of all earlier nonnegative loads must still cover the remainder.
                    require(all(count * x >= y or math.isclose(count * x, y, abs_tol=1e-6, rel_tol=1e-10)
                                for x, y in zip(avg, last, strict=True)),
                            f"Last load exceeds all assignments combined on {label}")
                if count != 2:
                    continue
                # Each stored mean is (previous + latest) / 2, by direction and class.
                previous = [2 * x - y for x, y in zip(avg, last, strict=True)]
                require(min(previous) >= 0, f"Negative reconstructed load on {label}")
                old_volumes.append(math.fsum(previous))
                volume_deltas.append(math.fsum(abs(x - y) for x, y in zip(previous, last, strict=True)))
                for g, flows in ((before, previous), (after, last)):
                    minutes = road_minutes(link, d, hours, math.fsum(x * w for x, w in zip(flows, weights, strict=True)))
                    require(math.isfinite(minutes) and minutes > 0, f"Invalid road time on {label}")
                    g[start].append((end, minutes))
        if count == 2:
            for x, y in zip(skim_minutes(before, access), skim_minutes(after, access), strict=True):
                old_times.append(x)
                time_deltas.append(abs(y - x))
    result = {"averaged": count, "links": len(network), "classes": len(classes),
              "zones": len(access), "reconstructed_last_pair": count == 2}
    if count == 2:
        require(len(old_times) == len(PERIODS) * len(access)**2, "Incomplete skim matrix")
        base, diff = math.fsum(old_volumes), math.fsum(volume_deltas)
        last = c["iterations"][-1]
        new_traffic = base == 0 and diff > 0
        require(last.get("volume_change_from_zero", False) is new_traffic, "Wrong zero traffic baseline")
        volume = None if new_traffic else (100 * diff / base if base else 0)
        if new_traffic:
            require(last["volume_change_percent"] is None, "Expected undefined volume change")
        else:
            equal(volume, last["volume_change_percent"], "Reconstructed volume change")
        time = 100 * math.fsum(time_deltas) / math.fsum(old_times)
        equal(time, last["skim_change_percent"], "Reconstructed travel time change")
        result.update(volume_change_percent=volume, skim_change_percent=time,
                      skim_cells_per_assignment=len(old_times))
    return result


def demand_distances(run, zone_ids):
    """Read just the fixed DIST matrix. The remaining matrices can be several GB."""
    path = run / "work/state/skims.bin"
    with path.open("rb") as f:
        line = f.readline(16 * 1024 * 1024)
        require(line.endswith(b"\n"), "Missing or oversized skim header")
        head = json.loads(line)
        names = head["names"]
        require(names.count("DIST") == 1 and len(names) == len(set(names)), "Invalid skim names")
        require(all(type(z) is int for z in head["zones"]) and head["zones"] == sorted(zone_ids),
                "Unexpected skim zone order")
        cells = len(zone_ids) ** 2
        require(path.stat().st_size == len(line) + cells * len(names) * 8, "Wrong skim file size")
        f.seek(len(line) + cells * names.index("DIST") * 8)
        values = array.array("d")
        values.fromfile(f, cells)
    if sys.byteorder != "little":
        values.byteswap()
    require(all(math.isfinite(v) and v > 0 for v in values), "Invalid DIST value")
    return values


def mode_group(mode):
    if mode in ("DRIVEALONEFREE", "DRIVEALONEPAY"):
        return "drive_alone"
    if mode in ("SHARED2FREE", "SHARED2PAY", "SHARED3FREE", "SHARED3PAY"):
        return "shared_ride"
    if mode in ("WALK", "BIKE"):
        return mode.lower()
    if mode.startswith(("DRIVE_", "WALK_")):
        return "transit"
    require(mode in ("TAXI", "TNC_SINGLE", "TNC_SHARED"), f"Unclassified mode {mode}")
    return "ride_hail"


def check_demand(run, summary, *, working=False):
    """Recount the six regional travel modes before changes for boundary travel and trucks."""
    results = run / "results"
    totals = summary["totals"]
    modes = summary["mode_shares"]
    n = summary["region"]["zones"]
    require(type(n) is int and n > 0, "Invalid number of demand zones")
    zones = range(1, n + 1)
    geoid, jobs = {}, {}
    for row in rows(run / "inputs/zone_crosswalk.csv"):
        z = int(row["zone_id"])
        require(z in zones and z not in geoid and row["geoid"][:5] in summary["region"]["counties"],
                f"Invalid zone crosswalk at {z}")
        geoid[z] = row["geoid"]
    for row in rows(run / "inputs/land_use.csv"):
        z = int(row["TAZ"])
        require(z in zones and z not in jobs, f"Invalid land use zone {z}")
        jobs[z] = int(row["TOTEMP"])
    require(len(geoid) == len(jobs) == n and len(set(geoid.values())) == n,
            "Missing or duplicate demand zones")
    observed = {z: Counter() for z in zones}
    distances = demand_distances(run, zones) if working else None

    def records(table, key):
        seen = set()
        for row in rows(results / (table + ".csv")):
            i = int(row[key])
            require(i not in seen, f"Duplicate {key} {i}")
            require(row["model_status"] == summary["model_status"], f"Wrong model status in {table}")
            seen.add(i)
            yield i, row

    def flag(row, key):
        require(row[key] in ("True", "False"), f"Invalid {key} flag")
        return row[key] == "True"

    homes, sizes, people = {}, {}, {}
    for h, row in records("households", "household_id"):
        z = int(row["home_zone_id"])
        require(z in zones, f"Unknown home zone for household {h}")
        homes[h], sizes[h] = z, int(row["hhsize"])
        require(sizes[h] > 0 and int(row["auto_ownership"]) >= 0, f"Invalid household totals for {h}")
        observed[z]["households"] += 1
        observed[z]["vehicles"] += int(row["auto_ownership"])
    students = home_workers = 0
    for p, row in records("persons", "person_id"):
        h, z = int(row["household_id"]), int(row["home_zone_id"])
        require(homes.get(h) == z, f"Unknown household or wrong home zone for person {p}")
        people[p] = h
        worker = flag(row, "is_worker")
        observed[z]["persons"] += 1
        observed[z]["resident_workers"] += worker
        students += flag(row, "is_student")
        home_workers += worker and flag(row, "work_from_home")
        for column, metric in (("workplace_zone_id", "workers_placed"), ("school_zone_id", "students_placed")):
            placed = int(row[column])
            if placed > 0:
                require(placed in zones, f"Unknown {column} for person {p}")
                observed[placed][metric] += 1
    require(Counter(people.values()) == sizes, "Household sizes differ from the person table")

    # Count actual roster members rather than using the party size as the only evidence.
    rosters = defaultdict(set)
    for _, row in records("joint_tour_participants", "participant_id"):
        t, h, p = (int(row[k]) for k in ("tour_id", "household_id", "person_id"))
        require(people.get(p) == h and p not in rosters[t], f"Invalid joint participant on tour {t}")
        rosters[t].add(p)
    tours, tour_modes = {}, Counter()
    for t, row in records("tours", "tour_id"):
        h, p = int(row["household_id"]), int(row["person_id"])
        require(people.get(p) == h, f"Tour {t} has no matching person and household")
        party = 1
        if row["tour_category"] == "joint":
            members = rosters.pop(t, set())
            require(len(members) >= 2 and all(people[k] == h for k in members), f"Invalid joint tour {t}")
            party = len(members)
        require(party == int(row["number_of_participants"]), f"Wrong participant count on tour {t}")
        tours[t] = p, party
        tour_modes[mode_group(row["tour_mode"])] += party
    require(not rosters, "Roster without a corresponding joint tour")

    trip_modes, groups, purposes = Counter(), Counter(), Counter()
    within, miles_by_mode = Counter(), Counter()
    trip_count = 0
    for i, row in records("trips", "trip_id"):
        t, p, h = (int(row[k]) for k in ("tour_id", "person_id", "household_id"))
        require(t in tours and tours[t][0] == p and people.get(p) == h, f"Trip {i} has no matching tour")
        o, d = int(row["origin"]), int(row["destination"])
        require(o in zones and d in zones, f"Unknown endpoint on trip {i}")
        mode, party = row["trip_mode"], tours[t][1]
        group = mode_group(mode)
        trip_count += 1
        trip_modes[mode] += party
        groups[group] += party
        purposes[row["purpose"]] += party
        observed[o]["trips_produced"] += party
        observed[d]["trips_attracted"] += party
        observed[o][group] += party
        if o == d:
            within[mode] += party
        if distances is not None:
            miles = distances[(o - 1) * n + d - 1] * party
            observed[o]["miles"] += miles
            miles_by_mode[mode] += miles

    # The MTC trip matrix uses 3.33 occupants in the 3+ shared ride category.
    def vehicles(counter):
        return math.fsum((counter[mode + "FREE"] + counter[mode + "PAY"]) / occupancy
                         for mode, occupancy in (("DRIVEALONE", 1), ("SHARED2", 2), ("SHARED3", 3.33)))

    def total(key):
        return math.fsum(v[key] for v in observed.values())

    pt, tt = sum(trip_modes.values()), sum(tour_modes.values())
    exact = dict(households_simulated=len(homes), persons_simulated=len(people), students=students,
                 workers=total("resident_workers"), workers_at_home=home_workers,
                 workers_placed_in_region=total("workers_placed"), students_placed_in_region=total("students_placed"),
                 jobs_in_region_lodes=sum(jobs.values()), tour_records=len(tours), person_tours=tt,
                 trip_records=trip_count, person_trips=pt, ride_hail_person_trips_not_assigned=groups["ride_hail"])
    for key, expected in exact.items():
        equal(totals[key], expected, key, exact=True)
    for key, actual, expected in (("Trips by purpose", summary["trips_by_purpose"], purposes),
                                  ("Person trips by mode", modes["person_trips_by_mode"], trip_modes)):
        require(set(expected) == set(actual), f"{key} differ")
        for group, count in expected.items():
            equal(actual[group], count, f"{key} {group}", exact=True)
    for key, counter, denom in (("person_trips", groups, pt), ("person_tours", tour_modes, tt)):
        require(set(modes[key]) == set(counter), f"Missing or unexpected {key} mode")
        for mode, count in counter.items():
            equal(modes[key][mode], count / denom, f"{key} share for {mode}")
    v, inside = vehicles(trip_modes), vehicles(within)
    rates = dict(vehicle_trips_daily=v, vehicle_trips_intrazonal_not_assigned=inside,
                 share_of_vehicle_trips_intrazonal=inside / v if v else 0,
                 tours_per_person=tt / max(1, len(people)), trips_per_person=pt / max(1, len(people)),
                 vehicles_per_household=total("vehicles") / max(1, len(homes)))
    if distances is not None:
        rates["vehicle_miles_daily_from_trips"] = vehicles(miles_by_mode)
    for key, expected in rates.items():
        equal(totals[key], expected, key)

    seen_zones = set()
    for z, row in records("zone_summary", "zone_id"):
        require(z in zones and geoid[z] == row["geoid"], f"Wrong zone identifier at {z}")
        seen_zones.add(z)
        counts = observed[z]
        counts["jobs"] = jobs[z]
        counts["jobs_minus_workers_placed"] = jobs[z] - counts["workers_placed"]
        for key in ("households", "persons", "resident_workers", "workers_placed", "students_placed",
                    "jobs", "jobs_minus_workers_placed", "trips_produced", "trips_attracted"):
            equal(float(row[key]), counts[key], f"Zone {z} {key}", exact=True)
        origins = counts["trips_produced"]
        if origins and distances is None:
            counts["miles"] = float(row["average_trip_miles"]) * origins
        checks = {"vehicles_per_household": ("vehicles", counts["households"]),
                  "average_trip_miles": ("miles", origins)}
        for mode in ("drive_alone", "shared_ride", "bike", "walk", "transit", "ride_hail"):
            checks["share_" + mode] = mode, origins
        for key, (field, denom) in checks.items():
            if denom:
                equal(float(row[key]), counts[field] / denom, f"Zone {z} {key}")
            else:
                require(row[key] == "", f"Zone {z} {key} has no denominator")
    require(len(seen_zones) == n, "Incomplete zone summary")
    equal(totals["average_trip_miles"], total("miles") / max(1, pt), "average_trip_miles")
    return dict(zones=n, households=len(homes), people=len(people), tours=len(tours), person_tours=tt,
                trip_records=trip_count, person_trips=pt, vehicle_trips_before_adjustments=v,
                distance_source="DIST" if working else "zone averages")


def check_periods(summary):
    totals = summary["totals"]
    by_period = totals["vehicle_trips_by_period"]
    demand = summary["convergence"]["iterations"][-1]["assignment"]
    require([r["period"] for r in by_period] == list(PERIODS), "Unexpected assignment periods")
    for row, original in zip(by_period, demand, strict=True):
        require(row["period"] == original["period"], "Period order differs")
        for field in ("vehicle_trips", "intrazonal_vehicle_trips"):
            equal(row[field], original[field], f"{row['period']} {field}", exact=True)
        require(0 <= row["intrazonal_vehicle_trips"] <= row["vehicle_trips"] + 1e-6,
                "Within-zone demand exceeds demand")
    total = sum(r["vehicle_trips"] for r in demand)
    equal(total, totals["road_demand_vehicle_trips_daily"], "Daily road demand")
    equal(sum(r["intrazonal_vehicle_trips"] for r in demand),
          totals["road_demand_intrazonal_vehicle_trips"], "Within-zone demand")
    ext = summary.get("external_and_trucks")
    if ext:
        equal(sum(r["daily_vehicle_trips"] for r in ext["by_class"]), total, "Class demand")
    return total


def check_crossings(results, summary, traffic):
    ext = summary.get("external_and_trucks")
    if not ext:
        return None
    gates = list(rows(results / "station_crossings.csv"))
    ids = {r["station_id"] for r in gates}
    equal(len(ids), len(gates), "Distinct station IDs", exact=True)
    equal(len(ids), ext["stations"], "Stations in the summary", exact=True)
    trip_ends = Counter()
    for row in rows(results / "external_trips.csv"):
        daily = float(row["daily"])
        equal(sum(float(row[f"trips_{p}"]) for p in PERIODS), daily, "External trip periods")
        for end in ("origin", "destination"):
            if row[end] in ids:
                trip_ends[row[end]] += daily
    audit = ext["crossing_audit"]
    assigned_links = set()
    for row in gates:
        sid = row["station_id"]
        links = row["crossing_links"].split()
        require(links and len(set(links)) == len(links) and assigned_links.isdisjoint(links),
                f"Missing or repeated crossing link at station {sid}")
        assigned_links.update(links)
        assigned = sum(traffic[k] for k in links)
        equal(assigned, float(row["assigned_crossings"]), f"Crossings at station {sid}")
        equal(trip_ends[sid], float(row["final_trip_ends"]), f"Trip ends at station {sid}")
        difference = assigned - float(row["mean_trip_ends"])
        equal(difference, float(row["assigned_minus_demand"]), f"Station {sid} balance")
        if row["directionally_connected"] == "true":
            require(difference >= -1e-6, f"Station {sid} has trips bypassing its crossing")
    for k in ("assigned_crossings", "final_trip_ends", "mean_trip_ends", "assigned_minus_demand"):
        equal(sum(float(r[k]) for r in gates), audit["totals"][k], f"Station total {k}")
    ramps = list(rows(results / "freeway_ramps.csv"))
    require(len({r["link_id"] for r in ramps}) == len(ramps), "Duplicate ramp link")
    groups = {tuple(g["station_ids"]) for g in audit["ramp_totals"]}
    for row in ramps:
        require((int(row["station_a"]), int(row["station_b"])) in groups,
                "Ramp does not belong to a summary corridor")
        equal(float(row["assigned_vehicles"]), traffic[row["link_id"]], "Ramp traffic")
        if row["hpms_aadt"]:
            equal(float(row["assigned_vehicles"]) - float(row["hpms_aadt"]),
                  float(row["assigned_minus_aadt"]), "Ramp count difference")
    for group in audit["ramp_totals"]:
        subset = [r for r in ramps if [int(r["station_a"]), int(r["station_b"])] == group["station_ids"]]
        for k in ("assigned_vehicles", "assigned_minus_aadt"):
            equal(sum(float(r[k] or 0) for r in subset), group[k], f"Ramp total {k}")
    return {"stations": len(ids), "ramps": len(ramps),
            "crossings_above_demand": audit["totals"]["assigned_minus_demand"]}


def boundary_counts(results):
    """An HPMS object ID is unique only within one state and publication year."""
    direct = {}
    for file, key in (("external_stations.csv", "hpms_objectid"),
                      ("freeway_ramps.csv", "hpms_objectids")):
        for row in rows(results / file):
            if row.get("used_for_reservation", "true") != "true":
                continue
            for ident in row[key].split():
                index = row["hpms_state_fips"], int(row["hpms_year"]), int(ident)
                value = int(row["hpms_aadt"])
                require(direct.setdefault(index, value) == value, f"Conflicting count for {index}")
    return direct


def check_routes(check, results, *, required=False):
    """Recompute the comparison from individual section matches and boundary records.

    This tests grouping, eligibility, weights, signs and sorting. It cannot
    verify whether the original geometric match chose the right highway.
    """
    rows_by_key = [t for c in check.get("comparisons", []) if c["key"] == "traffic_volumes"
                   for t in c["tables"] if t["key"] == "route_differences"]
    if not rows_by_key:
        require(not required, "Missing HPMS route table")
        return {"verified": False, "reason": "No route table in this saved comparison"}
    require(len(rows_by_key) == 1, "Duplicate route tables")
    table = rows_by_key[0]
    columns = [c["key"] for c in table["columns"]]
    require(columns == ["difference", "count_vmt", "model_vmt", "vmt_difference",
                        "matched_miles", "count_sections", "example_link"], "Unexpected route columns")
    direct = boundary_counts(results)
    require(direct, "Route table without identified boundary inputs")
    detail = check["traffic_detail"]
    matches = {(m["layer"]["state_fips"], m["layer"]["year"], m["objectid"]): m
               for m in detail["matches"]}
    require(len(matches) == len(detail["matches"]), "Duplicate HPMS section identities")
    require(direct.keys() <= matches.keys(), "Missing direct input in the HPMS release")
    for key, vehicles in direct.items():
        equal(matches[key]["aadt"], vehicles, f"Boundary input {key}", exact=True)
    examples = {}
    totals = {}
    for g in detail["count_sections"]:
        state, year = g["layer"]["state_fips"], g["layer"]["year"]
        route = g["route_id"]
        keys = [(state, year, i) for i in g["sections"]]
        require(keys and len(set(keys)) == len(keys) and all(k in matches for k in keys),
                f"Unknown or repeated section on {route}")
        parts = [matches.pop(k) for k in keys]
        require(all(p["route_id"] == route and p["aadt"] == g["aadt"] for p in parts),
                f"Wrong route or count on {route}")
        used = any(k in direct for k in keys)
        require(g["direct_model_input"] is used, f"Wrong input role on {route}")
        matched = [p for p in parts if p["model_volume"] is not None]
        full = sum(p["length_mi"] for p in parts)
        miles = sum(p["length_mi"] for p in matched)
        equal(g["length_mi"], full, f"Section miles on {route}")
        equal(g["matched_length_mi"], miles, f"Matched miles on {route}")
        require((g["model_volume"] is None) == (not matched), f"Missing modeled value on {route}")
        if used or not matched or miles < full * 0.5:
            continue
        model = math.fsum(p["model_volume"] * p["length_mi"] for p in matched)
        equal(g["model_volume"] * miles, model, f"Combined model volume on {route}")
        counted = math.fsum(p["aadt"] * p["length_mi"] for p in matched)
        key = f"{state}-{year}-{route}"
        totals.setdefault(key, []).append((counted, model, miles))
        for p in matched:
            if p["main_link"] is not None:
                gap = abs(p["model_volume"] - p["aadt"]) * p["length_mi"]
                examples.setdefault(key, []).append((-gap, p["objectid"], str(p["main_link"])))
    require(not matches, "Omitted HPMS section identities")
    require(totals and len(totals) == len(table["rows"]), "Unexpected number of routes")
    ranked = []
    for key, values in totals.items():
        count, model, miles = (math.fsum(col) for col in zip(*values, strict=True))
        gap = model - count
        pct = 100 * gap / count if count else None
        ranked.append((key, (gap, count, model, pct, miles, len(values))))
    ranked.sort(key=lambda r: (-abs(r[1][0]), r[0]))
    selected_ids = {min(options)[2] for options in examples.values()}
    roads = {r["link_id"]: (r["name"].strip(), r["ref"].strip())
             for r in rows(results / "link_volumes.csv") if r["link_id"] in selected_ids}
    require(roads.keys() == selected_ids, "Unmapped example link")
    for row, (key, expected) in zip(table["rows"], ranked, strict=True):
        require(row["key"] == key, f"Unexpected route order at {key}")
        example = row["cells"][-1]
        if key in examples:
            ident = min(examples[key])[2]
            require(example == {"text": ident}, f"Wrong example road on {key}")
            road, ref = roads[ident]
            name = f"{road} ({ref})" if road and ref and road != ref else road or ref
            if name:
                require(row["label"].endswith(f" · {name}"), f"Wrong road label on {key}")
        else:
            require(example.get("missing") and "text" not in example, f"No example road on {key}")
        for name, cell, value in zip(columns[:-1], row["cells"][:-1], expected, strict=True):
            if value is None:
                require(cell.get("missing") and "number" not in cell, f"Undefined percent on {key}")
            else:
                equal(cell["number"], value, f"{key} {name}", exact=name == "count_sections")
    return {"verified": True, "routes": len(ranked), "direct_source_sections": len(direct),
            "count_sections": sum(v[-1] for _, v in ranked),
            "count_vmt": math.fsum(v[1] for _, v in ranked),
            "model_vmt": math.fsum(v[2] for _, v in ranked),
            "largest_gap": {"key": ranked[0][0], "difference": ranked[0][1][0]}}


def census_rows(file, *columns):
    """Project only required fields while streaming the published CSV."""
    with gzip.open(file, "rt", encoding="utf-8-sig", newline="") as source:
        rdr = csv.reader(source)
        header = next(rdr)
        indices = []
        for field in columns:
            require(header.count(field) == 1, f"Expected one {field} in {file.name}")
            indices.append(header.index(field))
        for row in rdr:
            yield tuple(row[i] for i in indices)


def county_names(records, cache):
    """Read the study's Census Gazetteer directly, keeping historical codes separate."""
    gaz = [r for r in records if r["dataset_id"] == "census-gazetteer-counties"]
    if not gaz:
        return None, {}
    require(len(gaz) == 1, "Ambiguous Gazetteer edition")
    record = gaz[0]
    path = checked_path(cache, record["cache_path"], record["sha256"])
    with zipfile.ZipFile(path) as archive:
        members = [n for n in archive.namelist() if n.lower().endswith(".txt")]
        require(len(members) == 1, "Expected one national counties file")
        lines = archive.read(members[0]).decode("utf-8-sig").splitlines()
    names = {}
    for row in csv.DictReader(lines, delimiter="|" if "|" in lines[0] else "\t"):
        geoid = row["GEOID"].strip()
        require(geoid not in names, f"Duplicate county {geoid} in the Gazetteer")
        names[geoid] = row["NAME"].strip() + ", " + row["USPS"].strip()
    return int(record["vintage"]), names


def check_county_rows(report, outgoing, incoming, years, gazetteer):
    """Reconstruct county totals, vintages and order from public source files."""
    # Census state FIPS positions, including the gaps and Puerto Rico.
    codes = ("- AL AK - AZ AR CA - CO CT DE DC FL GA - HI ID IL IN IA KS KY LA ME MD MA MI MN "
             "MS MO MT NE NV NH NJ NM NY NC ND OH OK OR PA - RI SC SD TN TX UT VT VA - WA WV "
             "WI WY").split()
    states = {f"{i:02}": state for i, state in enumerate(codes) if state != "-"} | {"72": "PR"}
    edition, names = gazetteer
    require(report["gazetteer_year"] == edition, "Wrong county name year")
    counties = sorted(k for k in set(outgoing) | set(incoming) if incoming[k] or outgoing[k])

    def year(k):
        require(len(k) == 5 and k.isascii() and k.isdigit(), f"Invalid county code {k}")
        return years.get(states.get(k[:2]))

    def order(k):
        if year(k) is None:
            require(outgoing[k] == 0, f"Undated jobs in {k}")
            return (1, 0, k)
        return (0, -incoming[k] - outgoing[k], k)

    rows = report["rows"]
    require([r["geoid"] for r in rows] == sorted(counties, key=order),
            "Unexpected outside counties or job order")
    for r in rows:
        k = r["geoid"]
        require(r["name"] == names.get(k), f"Wrong name for {k}")
        require(r["workplace_year"] == year(k), f"Wrong workplace year for {k}")
        if year(k) is None:
            require(r["resident_jobs_there"] is None, f"Missing jobs shown as known for {k}")
        else:
            equal(r["resident_jobs_there"], outgoing[k], f"Resident jobs in {k}", exact=True)
        equal(r["local_jobs_held_by_their_residents"], incoming[k], f"Jobs held from {k}", exact=True)
    return len(rows)


def check_commuting(run, cache, summary):
    """An independent count by workplace and home county, including interstate pairs."""
    records = read_json(run / "provenance.json")["ledger"]["records"]
    counties = set(summary["region"]["counties"])
    states = {c[:2] for c in counties}
    zones = {r["geoid"] for r in rows(run / "results" / "zone_summary.csv")}
    ext = summary["external_and_trucks"]
    saved = ext["commuting"]
    basis = saved["basis"]
    year = basis["study_year"]
    require(basis["job_type"] == "JT01" and basis["outbound_read"],
            "The recount requires a primary-job run with the auxiliary files")
    require(summary["lodes"]["employment_job_type"] == "JT00", "Wrong employment definition")
    data = {}
    for r in records:
        name = r["dataset_id"]
        if name.startswith("lodes8-") and (
            name.endswith("-JT01") or name.startswith("lodes8-wac-") or name == "lodes8-xwalk-ct"
        ):
            require(name not in data, f"Multiple vintages of {name}")
            data[name] = (r["vintage"], checked_path(cache, r["cache_path"], r["sha256"]))
    changed = {}
    if "09" in states:
        file = data["lodes8-xwalk-ct"][1]
        changed = {g: county + g[5:] for g, county in census_rows(file, "tabblk2020", "cty")}

    def current(block):
        return changed[block] if changed and block.startswith("09") else block

    mains = {k.split("-")[3] for k in data if k.startswith("lodes8-od-main-")}
    require(len(mains) == len(states), "Missing study state OD table")
    counts = Counter()
    road = Counter()
    outgoing, incoming, years = Counter(), Counter(), {}
    earlier = {}
    for usps in sorted(mains):
        for table, job_type, bucket, field in (
            ("rac", "JT01", "residents_all", "h_geocode"),
            ("wac", "JT01", "jobs_all", "w_geocode"),
            ("wac", "JT00", "employment", "w_geocode"),
        ):
            vintage, file = data[f"lodes8-{table}-{usps}-S000-{job_type}"]
            if job_type == "JT01":
                equal(int(vintage), year, file.name, exact=True)
            for block, jobs in census_rows(file, field, "C000"):
                if current(block)[:5] in counties:
                    counts[bucket] += int(jobs)
        require(f"lodes8-od-aux-{usps}-JT01" in data, f"No auxiliary table for {usps}")

    for name, (vintage, file) in sorted(data.items()):
        if not name.startswith("lodes8-od-"):
            continue
        usps = name.split("-")[3]
        old = int(vintage) < year
        require(years.setdefault(usps.upper(), int(vintage)) == int(vintage),
                f"Mixed job years for {usps}")
        require(int(vintage) <= year and not (old and usps in mains),
                f"Inconsistent study year in {file.name}")
        from_region = 0
        for work, home, jobs in census_rows(file, "w_geocode", "h_geocode", "S000"):
            work, home = current(work), current(home)
            hi, wi = home[:5] in counties, work[:5] in counties
            if not (hi or wi):
                continue
            n = int(jobs)
            require(n >= 0, f"Negative job count in {file.name}")
            if hi and wi:
                counts["residents_work_in"] += n
                counts["jobs_held_by_residents"] += n
                if home[:2] != work[:2]:
                    counts["interstate_inside"] += n
                bucket = "resident_jobs_inside"
            elif hi:
                from_region += n
                if work[:2] in states:
                    counts["residents_work_out_same_states"] += n
                elif old:
                    counts["residents_work_other_states_earlier"] += n
                else:
                    counts["residents_work_other_states"] += n
                bucket = "resident_jobs_outside"
            else:
                counts["jobs_held_same_states" if home[:2] in states else "jobs_held_other_states"] += n
                bucket = "jobs_held_by_nonresidents"
            zoned = (home if hi else work)[:12] in zones
            road[bucket if zoned else "jobs_without_zone"] += n
            if zoned and hi != wi:
                if hi:
                    outgoing[work[:5]] += n
                else:
                    incoming[home[:5]] += n
        if old:
            earlier[usps.upper()] = (int(vintage), from_region)

    expect_earlier = {r["usps"]: (r["year"], r["jobs_from_region"]) for r in basis["earlier_states"]}
    require(earlier == expect_earlier, "Earlier work states, years or counts differ")
    for k in ("resident_jobs_inside", "resident_jobs_outside",
              "jobs_held_by_nonresidents", "jobs_without_zone"):
        equal(saved[k], road[k], k, exact=True)
    equal(summary["totals"]["jobs_in_region_lodes"], counts["employment"], "All jobs", exact=True)
    counts["residents_unaccounted"] = (counts["residents_all"] - counts["residents_work_in"]
                                      - counts["residents_work_out_same_states"]
                                      - counts["residents_work_other_states"])
    comparisons = read_json(run / "reality_check.json")["comparisons"]
    flows = next(c for c in comparisons if c["key"] == "home_to_work_flows")
    table = next(t for t in flows["tables"] if t["key"] == "external")
    cells = {r["key"]: r["cells"] for r in table["rows"]}
    required = {"residents_all", "residents_work_in", "residents_work_out_same_states",
                "residents_work_other_states", "residents_unaccounted", "jobs_all",
                "jobs_held_by_residents", "jobs_held_same_states", "jobs_held_other_states"}
    if counts["residents_work_other_states_earlier"]:
        required.add("residents_work_other_states_earlier")
        require("number" not in cells["residents_work_other_states_earlier"][1],
                "Earlier jobs were given a same-year share")
    require(required <= cells.keys(), "Missing commuting comparison rows")
    for k in required:
        equal(cells[k][0]["number"], counts[k], k, exact=True)
    checked = None
    if "outside_counties" in saved:
        require(isinstance(saved["outside_counties"], dict), "Missing county breakdown")
        checked = check_county_rows(saved["outside_counties"], outgoing, incoming, years,
                                    county_names(records, cache))
    return {"study_year": year, "jobs": dict(counts), "earlier_states": earlier, "outside_counties": checked,
            "road_inputs": dict(road), "files_verified": len(data)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    parser.add_argument("--repeat", type=Path, action="append", default=[], metavar="FOLDER",
                        help="Verify another run with the same seed, build, settings and results. "
                             "Use once for each additional run.")
    parser.add_argument("--cache", type=Path, help="Also recount primary jobs from the Census files")
    parser.add_argument("--all-sources", action="store_true",
                        help="Require each recorded source file in the supplied cache and verify its metadata and bytes")
    parser.add_argument("--pack", type=Path,
                        help="Require an exact donor digest and saved source, units and limits")
    parser.add_argument("--feedback-state", action="store_true",
                        help="Check temporary assignment files and independently route the last pair when possible")
    parser.add_argument("--require-routes", action="store_true",
                        help="Reject absent route tables, including older or incomplete checks")
    args = parser.parse_args()
    if args.all_sources and not args.cache:
        parser.error("--all-sources requires --cache")
    run = args.run
    replays = check_replays([run, *args.repeat]) if args.repeat else None
    signature = replays["results_sha256"] if replays else check_manifest(run)
    summary = read_json(run / "summary.json")
    traffic = check_roads(run / "results", summary)
    findings = {
        "results_sha256": signature,
        "demand": check_demand(run, summary, working=args.feedback_state),
        "road_links": len(traffic),
        "convergence": check_convergence(summary, read_json(run / "run.json")),
        "road_demand": check_periods(summary),
        "crossings": check_crossings(run / "results", summary, traffic),
    }
    reality = run / "reality_check.json"
    findings["hpms"] = check_routes(read_json(reality) if reality.is_file() else {},
                                    run / "results", required=args.require_routes)
    if replays:
        findings["repeatability"] = replays
    if args.feedback_state:
        findings["observation_inputs"] = check_observation_inputs(run)
        findings["feedback_state"] = check_feedback_state(run, summary)
    if args.pack:
        findings["model_pack"] = check_pack(run, args.pack)
    if args.cache:
        findings["commutes"] = check_commuting(run, args.cache, summary)
    if args.all_sources:
        findings["sources"] = check_sources(run, args.cache)
    print(json.dumps(findings, indent=2))


if __name__ == "__main__":
    main()
