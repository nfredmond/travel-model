"""Assignment path-file logical fixtures from pinned AequilibraE 1.7.2.

Run reference/.venvs/aequilibrae/Scripts/python reference/aequilibrae/build_path_files.py --out fixtures/path_files
Writes only the requested output directory, without deleting other fixtures.
Actual upstream Feather and Parquet files are retained alongside CSV exports.
"""
from __future__ import annotations

import argparse
import json
import platform
import subprocess
import sys
import tempfile
from importlib.metadata import version
from pathlib import Path

import numpy as np
import pandas as pd

ROOT = Path(__file__).resolve().parents[2]
PIN = "2fe3537715f9e5ae191112a98915cec620c707a5"


def csv(df, path):
    path.parent.mkdir(parents=True, exist_ok=True)
    df.to_csv(path, index=False, float_format="%.17g", lineterminator="\n")


def build(out):
    from aequilibrae.matrix import AequilibraeMatrix
    from aequilibrae.paths import Graph, TrafficAssignment, TrafficClass
    from aequilibrae.paths.assignment_paths import AssignmentPaths
    from aequilibrae.paths.all_or_nothing import allOrNothing

    assert version("aequilibrae") == "1.7.2"
    head = subprocess.check_output(["git", "-C", str(ROOT / "reference/upstream/aequilibrae"), "rev-parse", "HEAD"], text=True).strip()
    assert head == PIN, (head, PIN)
    out.mkdir(parents=True, exist_ok=True)
    centroids = np.array([40, 10, 30, 20, 50, 60, 70, 80], dtype=np.int64)
    # Every node is a centroid: no degree-two contraction. Deliberately unsorted
    # IDs, equal routes, reversed/two-way edges, disconnected
    # components, and two destination-only centroids.
    links = pd.DataFrame([
        (91, 10, 20, 1, 1.0, 18.0, 0.0),
        (12, 20, 40, 1, 1.0, 16.0, 0.4),
        (83, 10, 30, 1, 1.0, 40.0, 0.2),
        (24, 30, 40, 1, 1.0, 40.0, 0.0),
        (65, 20, 30, 0, 0.25, 30.0, 0.0),
        (46, 10, 40, -1, 2.0, 45.0, 0.3),
        (77, 40, 50, 1, 1.5, 80.0, 0.2),
        (38, 60, 70, 0, 1.0, 70.0, 0.1),
        (59, 10, 80, 1, 8.0, 100.0, 0.0),
    ], columns=["link_id", "a_node", "b_node", "direction", "free_flow_time", "capacity", "toll"])
    links["modes"] = "c"
    csv(links, out / "links.csv")
    csv(pd.DataFrame({"node_id": centroids}), out / "centroids.csv")
    n = len(centroids)
    at = {int(x): i for i, x in enumerate(centroids)}
    demands = []
    for scale in [1.0, 0.3]:
        d = np.zeros((n, n, 2), dtype=np.float64)
        for o, dest, value in [(10, 40, 90), (40, 10, 27), (40, 50, 15), (30, 40, 19), (20, 20, 8), (60, 70, 11), (50, 10, 3)]:
            d[at[o], at[dest], 0] = value * scale
            d[at[o], at[dest], 1] = value * scale * 0.2
        # Nonzero demand to a disconnected component forces exhaustive search
        # from one origin, alongside self-only and early-exit origins.
        d[at[30], at[60], 0] = 1.0 * scale
        demands.append(d)
    for name, d in zip(["car", "truck"], demands):
        csv(pd.DataFrame({"origin": np.repeat(centroids, n), "destination": np.tile(centroids, n), "main": d[:, :, 0].ravel(), "other": d[:, :, 1].ravel()}), out / f"demand_{name}.csv")

    # Observe costs at the entry to the real AoN. This wrapper leaves inputs,
    # outputs, and the compiled path/file writers unchanged.
    original = allOrNothing.execute
    costs = {}
    unraisable = []
    def observe(self):
        costs.setdefault(self.class_name, []).append(self.graph.compact_cost.copy())
        return original(self)

    scenarios = []
    previous_hook = sys.unraisablehook
    try:
        allOrNothing.execute = observe
        # Cython's noexcept path saver reports its empty-vector bug here.
        # Capture rather than suppress it, and validate each missing file.
        sys.unraisablehook = lambda event: unraisable.append(dict(type=type(event.exc_value).__name__, message=str(event.exc_value)))
        for blocked in [False, True]:
            for skim in [False, True]:
                for algorithm in ["all-or-nothing", "msa", "frank-wolfe", "cfw", "bfw"]:
                    for fmt in (["feather", "parquet"] if algorithm == "all-or-nothing" else ["feather"]):
                        tag = f"{algorithm}_b{int(blocked)}_s{int(skim)}_{fmt}"
                        folder = out / tag
                        folder.mkdir(exist_ok=True)
                        costs.clear()
                        unraisable.clear()
                        missing_empty = 0
                        classes, matrices = [], []
                        for name, demand in zip(["car", "truck"], demands):
                            g = Graph()
                            g.network = links.copy()
                            g.prepare_graph(centroids, remove_dead_ends=False)
                            g.set_graph("free_flow_time")
                            g.set_blocked_centroid_flows(blocked)
                            if skim:
                                g.set_skimming(["free_flow_time", "toll"])
                            m = AequilibraeMatrix()
                            m.create_empty(zones=n, matrix_names=["main", "other"], memory_only=True)
                            m.index[:] = centroids
                            m.computational_view(["main", "other"])
                            m.matrix_view[:] = demand
                            matrices.append(m)
                            c = TrafficClass(name, g, m)
                            c.set_pce(1.0 if name == "car" else 2.5)
                            if name == "truck":
                                c.set_vot(3.0)
                                c.set_fixed_cost("toll", multiplier=2.25)
                            classes.append(c)
                        a = TrafficAssignment()
                        a.set_classes(classes)
                        a.set_cores(1)
                        a.set_vdf("BPR")
                        a.set_vdf_parameters({"alpha": 0.15, "beta": 4.0})
                        a.set_capacity_field("capacity")
                        a.set_time_field("free_flow_time")
                        a.set_algorithm(algorithm)
                        a.max_iter = 7
                        a.rgap_target = 1e-300
                        a.set_save_path_files(True)
                        a.set_path_file_format(fmt)
                        with tempfile.TemporaryDirectory(prefix="tm-path-reference-") as work:
                            a.assignment.project_path = work
                            a.execute()
                            base = Path(work) / "path_files" / a.procedure_id
                            pd.DataFrame(a.assignment.convergence_report).to_csv(folder / "report.csv", index=False, float_format="%.17g")
                            for c in classes:
                                g = c.graph
                                csv(g.graph[["link_id", "a_node", "b_node", "direction", "id", "__supernet_id__", "__compressed_id__"]], folder / f"{c._id}_correspondence.csv")
                                csv(pd.DataFrame({"node_index": g.nodes_to_indices}), folder / f"{c._id}_nodes.csv")
                                csv(pd.DataFrame({"node_index": g.compact_nodes_to_indices}), folder / f"{c._id}_compact_nodes.csv")
                                csv(pd.DataFrame({"node_id": g.compact_all_nodes}), folder / f"{c._id}_compact_all_nodes.csv")
                                csv(pd.DataFrame(c.results.link_loads, columns=["main", "other"]), folder / f"{c._id}_loads.csv")
                                for iteration, cost in enumerate(costs[c._id], 1):
                                    dest = folder / f"iter{iteration}" / c._id
                                    dest.mkdir(parents=True, exist_ok=True)
                                    csv(pd.DataFrame({"cost": cost}), dest / "costs.csv")
                                    source = base / f"iter{iteration}" / f"path_c{c.mode}_{c._id}"
                                    origins = []
                                    empty_origins = []
                                    for origin in range(n):
                                        file = source / f"o{origin}.{fmt}"
                                        if not file.exists():
                                            scheduled = (np.nansum(c.matrix.matrix_view[origin]) > 0 or skim) and g.fs[origin] != g.fs[origin + 1]
                                            if scheduled:
                                                empty_origins.append(origin)
                                                missing_empty += 1
                                            continue
                                        origins.append(origin)
                                        read = pd.read_feather if fmt == "feather" else pd.read_parquet
                                        data = read(file)
                                        index = read(source / f"o{origin}_indexdata.{fmt}")
                                        csv(data, dest / f"o{origin}.csv")
                                        csv(index, dest / f"o{origin}_indexdata.csv")
                                        # Retain bytes from the actual upstream writer, not a
                                        # reconstruction from paths or shortest-path results.
                                        (dest / file.name).write_bytes(file.read_bytes())
                                        idx_file = source / f"o{origin}_indexdata.{fmt}"
                                        (dest / idx_file.name).write_bytes(idx_file.read_bytes())
                                        retrieved = [" ".join(str(int(v)) for v in AssignmentPaths.get_path_for_destination_from_files(data, index, d)) for d in range(n)]
                                        csv(pd.DataFrame({"destination_index": range(n), "path": retrieved}), dest / f"o{origin}_retrieved.csv")
                                    csv(pd.DataFrame({"origin_index": origins}), dest / "origins.csv")
                                    csv(pd.DataFrame({"origin_index": empty_origins}), dest / "empty_origins.csv")
                        assert len(unraisable) == missing_empty, (tag, unraisable, missing_empty)
                        assert all(e == dict(type="ValueError", message="Cannot create cython.array from NULL pointer") for e in unraisable), unraisable
                        (folder / "writer_errors.json").write_text(json.dumps(unraisable, indent=2), encoding="utf-8")
                        scenarios.append(dict(tag=tag, algorithm=algorithm, blocked=blocked, skim=skim, format=fmt, iterations=len(costs["car"])))
                        for m in matrices:
                            m.close()
    finally:
        allOrNothing.execute = original
        sys.unraisablehook = previous_hook
    (out / "manifest.json").write_text(json.dumps(dict(source="AequilibraE 1.7.2", commit=head, python=platform.python_version(), numpy=version("numpy"), scipy=version("scipy"), pandas=version("pandas"), pyarrow=version("pyarrow"), scenarios=scenarios), indent=2), encoding="utf-8")
    print(f"Wrote {len(scenarios)} pinned assignment path scenarios to {out}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures/path_files")
    build(parser.parse_args().out.resolve())
