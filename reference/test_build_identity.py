"""Exercise the actual Rust resume identity over a disposable workspace.

The hash identifies model source and resolved libraries. It does not attest
to the compiler, the installed package or the data in a particular run.
"""
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest


class BuildIdentityTests(unittest.TestCase):
    def test_inputs_to_resume_identity(self):
        script = Path(__file__).resolve().parents[1] / "crates/tm-run/build.rs"
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            binary = root / ("identity.exe" if os.name == "nt" else "identity")
            subprocess.run(["rustc", "--edition", "2024", "-o", binary, script], check=True)
            runner = root / "crates/tm-run"
            runner.mkdir(parents=True)
            (runner / "build.rs").write_bytes(script.read_bytes())
            desktop = root / "apps/desktop/src-tauri/Cargo.lock"
            desktop.parent.mkdir(parents=True)
            for path in (root / "Cargo.toml", root / "Cargo.lock", desktop):
                path.write_bytes(b"version = 4\n")
            for name in ("tm-run", "tm-check", "tm-net", "tm-parity"):
                path = root / "crates" / name
                (path / "src").mkdir(parents=True)
                (path / "Cargo.toml").write_bytes(b"[package]\n")
                (path / "src/lib.rs").write_bytes(b"const SCALE: u32 = 5;\n")

            def invoke():
                return subprocess.run([binary], cwd=root, text=True, capture_output=True,
                                      env={**os.environ, "CARGO_MANIFEST_DIR": str(runner)})

            def identity():
                result = invoke()
                self.assertEqual(result.returncode, 0, result.stderr)
                found = re.findall(r"^cargo:rustc-env=TM_BUILD_ID=([a-f0-9]{32})$",
                                   result.stdout, re.MULTILINE)
                self.assertEqual(len(found), 1, result.stdout)
                return found[0]

            before = identity()
            check = root / "crates/tm-check/src/lib.rs"
            check.write_bytes(check.read_bytes().replace(b"\n", b"\r\n"))
            self.assertEqual(identity(), before, "Windows line endings")
            (root / "crates/tm-parity/src/lib.rs").write_bytes(b"// harness only\n")
            self.assertEqual(identity(), before, "test-only code should not interrupt a run")
            for path in [check, runner / "src/lib.rs", runner / "build.rs",
                         root / "crates/tm-net/src/lib.rs", root / "Cargo.lock", desktop]:
                with self.subTest(input=path.relative_to(root)):
                    contents = path.read_bytes()
                    try:
                        path.write_bytes(contents + b"// changed\n")
                        self.assertNotEqual(identity(), before)
                    finally:
                        path.write_bytes(contents)
                    self.assertEqual(identity(), before)
            desktop.unlink()
            self.assertNotEqual(identity(), before, "standalone workspace")
            (root / "Cargo.lock").unlink()
            missing = invoke()
            self.assertNotEqual(missing.returncode, 0)
            self.assertIn("Cargo.lock", missing.stderr)


if __name__ == "__main__":
    unittest.main()
