"""Pinned AequilibraE 1.7.2 A* fixtures, independent of example databases.

Run reference/.venvs/aequilibrae/Scripts/python reference/aequilibrae/astar_fixtures.py
This writes only fixtures/sioux_falls/astar, without deleting other fixtures.
The existing builder also invokes export_astar for its astar extension.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import subprocess
import sys
from importlib.metadata import version
from pathlib import Path

import numpy as np
import pandas as pd

PIN = "2fe3537715f9e5ae191112a98915cec620c707a5"
ROOT = Path(__file__).resolve().parents[2]


def cases():
    # link_id, a_node, b_node, direction, distance (metres).
    yield "local", [90, 10, 200], {
        10: (39.0, -121.0), 40: (39.001, -121.0),
        70: (39.001, -120.999), 90: (39.002, -121.0),
        110: (39.003, -121.0), 200: (39.01, -121.01), 300: (39.011, -121.01),
    }, [
        (1, 10, 40, 0, 200.1), (2, 40, 90, 1, 200.2),
        (3, 10, 70, 1, 350.3), (4, 90, 70, -1, 200.4),
        (5, 40, 70, 0, 100.1), (6, 90, 110, 1, 150.2),
        (7, 110, 10, 1, 800.3), (8, 200, 300, 0, 200.4),
    ]
    nodes = dict.fromkeys([10, 20, 30, 40, 50, 60, 70, 90], (0.0, 0.0))
    links = [(i, 10, n, 1, 1.0) for i, n in enumerate([20, 30, 40, 50, 60, 70], 1)]
    links += [(i + 10, n, 90, 1, 1.0) for i, n in enumerate([20, 30, 40, 50, 60, 70], 1)]
    links += [(30, 20, 30, 0, 0.0), (31, 10, 20, 1, 1.0)]
    yield "ties", [90, 10], nodes, links
    # Deliberately inconsistent heuristic/costs to exercise reopening, not
    # an admissibility example. Node 20 is scanned before 30 improves it.
    yield "reopen", [40, 10], {
        10: (0.0, 0.0), 20: (0.0, 0.0), 30: (0.0, 0.01), 40: (0.0, 0.0),
    }, [(1, 10, 20, 1, 100.0), (2, 10, 30, 1, 1.0),
        (3, 20, 40, 1, 10000.0), (4, 30, 20, 1, 1.0)]
    # Upstream's raw longitude difference makes equirectangular overestimate
    # an antimeridian crossing. Both heuristics use the same meter costs.
    yield "antimeridian", [40, 10], {
        10: (0.0, 179.9), 20: (0.0, -179.99),
        30: (0.1, 179.9), 40: (0.0, 179.99),
    }, [(1, 10, 20, 1, 15000.0), (2, 20, 40, 1, 3000.0),
        (3, 10, 30, 1, 13000.0), (4, 30, 40, 1, 20000.0)]


def _export_astar_case(out: Path, selected: str) -> dict:
    from aequilibrae.paths import Graph, PathResults

    assert version("aequilibrae") == "1.7.2"
    source = ROOT / "reference/upstream/aequilibrae"
    head = subprocess.check_output(["git", "-C", str(source), "rev-parse", "HEAD"], text=True).strip()
    assert head == PIN, (head, PIN)
    out.mkdir(parents=True, exist_ok=True)
    summary = {}
    for name, centroids, coords, links in cases():
        if name != selected:
            continue
        folder = out / name
        folder.mkdir(exist_ok=True)
        network = pd.DataFrame(links, columns=["link_id", "a_node", "b_node", "direction", "distance"])
        network["modes"] = "c"
        network.to_csv(folder / "links.csv", index=False, float_format="%.17g")
        graph = Graph()
        graph.network = network.copy()
        graph.prepare_graph(np.array(centroids, dtype=np.int64), remove_dead_ends=False)
        graph.set_graph("distance")
        # The compiled kernel indexes lonlat_index by graph node index.
        graph.lonlat_index = pd.DataFrame([coords[int(n)] for n in graph.all_nodes], columns=["lat", "lon"])
        nodes = graph.lonlat_index.copy()
        nodes.insert(0, "node_id", graph.all_nodes)
        nodes.to_csv(folder / "nodes.csv", index=False, float_format="%.17g")
        pd.DataFrame({"node_id": centroids}).to_csv(folder / "centroids.csv", index=False)
        paths, labels = [], []
        for blocked in [False, True]:
            graph.set_blocked_centroid_flows(blocked)
            for heuristic in ["haversine", "equirectangular"]:
                for origin in coords:
                    for destination in coords:
                        # A fresh result avoids upstream's stale self-path
                        # state when a PathResults instance is reused.
                        result = PathResults()
                        result.prepare(graph)
                        result.compute_path(origin, destination, a_star=True, heuristic=heuristic)
                        key = dict(blocked=int(blocked), heuristic=heuristic, origin=origin, destination=destination)
                        join = lambda xs: " ".join(str(int(x)) for x in xs) if xs is not None else ""
                        paths.append(dict(
                            **key, reachable=int(result.path is not None), links=join(result.path),
                            directions=join(result.path_link_directions), nodes=join(result.path_nodes),
                            mileposts=";".join(format(float(x), ".17g") for x in result.milepost)
                            if result.milepost is not None else "",
                        ))
                        for index in range(graph.num_nodes + 1):
                            labels.append(dict(**key, node_index=index,
                                               predecessor=int(result.predecessors[index]),
                                               connector=int(result.connectors[index])))
        pd.DataFrame(paths).to_csv(folder / "paths.csv", index=False)
        pd.DataFrame(labels).to_csv(folder / "labels.csv", index=False)
        summary[name] = {"queries": len(paths), "nodes": int(graph.num_nodes)}
    manifest = {
        "source": "AequilibraE 1.7.2", "commit": head, "cores": 1,
        "python": platform.python_version(), "platform": platform.platform(),
        "packages": {p: version(p) for p in ["aequilibrae", "numpy", "pandas"]},
        "criterion": "IDs, labels, directions, reachability and choices exact; mileposts 1e-12 relative",
        "cost_units": "metres, no heuristic scaling", "cases": summary,
        "limitations": "reopen intentionally violates admissibility; antimeridian shows equirectangular suboptimality; no skims",
    }
    (out / selected / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary), flush=True)
    return manifest


def export_astar(out: Path) -> dict:
    # The pinned Windows wheel raised 0xc0000374 preparing a fourth graph
    # after these cases ran in one process. Fresh processes isolate native
    # graph lifetimes; require every process to exit successfully.
    combined = {}
    manifest = None
    for name, *_ in cases():
        subprocess.run([
            sys.executable, "-B", "-X", "faulthandler", str(Path(__file__).resolve()),
            "--out", str(out), "--case", name,
        ], check=True, env={**os.environ, "OMP_NUM_THREADS": "1", "OPENBLAS_NUM_THREADS": "1"})
        manifest = json.loads((out / name / "manifest.json").read_text(encoding="utf-8"))
        combined.update(manifest["cases"])
    assert manifest is not None
    manifest["cases"] = combined
    manifest["process_isolation"] = "one graph case per reference process; all exits checked"
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return manifest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures/sioux_falls/astar")
    parser.add_argument("--case", choices=[name for name, *_ in cases()], help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.case:
        _export_astar_case(args.out.resolve(), args.case)
    else:
        export_astar(args.out.resolve())
