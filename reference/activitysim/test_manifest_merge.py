"""Manifest regression tests. Run with the pinned ActivitySim interpreter.

All manifests and deliberate defects stay under target/review-ledger.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import build_fixtures as builder

ROOT = Path(__file__).resolve().parents[2]


class ManifestTests(unittest.TestCase):
    def setUp(self):
        scratch = ROOT / "target" / "review-ledger"
        scratch.mkdir(parents=True, exist_ok=True)
        self.scratch = tempfile.TemporaryDirectory(dir=scratch, prefix="manifest-")
        self.addCleanup(self.scratch.cleanup)
        self.out = Path(self.scratch.name)
        self.path = self.out / "manifest.json"
        self.initial = {
            "cases": {"se_none_seed0": {"preserve": True}, "existing": {"value": 1}},
            "skims": {"generation": 1}, "upstream_regression_check": {"matches": True},
            "custom_metadata": {"preserve": True},
        }
        self.path.write_text(json.dumps(self.initial), encoding="utf-8")

    def test_partial_main_rereads_cases_and_metadata_after_runs(self):
        selected = ["se_regional_seed0", "se_regional_seed1", "se_regional_eet_seed0"]
        def run_case(name, out):
            self.assertEqual(out, self.out)
            if name == selected[-1]:
                # Another writer finishes while these cases run. These changes
                # must survive even though main read an older manifest first.
                builder.merge_manifest(self.path, {
                    "cases": {"existing": {"value": 2}, "concurrent": {"done": True}},
                    "skims": {"generation": 2}, "other_writer": "preserve",
                    "upstream_regression_check": {"matches": True, "new": True},
                })
            return {"built": name}
        with patch.object(sys, "argv", ["build_fixtures.py", "--out", str(self.out), "--skip-inputs", "--cases", *selected]), \
                patch.object(builder, "run_case", side_effect=run_case), \
                patch.object(builder, "version", return_value="test"), \
                patch.object(builder, "export_inputs", side_effect=AssertionError("must not export")):
            builder.main()
        result = builder.read_manifest(self.path)
        self.assertEqual(set(result["cases"]), {"se_none_seed0", "existing", "concurrent", *selected})
        self.assertEqual(result["cases"]["se_none_seed0"], {"preserve": True})
        self.assertEqual(result["cases"]["existing"], {"value": 2})
        self.assertEqual(result["skims"], {"generation": 2})
        self.assertEqual(result["upstream_regression_check"], {"matches": True, "new": True})
        self.assertEqual(result["custom_metadata"], {"preserve": True})
        self.assertEqual(result["other_writer"], "preserve")

    def test_independent_process_writers_keep_all_cases(self):
        code = (
            "import sys; from pathlib import Path; from build_fixtures import merge_manifest; "
            "p=Path(sys.argv[1]); name=sys.argv[2]; "
            "[merge_manifest(p, {'cases': {name+str(i): {'writer':name}}}) for i in range(8)]"
        )
        children = []
        for name in ("se_regional_seed0", "se_regional_seed1", "se_regional_eet_seed0", "other"):
            child = subprocess.Popen([sys.executable, "-B", "-c", code, str(self.path), name],
                                     cwd=Path(__file__).parent, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            children.append(child)
            self.addCleanup(lambda c=child: c.kill() if c.poll() is None else None)
        for child in children:
            stdout, stderr = child.communicate(timeout=60)
            self.assertEqual(child.returncode, 0, (stdout, stderr))
        result = builder.read_manifest(self.path)
        self.assertEqual(len(result["cases"]), 34)
        self.assertEqual(result["cases"]["se_none_seed0"], {"preserve": True})
        self.assertEqual(result["custom_metadata"], {"preserve": True})
        self.assertFalse(self.path.with_name("manifest.json.lock").exists())
        self.assertEqual(list(self.out.glob(".manifest-*.tmp")), [])

    def test_noop_preserves_every_existing_entry(self):
        self.assertEqual(builder.merge_manifest(self.path, {}), self.initial)
        self.assertEqual(builder.read_manifest(self.path), self.initial)

    def test_malformed_manifests_fail_without_replacement(self):
        for damaged in ("", "{oops", "[]", '{"cases": []}'):
            with self.subTest(damaged=damaged):
                self.path.write_text(damaged, encoding="utf-8")
                with self.assertRaises((ValueError, json.JSONDecodeError)):
                    builder.merge_manifest(self.path, {"cases": {"new": {}}})
                self.assertEqual(self.path.read_text(encoding="utf-8"), damaged)

    def test_locked_and_failed_replacements_preserve_manifest(self):
        before = self.path.read_bytes()
        with builder.manifest_lock(self.path):
            with self.assertRaises(TimeoutError):
                with builder.manifest_lock(self.path, timeout=0.01):
                    self.fail("acquired another writer's lock")
            self.assertTrue(self.path.with_name("manifest.json.lock").exists())
        with patch.object(builder.os, "replace", side_effect=PermissionError("deliberate defect")):
            with self.assertRaises(PermissionError):
                builder.merge_manifest(self.path, {"cases": {"new": {}}})
        self.assertEqual(self.path.read_bytes(), before)
        self.assertEqual(list(self.out.glob(".manifest-*.tmp")), [])
        self.assertFalse(self.path.with_name("manifest.json.lock").exists())

    def test_failed_case_does_not_publish_partial_invocation(self):
        before = self.path.read_bytes()
        with patch.object(sys, "argv", ["builder", "--out", str(self.out), "--skip-inputs", "--cases", "se_regional_seed0", "se_regional_seed1"]), \
                patch.object(builder, "run_case", side_effect=[{"ok": True}, RuntimeError("deliberate failure")]):
            with self.assertRaises(RuntimeError):
                builder.main()
        self.assertEqual(self.path.read_bytes(), before)

    def test_full_export_updates_its_own_metadata_and_keeps_other_cases(self):
        with patch.object(sys, "argv", ["builder", "--out", str(self.out), "--cases", "regress10"]), \
                patch.object(builder, "run_case", return_value={"done": True}), \
                patch.object(builder, "export_inputs", return_value={"matrices": 10, "mappings": {}}), \
                patch.object(builder, "check_regression", return_value={"matches": True, "trips": 79}), \
                patch.object(builder, "version", return_value="test"):
            builder.main()
        result = builder.read_manifest(self.path)
        self.assertEqual(result["cases"]["se_none_seed0"], {"preserve": True})
        self.assertEqual(result["skims"], {"matrices": 10})
        self.assertEqual(result["upstream_regression_check"], {"matches": True, "trips": 79})


if __name__ == "__main__":
    unittest.main()
