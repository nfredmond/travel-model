"""Verify that fixture builds cannot silently change their reference source."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import setup as reference


class ReferenceTests(unittest.TestCase):
    def test_freeze_records_only_the_expected_editable_source(self):
        with TemporaryDirectory() as directory, patch.object(reference, "UPSTREAM", Path(directory)):
            source = (Path(directory) / "activitysim").as_uri()
            installed = f"-e {source}\r\nnumpy==2.0.0\r\n"
            self.assertEqual(reference.portable_freeze(installed),
                             "-e ./reference/upstream/activitysim\nnumpy==2.0.0\n")
            for invalid in (source + "-other", source + "?local=1", "file://server/folder",
                            "./local", "https://example.org/repo"):
                with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                    reference.portable_freeze("-e " + invalid)
            with self.assertRaises(ValueError):
                reference.portable_freeze("package @ file:///home/local")

    def test_check_source_rejects_missing_moved_and_modified_references(self):
        with TemporaryDirectory() as directory, patch.object(reference, "UPSTREAM", Path(directory)):
            name = "activitysim"
            head = reference.PINS[name]["commit"]
            with self.assertRaisesRegex(SystemExit, "Missing"):
                reference.check_source(name)
            (Path(directory) / name / ".git").mkdir(parents=True)
            with patch.object(reference, "run", return_value="0" * 40), self.assertRaisesRegex(SystemExit, "expected commit"):
                reference.check_source(name)
            for change in (" M model.py", "?? override.py"):
                with patch.object(reference, "run", side_effect=[head, change]), self.assertRaisesRegex(SystemExit, "local changes"):
                    reference.check_source(name)
            with patch.object(reference, "run", side_effect=[head, ""]):
                reference.check_source(name)

    def test_setup_does_not_replace_the_evidence_it_checks(self):
        for name in reference.PINS:
            with self.subTest(name=name), TemporaryDirectory() as directory:
                root = Path(directory)
                lock = root / f"{name}-freeze.txt"
                saved = b"pinned==1.0\n"
                lock.write_bytes(saved)
                setup = getattr(reference, f"setup_{name}")
                with patch.object(reference, "HERE", root / "reference"), \
                        patch.object(reference, "LOCKS", root), patch.object(reference, "VENVS", root), \
                        patch.object(reference, "clone", return_value=root), patch.object(reference, "run"), \
                        patch.object(reference, "environment_versions", return_value="pinned==2.0\n"), \
                        self.assertRaisesRegex(SystemExit, "installed versions"):
                    setup()
                self.assertEqual(lock.read_bytes(), saved)

    def test_installed_versions_must_match_the_record(self):
        with TemporaryDirectory() as directory, patch.object(reference, "LOCKS", Path(directory)):
            expected = "aequilibrae==1.7.2\nnumpy==2.5.4\n"
            (Path(directory) / "aequilibrae-freeze.txt").write_text(expected, encoding="utf-8")
            with patch.object(reference, "environment_versions", return_value=expected):
                reference.check_versions("aequilibrae")
            with patch.object(reference, "environment_versions", return_value=expected.replace("1.7.2", "1.7.3")), \
                    self.assertRaisesRegex(SystemExit, "installed versions"):
                reference.check_versions("aequilibrae")


if __name__ == "__main__":
    unittest.main()
