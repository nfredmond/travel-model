"""Verify a later public-data comparison against a finished study, offline.

Use a separately recorded receipt hash to identify a particular comparison.
A consistent export alone cannot prove its origin or the accuracy of the model.
"""
import argparse
from datetime import datetime
import hashlib
import json
import math
from pathlib import Path
import re

from audit_region import (check_manifest, check_reconstruction_files, check_source_records,
                          read_json, require)


PAYLOAD = {"reality_check.json", "digest.json", "observations.json", "notices.json"}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read_export(folder, expected=None):
    """Read only fixed filenames. Parse the exact bytes that passed the checksum."""
    require(folder.is_dir() and not folder.name.lower().endswith(".partial"),
            "Choose a completed comparison folder")
    require({p.name for p in folder.iterdir()} == PAYLOAD | {"comparison.json"},
            "The comparison needs one receipt and exactly four files")

    def read(name):
        path = folder / name
        require(path.is_file() and not path.is_symlink() and path.resolve() == folder.resolve() / name,
                f"Missing or redirected file {name}")
        return path.read_bytes()

    raw = read("comparison.json")
    receipt_hash = sha(raw)
    if expected is not None:
        require(receipt_hash == expected.lower(), "The comparison differs from the trusted receipt")
    receipt = json.loads(raw)
    listed = receipt["files"]
    require(isinstance(listed, list) and len(listed) == len(PAYLOAD)
            and {r["path"] for r in listed} == PAYLOAD, "Invalid comparison file inventory")
    payload = {}
    for entry in listed:
        name = entry["path"]
        data = read(name)
        require(type(entry["bytes"]) is int and len(data) == entry["bytes"]
                and sha(data) == entry["sha256"], f"Changed comparison file {name}")
        payload[name] = json.loads(data)
    return receipt_hash, receipt, payload


TARGETS = {
    "vehicles_available": ("B25044", "auto", ("0", "1", "2", "3", "4+")),
    "commute_mode": ("B08301", "mode", ("drove_alone", "carpool", "transit", "walk", "bicycle")),
    "commute_distance": ("LODES", "distance", ("mean_straight",)),
}


def observed_targets(report):
    """Identify dated observation vectors. Missing evidence cannot confirm a fit."""
    frame = {}
    for row in report["comparisons"]:
        key = row["key"]
        if key not in TARGETS:
            continue
        require(key not in frame, f"Duplicate comparison for {key}")
        code, group, keys = TARGETS[key]
        try:
            sources = row["sources"]
            years = [s["vintage"] for s in sources if re.search(rf"\b{code}\b", s["dataset"])]
            year = sources[0]["vintage"]
            if not year.strip() or set(years) != {year} or not re.search(rf"\b{code}\b", sources[0]["dataset"]):
                raise ValueError("Ambiguous observation source")
            source = f"LODES {year}" if group == "distance" else f"ACS {year} table {code}"
            name, field = ("measures", "lodes") if group == "distance" else ("region", "acs_share")
            table, = [t for t in row["tables"] if t["key"] == name]
            i, = [i for i, col in enumerate(table["columns"]) if col["key"] == field]
            values = {}
            for k in keys:
                entry, = [r for r in table["rows"] if r["key"] == k]
                number = entry["cells"][i]["number"]
                if type(number) not in (int, float) or not math.isfinite(number) or number < 0:
                    raise ValueError("Invalid target")
                values[k] = number
            if group == "mode":
                # Match the saved five-group definition in its published order.
                # Python 3.12 changed sum() for floats. Use ordinary additions.
                total = 0.
                for number in values.values():
                    total += number
                values = {k: 100 * n / total for k, n in values.items()}
            frame[key] = source, values
        except (ValueError, TypeError, AttributeError, ArithmeticError, IndexError, KeyError):
            frame[key] = None
    return frame


