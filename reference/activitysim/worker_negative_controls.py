"""Prove worker-step parity catches implementation defects in disposable copies.

Run with the system Python, after build_worker_fixtures.py:
  python reference/activitysim/worker_negative_controls.py

Copies only six Rust crates beneath target/review-worker-steps. A comment-only
source change must survive; three deliberate output defects must each fail their
own same-input reference test. The live checkout and its fixtures are not edited.
No dependencies are installed. Cargo uses target/agent-abm and two jobs.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[2]
EVIDENCE = ROOT / "target/review-worker-steps"
CRATES = ("tm-abm", "tm-core", "tm-choice", "tm-expr", "tm-timetable", "tm-parity")


def main():
    copy = EVIDENCE / "control-source"
    copy.mkdir(parents=True, exist_ok=True)
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
        shutil.copyfile(ROOT / name, copy / name)
    for crate in CRATES:
        dest = copy / "crates" / crate
        dest.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / "crates" / crate / "Cargo.toml", dest / "Cargo.toml")
        shutil.copytree(ROOT / "crates" / crate / "src", dest / "src", dirs_exist_ok=True)
    # A distinct package identity prevents a control build from replacing the
    # live test executable in the required shared target/agent-abm directory.
    manifest = copy / "crates/tm-abm/Cargo.toml"
    manifest.write_text(manifest.read_text(encoding="utf-8").replace(
        'name = "tm-abm"', 'name = "tm-abm-worker-controls"', 1)
        + '\n[lib]\nname = "tm_abm"\n', encoding="utf-8")
    tests = copy / "crates/tm-abm/tests"
    tests.mkdir(exist_ok=True)
    shutil.copyfile(ROOT / "crates/tm-abm/tests/worker_steps_parity.rs", tests / "worker_steps_parity.rs")
    source = copy / "crates/tm-abm/src/steps/telecommute_status.rs"
    baseline = source.read_text(encoding="utf-8")
    env = os.environ.copy()
    env.update(CARGO_TARGET_DIR=str(ROOT / "target/agent-abm"), CARGO_BUILD_JOBS="2",
               RAYON_NUM_THREADS="2", TM_FIXTURES=str(ROOT / "fixtures"))
    summary = []

    def run(name, text, expected_success):
        source.write_text(text, encoding="utf-8")
        env["TM_PARITY_DIR"] = str(EVIDENCE / f"controls-{name}-parity")
        env["TM_PARITY_RUN_ID"] = f"worker-controls-{name}"
        log_path = EVIDENCE / f"controls-{name}.log"
        command = ["cargo", "test", "-p", "tm-abm-worker-controls", "--test", "worker_steps_parity", "-j", "2",
                   "worker_step_", "--", "--test-threads=2"]
        print(f"running {name}: {log_path}", flush=True)
        with log_path.open("w", encoding="utf-8") as log:
            result = subprocess.run(command, cwd=copy, env=env, stdout=log, stderr=subprocess.STDOUT)
        content = log_path.read_text(encoding="utf-8")
        assert (result.returncode == 0) == expected_success, content[-6000:]
        if not expected_success:
            # Compilation failures do not count as successful negative controls.
            assert "error[E" not in content and "PARITY FAILURE" in content, content[-6000:]
            for step in ("ownership", "subsidy", "telecommute"):
                assert f"test worker_step_{step}_alone_matches_upstream ... FAILED" in content, content[-6000:]
        summary.append({"control": name, "exit_code": result.returncode, "expected_success": expected_success,
                        "log": str(log_path), "command": command})
        print(f"{name}: observed expected exit {result.returncode}", flush=True)

    run("noop", baseline + "\n// A comment changes no model behavior.\n", True)
    needle = "None => i64::from(choice),"
    assert baseline.count(needle) == 1
    mutant = baseline.replace("Some(alt) => i64::from(i64::from(choice) == alt),",
                              "Some(alt) => i64::from(i64::from(choice) != alt),")
    assert mutant != baseline
    mutant = mutant.replace(needle, "None => i64::from(choice) + if model == WorkerModel::Subsidy { 1 } else { 10 },")
    run("wrong-outputs", mutant, False)
    (EVIDENCE / "negative-controls.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
