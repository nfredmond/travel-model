"""Build the reference environments that generate parity fixtures.

Nothing here ships in the app. Python is used only to run the two source
tools at pinned versions so the Rust engine can be compared against them.

Usage (any Python 3.10+, standard library only):

    python reference/setup.py            # clone both tools and build both environments
    python reference/setup.py --only aequilibrae

Requires `git` and `uv` on PATH.
"""

from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path
from urllib.parse import urlsplit
from urllib.request import url2pathname

HERE = Path(__file__).resolve().parent
UPSTREAM = HERE / "upstream"
VENVS = HERE / ".venvs"
LOCKS = HERE / "locks"

PINS = {
    "activitysim": {
        "url": "https://github.com/ActivitySim/activitysim.git",
        "tag": "v1.6.0",
        "commit": "8ca6741c83e44e70fbfe718cb91066dece989805",
    },
    "aequilibrae": {
        "url": "https://github.com/AequilibraE/aequilibrae.git",
        "tag": "v1.7.2",
        "commit": "2fe3537715f9e5ae191112a98915cec620c707a5",
    },
}


def run(cmd: list[str], cwd: Path | None = None) -> str:
    print("+", " ".join(str(c) for c in cmd), flush=True)
    done = subprocess.run(cmd, cwd=cwd, check=True, text=True, stdout=subprocess.PIPE)
    return done.stdout


def clone(name: str) -> Path:
    """Shallow-clone a tool at its pinned tag and confirm the commit hash."""
    pin = PINS[name]
    dest = UPSTREAM / name
    if not (dest / ".git").exists():
        UPSTREAM.mkdir(parents=True, exist_ok=True)
        run(["git", "clone", "--quiet", "--config", "core.autocrlf=false",
             "--depth", "1", "--branch", pin["tag"], pin["url"], str(dest)])
    check_source(name)
    return dest


def check_source(name: str) -> None:
    """Do not use a different or locally edited source as a reference."""
    dest = UPSTREAM / name
    if not (dest / ".git").exists():
        raise SystemExit(f"Missing {name} source. Run python reference/setup.py first.")
    pin = PINS[name]
    head = run(["git", "rev-parse", "HEAD"], cwd=dest).strip()
    if head != pin["commit"]:
        raise SystemExit(f"{name}: expected commit {pin['commit']}, found {head}.")
    if run(["git", "status", "--porcelain", "--untracked-files=normal"], cwd=dest).strip():
        raise SystemExit(f"{name}: the upstream checkout contains local changes. Review them before testing.")
    print(f"{name} at {pin['tag']} ({head[:8]})")


def python_of(venv: Path) -> Path:
    win = venv / "Scripts" / "python.exe"
    return win if win.exists() else venv / "bin" / "python"


def portable_freeze(raw: str) -> str:
    """Replace only the verified local editable checkout. Paths start at the repo root."""
    lines = []
    for line in raw.splitlines():
        if line.startswith("-e "):
            url = urlsplit(line[3:])
            if (url.scheme != "file" or url.netloc or url.query or url.fragment
                    or Path(url2pathname(url.path)).resolve() != (UPSTREAM / "activitysim").resolve()):
                raise ValueError("Unexpected editable dependency in reference environment")
            line = "-e ./reference/upstream/activitysim"
        elif "file:" in line.lower():
            raise ValueError("Unexpected local dependency in reference environment")
        lines.append(line)
    return "\n".join(lines) + "\n"


def environment_versions(python: Path) -> str:
    return portable_freeze(run(["uv", "pip", "freeze", "--python", str(python)]))


def check_versions(name: str) -> None:
    env = UPSTREAM / name / ".venv" if name == "activitysim" else VENVS / name
    expected = (LOCKS / f"{name}-freeze.txt").read_text(encoding="utf-8")
    if environment_versions(python_of(env)) != expected:
        raise SystemExit(f"{name}: installed versions differ from the recorded reference environment.")


def setup_activitysim() -> None:
    """ActivitySim from its pinned source, with the dependency versions in its own lock file.

    The upstream lock is tested on Python 3.10 (see its .python-version); newer
    Pythons resolve to a pandas build without wheels.
    """
    src = clone("activitysim")
    run(["uv", "sync", "--locked", "--no-dev", "--python", "3.10"], cwd=src)
    check_versions("activitysim")


def setup_aequilibrae() -> None:
    """AequilibraE from its PyPI wheel, with every dependency pinned in requirements.txt."""
    clone("aequilibrae")  # source is read during porting; the wheel is what runs
    venv = VENVS / "aequilibrae"
    VENVS.mkdir(exist_ok=True)
    if not python_of(venv).exists():
        run(["uv", "venv", "--python", "3.12", str(venv)])
    py = python_of(venv)
    run(["uv", "pip", "install", "--python", str(py), "-r", str(HERE / "aequilibrae" / "requirements.txt")])
    check_versions("aequilibrae")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--only", choices=sorted(PINS), help="build one environment")
    parser.add_argument("--check", action="store_true", help="verify existing source checkouts without installing")
    parser.add_argument("--check-versions", action="store_true", help="also verify installed reference packages")
    args = parser.parse_args()
    if args.check or args.check_versions:
        for name in PINS:
            if args.only in (None, name):
                check_source(name)
                if args.check_versions:
                    check_versions(name)
        return
    if args.only in (None, "aequilibrae"):
        setup_aequilibrae()
    if args.only in (None, "activitysim"):
        setup_activitysim()
    print("reference environments ready")


if __name__ == "__main__":
    sys.exit(main())