def check_targets(fit, report, digest):
    """Test each fitted label against the original first pass and the new table."""
    def badges(obj):
        labels = [r for r in obj.get("comparisons", []) if r.get("target") is not None]
        marks = {r["key"]: r["target"] for r in labels}
        require(len(labels) == len(marks) and all(marks.values()), "Ambiguous target labels")
        return marks

    marked = badges(report)
    require(marked == badges(digest), "Report and digest disagree about fitted targets")
    note = report.get("adjustment") or {}
    require(set(note.get("targets", [])) == marked.keys(), "Incorrect target list")
    unknown = set(note.get("unconfirmed_targets", []))
    expected = (fit or {}).get("targets", [])
    sources = {t["comparison"]: s for t, s in zip(expected, (fit or {}).get("sources", []), strict=True)}
    require(len(sources) == len(expected) and (marked.keys() | unknown) == sources.keys()
            and unknown.isdisjoint(marked) and sources.keys().isdisjoint(note.get("checks", [])),
            "Original targets must be either confirmed or unconfirmed, never independent checks")
    if not marked:
        return 0
    first = fit["passes"][0]
    require(first["pass"] == 1, "Cannot identify the original targets")
    frame = observed_targets(report)
    for key in marked:
        _, group, keys = TARGETS[key]
        prior = first["measures"][group]
        if group == "distance":
            values = {"mean_straight": prior["target"]}
        else:
            values = {v["key"]: v["target"] for v in prior}
            require(len(values) == len(prior) == len(keys), f"Ambiguous first pass for {key}")
        require(frame.get(key) == (sources[key], values), f"Different fitted observations for {key}")
    return len(marked)


def check_comparison(run, folder, *, expected=None, cache=None):
    receipt_hash, receipt, payload = read_export(folder, expected)
    signature = check_manifest(run)
    original = (run / "manifest.json").read_bytes()
    manifest = json.loads(original)
    require(sha(original) == receipt["original_manifest_sha256"]
            and signature == manifest["results_sha256"] == receipt["results_sha256"],
            "Different original study or manifest")
    model = read_json(run / "run.json")
    require(receipt["model_build"] == model["build"]
            and receipt["pack_sha256"] == model["model_pack"]["sha256_of_files"]
            and re.fullmatch("[0-9a-f]{32}", receipt["comparison_build"]),
            "Missing or inconsistent build or model pack identity")
    checked = receipt["checked_utc"]
    datetime.strptime(checked, "%Y-%m-%dT%H:%M:%SZ")

    # Legacy hashes start at the later comparison, not the initial run.
    recorded = "observation_inputs" in manifest
    work = receipt["observation_inputs"]
    require(receipt["working_files_verified"] is recorded, "Incorrect original working-file status")
    if recorded:
        require(manifest["observation_inputs"] == work, "Reconstruction inventory changed")
    check_reconstruction_files(run, work, legacy=not recorded)

    report, digest = payload["reality_check.json"], payload["digest.json"]
    label = report["model_label"]
    require(label and label.startswith("Unverified reconstruction.") == (not recorded),
            "Missing or inconsistent reconstruction warning")
    require(digest["file"] == "reality_check.json" and digest["model_label"] == label
            and digest["not_run"] == report["not_run"]
            and all(c["model_label"] == label for c in report["comparisons"]),
            "Comparison labels or missing measures disagree")
    observations, notices = payload["observations.json"], payload["notices.json"]
    require(all(p["model_status"] == model["model_status"] for p in (receipt, observations, notices)),
            "Model status differs from the original study")
    records = observations["ledger"]["records"]
    require(isinstance(records, list), "Invalid source inventory")
    fit = read_json(run / "summary.json").get("constant_adjustment")
    confirmed = check_targets(fit, report, digest)
    return {"receipt_sha256": receipt_hash, "trusted_receipt_matched": expected is not None,
            "confirmed_target_groups": confirmed,
            "checked_utc": checked, "results_sha256": signature, "model_build": model["build"],
            "comparison_build": receipt["comparison_build"], "model_label": label,
            "working_files_verified_at_original_run": recorded, "working_files_checked": len(work),
            "files_checked": len(payload), "comparisons": len(report["comparisons"]),
            "not_run": len(report["not_run"]), "source_records": len(records),
            "sources_checked": check_source_records(records, cache) if cache is not None else None}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path, help="Original study with working files")
    parser.add_argument("folder", type=Path, help="One completed exports/check-* folder")
    parser.add_argument("--expect-receipt", help="Separately recorded SHA-256 of comparison.json")
    parser.add_argument("--cache", type=Path, help="Check the public files used by this comparison")
    args = parser.parse_args()
    try:
        report = check_comparison(args.run, args.folder, expected=args.expect_receipt, cache=args.cache)
    except (OSError, ValueError, KeyError, TypeError, AttributeError, IndexError) as exc:
        parser.error(f"Could not verify the comparison. {exc}")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
