"""Generate Sioux Falls reference outputs from AequilibraE for parity tests.

Run with the pinned reference environment (see reference/setup.py):

    reference/.venvs/aequilibrae/Scripts/python reference/aequilibrae/build_fixtures.py --out fixtures/sioux_falls

`--only PART[,PART...]` rebuilds only the named parts into an existing output
folder and leaves everything else there untouched. Parts: vdf_other,
vdf_assignment, select_link, connectivity, route_choice, route_choice_sl, astar,
sub_area, exclude_links, preload, skim_congested, early_exit, multi_core,
transit. Without `--only`, the folder is wiped and every part is built.

`transit` builds AequilibraE's Coquimbo example and writes the transit graph
builder and optimal-strategies fixtures to the folder `coquimbo` beside the
output folder (see `transit_fixtures.py`).

Everything is computed on one core, because AequilibraE's per-thread load
buffers make multi-core results vary in the last digits. Floats are written
with 17 significant digits so they round-trip exactly.
"""

from __future__ import annotations

import argparse
import json
import platform
import shutil
import sqlite3
import sys
import tempfile
from importlib.metadata import version
from pathlib import Path

import numpy as np
import pandas as pd

FLOAT = "%.17g"
ALGORITHMS = ["msa", "frank-wolfe", "cfw", "bfw"]
# Iteration counts at which flows are captured. A run with max_iter = k and an
# unreachable gap target returns the state after exactly k iterations.
ITERATION_STOPS = [1, 2, 3, 4, 5, 6, 8, 10, 15, 20, 30, 50]
CONVERGED_RGAP = 1e-5
CONVERGED_MAX_ITER = 2000
UNREACHABLE_RGAP = 1e-300


def write_csv(df: pd.DataFrame, path: Path, index: bool = False) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    df.to_csv(path, index=index, float_format=FLOAT, lineterminator="\n")


def matrix_long(matrix: np.ndarray, index: np.ndarray, name: str) -> pd.DataFrame:
    """Flatten a square matrix to origin, destination, value rows in row-major order."""
    n = len(index)
    return pd.DataFrame(
        {
            "origin": np.repeat(index, n),
            "destination": np.tile(index, n),
            name: np.asarray(matrix, dtype=np.float64).reshape(-1),
        }
    )


def export_inputs(project, out: Path) -> None:
    """The raw tables the Rust engine reads, in the row order AequilibraE reads them."""
    db = Path(project.project_base_path) / "project_database.sqlite"
    with sqlite3.connect(db) as conn:
        cols = [r[1] for r in conn.execute("PRAGMA table_info(links);") if r[1] not in ("ogc_fid", "geometry")]
        links = pd.read_sql(f"select {','.join(cols)} from links", conn)
        nodes = pd.read_sql("select node_id, is_centroid from nodes order by node_id", conn)
        modes = pd.read_sql("select mode_id, mode_name, pce, vot from modes", conn)
    write_csv(links, out / "inputs" / "links.csv")
    write_csv(nodes, out / "inputs" / "nodes.csv")
    write_csv(modes, out / "inputs" / "modes.csv")


def export_demand(project, out: Path) -> None:
    single = project.matrices.get_matrix("demand_omx")
    single.computational_view(["matrix"])
    write_csv(matrix_long(single.matrix_view, single.index, "matrix"), out / "inputs" / "demand.csv")
    single.close()

    multi = project.matrices.get_matrix("demand_mc")
    frames = None
    for core in ["car", "trucks", "motorcycle"]:
        multi.computational_view([core])
        part = matrix_long(multi.matrix_view, multi.index, core)
        frames = part if frames is None else frames.assign(**{core: part[core]})
    write_csv(frames, out / "inputs" / "demand_mc.csv")
    multi.close()


def export_graph(graph, out: Path, tag: str) -> None:
    """Internal graph arrays after prepare_graph and set_graph."""
    write_csv(graph.graph, out / "graph" / f"{tag}_graph.csv")
    write_csv(graph.compact_graph, out / "graph" / f"{tag}_compact_graph.csv")
    arrays = {
        "num_nodes": int(graph.num_nodes),
        "num_links": int(graph.num_links),
        "num_zones": int(graph.num_zones),
        "compact_num_nodes": int(graph.compact_num_nodes),
        "compact_num_links": int(graph.compact_num_links),
        "centroids": graph.centroids.tolist(),
        "all_nodes": graph.all_nodes.tolist(),
        "nodes_to_indices": graph.nodes_to_indices.tolist(),
        "fs": graph.fs.tolist(),
        "compact_all_nodes": graph.compact_all_nodes.tolist(),
        "compact_nodes_to_indices": graph.compact_nodes_to_indices.tolist(),
        "compact_fs": graph.compact_fs.tolist(),
        "cost": graph.cost.tolist(),
        "compact_cost": graph.compact_cost.tolist(),
        "block_centroid_flows": bool(graph.block_centroid_flows),
    }
    (out / "graph" / f"{tag}_arrays.json").write_text(json.dumps(arrays, indent=1), encoding="utf-8")


def export_path_trees(graph, out: Path, cost_field: str) -> None:
    """Full shortest-path tree from every centroid on the uncompressed graph."""
    from aequilibrae.paths import PathResults

    graph.set_graph(cost_field)
    graph.set_skimming([cost_field])
    res = PathResults()
    res.prepare(graph)
    rows = []
    centroids = [int(c) for c in graph.centroids]
    for origin in centroids:
        destination = centroids[0] if origin != centroids[0] else centroids[1]
        res.compute_path(origin, destination)
        n = graph.num_nodes
        frame = pd.DataFrame(
            {
                "origin": origin,
                "node_index": np.arange(n),
                "node_id": graph.all_nodes[:n],
                "predecessor": res.predecessors[:n],
                "connector": res.connectors[:n],
                "reached_first": res.reached_first[:n],
                "cost": res.skims[graph.all_nodes[:n], 0],
            }
        )
        rows.append(frame)
        res.reset()
    write_csv(pd.concat(rows, ignore_index=True), out / "paths" / f"trees_{cost_field}.csv")


def export_skims(graph, out: Path, cost_field: str, skim_fields: list[str]) -> None:
    from aequilibrae.paths import NetworkSkimming

    graph.set_graph(cost_field)
    graph.set_skimming(skim_fields)
    skm = NetworkSkimming(graph)
    skm.set_cores(1)
    skm.execute()
    mat = skm.results.skims
    frames = None
    for name in skim_fields:
        mat.computational_view([name])
        part = matrix_long(mat.matrix_view, mat.index, name)
        frames = part if frames is None else frames.assign(**{name: part[name]})
    write_csv(frames, out / "skims" / f"skims_by_{cost_field}.csv")


def export_vdf(out: Path) -> None:
    """BPR travel time and derivative on a grid, including zero and over-capacity flow."""
    from aequilibrae.paths.vdf import VDF

    vdf = VDF()
    vdf.function = "BPR"
    ratios = np.array([0.0, 1e-9, 0.01, 0.1, 0.25, 0.5, 0.75, 0.9, 0.99, 1.0, 1.01, 1.1, 1.5, 2.0, 3.5, 10.0])
    params = [(0.15, 4.0), (0.15, 4.5), (0.6, 5.0), (0.05, 10.0), (1.0, 1.0), (0.2, 2.1)]
    capacities = [1.0, 900.0, 4823.950831]
    fftimes = [1.0, 6.0, 0.0437]
    rows = []
    for alpha, beta in params:
        for cap in capacities:
            for t0 in fftimes:
                for r in ratios:
                    rows.append((alpha, beta, cap, t0, r * cap))
    grid = pd.DataFrame(rows, columns=["alpha", "beta", "capacity", "fftime", "flow"])
    n = len(grid)
    time = np.zeros(n)
    deriv = np.zeros(n)
    # Copies, because the kernels take writable buffers and pandas hands out read-only views.
    args = tuple(np.array(grid[c], dtype=np.float64) for c in ["flow", "capacity", "fftime", "alpha", "beta"]) + (1,)
    vdf.apply_vdf(time, *args)
    vdf.apply_derivative(deriv, *args)
    grid["time"] = time
    grid["derivative"] = deriv
    write_csv(grid, out / "vdf" / "bpr_grid.csv")


def run_assignment(
    project,
    classes_spec: list[dict],
    algorithm: str,
    max_iter: int,
    rgap: float,
    graphs=None,
    block: bool = False,
    vdf: str = "BPR",
    vdf_params: dict | None = None,
    select_links: dict | None = None,
    hook=None,
    preloads: list | None = None,
):
    """One assignment run. Returns (link results, convergence report, final time skims per class).

    `graphs` defaults to the project's graphs by mode; `block` sets centroid blocking.
    `vdf` and `vdf_params` default to BPR with alpha from field `b` and beta from
    field `power`. `select_links` maps a class name to the dictionary passed to
    `TrafficClass.set_select_links`. `hook(assig, classes)` runs after the
    assignment and before the matrices close. `preloads` is a list of
    (name, DataFrame) passed to `add_preload` before the algorithm is set.
    """
    from aequilibrae import TrafficAssignment, TrafficClass

    classes = []
    matrices = []
    for spec in classes_spec:
        graph = (graphs if graphs is not None else project.network.graphs)[spec["mode"]]
        graph.set_graph("free_flow_time")
        graph.set_skimming(["free_flow_time", "distance"])
        graph.set_blocked_centroid_flows(block)
        matrix = project.matrices.get_matrix(spec["matrix"])
        # A list of cores makes one class with several demand cores.
        matrix.computational_view(spec["core"] if isinstance(spec["core"], list) else [spec["core"]])
        matrices.append(matrix)
        cls = TrafficClass(spec["name"], graph, matrix)
        cls.set_pce(spec["pce"])
        if select_links and spec["name"] in select_links:
            cls.set_select_links(select_links[spec["name"]])
        classes.append(cls)

    assig = TrafficAssignment()
    assig.set_classes(classes)
    for name, frame in preloads or []:
        assig.add_preload(frame.copy(), name)
    assig.set_vdf(vdf)
    # A copy, because set_vdf_parameters adds Akcelik's default alpha to the dictionary it is given.
    assig.set_vdf_parameters(dict(vdf_params) if vdf_params is not None else {"alpha": "b", "beta": "power"})
    assig.set_capacity_field("capacity")
    assig.set_time_field("free_flow_time")
    assig.set_algorithm(algorithm)
    assig.set_cores(1)
    assig.max_iter = int(max_iter)
    assig.rgap_target = float(rgap)
    assig.execute()

    results = assig.results().reset_index()
    report = assig.report()
    skims = None
    for cls in classes:
        final = cls._aon_results.skims
        final.computational_view(["free_flow_time"])
        part = matrix_long(final.matrix_view, final.index, f"{cls._id}_time_final")
        skims = part if skims is None else skims.assign(**{f"{cls._id}_time_final": part[f"{cls._id}_time_final"]})
    if hook is not None:
        hook(assig, classes)
    for matrix in matrices:
        matrix.close()
    return results, report, skims


SINGLE_CLASS = [{"name": "car", "mode": "c", "matrix": "demand_omx", "core": "matrix", "pce": 1.0}]
MULTI_CLASS = [
    {"name": "car", "mode": "c", "matrix": "demand_mc", "core": "car", "pce": 1.0},
    {"name": "truck", "mode": "T", "matrix": "demand_mc", "core": "trucks", "pce": 2.5},
    {"name": "motorcycle", "mode": "M", "matrix": "demand_mc", "core": "motorcycle", "pce": 0.2},
]


def export_assignments(project, out: Path, label: str, classes_spec: list[dict]) -> dict:
    summary = {}
    base = out / "assignment" / label

    results, report, _ = run_assignment(project, classes_spec, "all-or-nothing", 1, UNREACHABLE_RGAP)
    write_csv(results, base / "aon_results.csv")

    for algorithm in ALGORITHMS:
        for k in ITERATION_STOPS:
            results, report, _ = run_assignment(project, classes_spec, algorithm, k, UNREACHABLE_RGAP)
            write_csv(results, base / algorithm / f"iter_{k:04d}_results.csv")
            if k == ITERATION_STOPS[-1]:
                write_csv(report, base / algorithm / "report_first_iterations.csv")
        results, report, skims = run_assignment(project, classes_spec, algorithm, CONVERGED_MAX_ITER, CONVERGED_RGAP)
        write_csv(results, base / algorithm / "converged_results.csv")
        write_csv(report, base / algorithm / "converged_report.csv")
        write_csv(skims, base / algorithm / "converged_skims.csv")
        summary[algorithm] = {
            "converged_iterations": int(report.iteration.iloc[-1]),
            "converged_rgap": float(report.rgap.iloc[-1]),
        }
        print(f"{label} {algorithm}: {summary[algorithm]}", flush=True)
    return summary


VARIANT_SPUR_LINKS = [
    # link_id, a_node, b_node, direction: a two-way spur (removed by the dead-end
    # propagation rule) and a one-way spur into the network (removed by expansion).
    (1001, 1001, 3, 0),
    (1002, 1002, 5, 1),
]
VARIANT_ITERATION_STOPS = {"msa": 10, "bfw": 20}


def variant_network(links: pd.DataFrame) -> pd.DataFrame:
    """Sioux Falls rewritten to exercise what the original cannot.

    Every opposing pair of one-way links becomes one two-way link (direction 0)
    with its own AB and BA values, except every fifth pair, which stays as two
    links with the second stored backwards (direction -1). Two spur links to
    non-centroid nodes are added for dead-end removal. Distance, capacity, and
    free-flow time become directional fields.
    """
    by_nodes = {(int(r.a_node), int(r.b_node)): r for r in links.itertuples()}
    rows, used, pair = [], set(), 0

    def row(link_id, a, b, direction, ab, ba):
        return {
            "link_id": int(link_id),
            "a_node": int(a),
            "b_node": int(b),
            "direction": int(direction),
            "modes": "cMT",
            "distance_ab": ab.distance,
            "distance_ba": ba.distance,
            "capacity_ab": ab.capacity_ab,
            "capacity_ba": ba.capacity_ab,
            "free_flow_time_ab": ab.free_flow_time,
            "free_flow_time_ba": ba.free_flow_time,
            "b": ab.b,
            "power": ab.power,
        }

    for r in links.sort_values("link_id").itertuples():
        if r.link_id in used:
            continue
        used.add(r.link_id)
        partner = by_nodes.get((int(r.b_node), int(r.a_node)))
        if partner is None or partner.link_id in used:
            rows.append(row(r.link_id, r.a_node, r.b_node, 1, r, r))
            continue
        used.add(partner.link_id)
        if pair % 5 == 4:
            rows.append(row(r.link_id, r.a_node, r.b_node, 1, r, r))
            rows.append(row(partner.link_id, r.a_node, r.b_node, -1, partner, partner))
        else:
            rows.append(row(r.link_id, r.a_node, r.b_node, 0, r, partner))
        pair += 1
    spur = links.iloc[0]
    for link_id, a, b, direction in VARIANT_SPUR_LINKS:
        rows.append(row(link_id, a, b, direction, spur, spur))
    return pd.DataFrame(rows)


def export_variant(project, out: Path) -> dict:
    """Graph, trees, skims, and assignments on the variant network, centroid blocking on."""
    from aequilibrae.paths import Graph

    db = Path(project.project_base_path) / "project_database.sqlite"
    with sqlite3.connect(db) as conn:
        links = pd.read_sql("select link_id, a_node, b_node, distance, capacity_ab, free_flow_time, b, power from links", conn)
    net = variant_network(links)
    base = out / "variant"
    write_csv(net, base / "inputs" / "links.csv")

    graph = Graph()
    graph.mode = "c"
    graph.network = net
    graph.prepare_graph(np.arange(1, 25, dtype=np.int64))
    graph.set_graph("free_flow_time")
    graph.set_skimming(["free_flow_time", "distance"])
    graph.set_blocked_centroid_flows(True)
    export_graph(graph, base, "variant")
    (base / "graph" / "variant_dead_end_links.json").write_text(
        json.dumps(sorted(int(x) for x in graph.dead_end_links)), encoding="utf-8"
    )
    export_path_trees(graph, base, "free_flow_time")
    export_skims(graph, base, "free_flow_time", ["free_flow_time", "distance"])

    graphs = {"c": graph}
    # All-or-nothing with centroid blocking on. Every Sioux Falls node is a
    # centroid, so blocking leaves only direct links; equilibrium runs with it on
    # would never change their all-or-nothing answer, so they run with it off.
    results, _, _ = run_assignment(project, SINGLE_CLASS, "all-or-nothing", 1, UNREACHABLE_RGAP, graphs, True)
    write_csv(results, base / "assignment" / "aon_results.csv")
    summary = {}
    for algorithm, k in VARIANT_ITERATION_STOPS.items():
        results, report, skims = run_assignment(project, SINGLE_CLASS, algorithm, k, UNREACHABLE_RGAP, graphs, False)
        write_csv(results, base / "assignment" / algorithm / f"iter_{k:04d}_results.csv")
        write_csv(report, base / "assignment" / algorithm / f"iter_{k:04d}_report.csv")
        write_csv(skims, base / "assignment" / algorithm / f"iter_{k:04d}_skims.csv")
        summary[algorithm] = {"iterations": k, "rgap": float(report.rgap.iloc[-1])}
    summary["links"] = int(len(net))
    summary["dead_end_links"] = sorted({int(x) for x in graph.dead_end_links})
    print(f"variant: {summary}", flush=True)
    return summary


# ---------------------------------------------------------------------------
# Other volume-delay functions: BPR2, conical, INRETS, Akcelik.

VDF_RATIOS = [0.0, 1e-9, 0.01, 0.1, 0.25, 0.5, 0.75, 0.9, 0.99, 1.0, 1.01, 1.1, 1.5, 2.0, 3.5, 10.0]
VDF_CAPACITIES = [1.0, 900.0, 4823.950831]
VDF_FFTIMES = [1.0, 6.0, 0.0437]
# Parameter sets per function, in the order the kernels take them
# (`traffic_assignment.py:418-423`). Conical pairs follow Spiess's rule
# beta = (2 alpha - 1) / (2 alpha - 2), plus two that do not. Akcelik's tau is
# kept above zero: at tau = 0 and v = c the derivative divides by zero, and
# Cython (cdivision off) stops the loop with an ignored ZeroDivisionError.
VDF_GRIDS = {
    "bpr2": (["alpha", "beta"], [(0.15, 4.0), (0.15, 4.5), (0.6, 5.0), (0.05, 10.0), (1.0, 1.0), (0.2, 2.1)]),
    "conical": (["alpha", "beta"], [(4.0, 7.0 / 6.0), (2.0, 1.5), (10.0, 19.0 / 18.0), (1.5, 2.0), (0.5, 1.0), (6.0, 3.0)]),
    "inrets": (["alpha"], [(0.0,), (0.3,), (0.5,), (0.9,), (1.0,)]),
    "akcelik": (
        ["alpha", "tau", "length"],
        [(a, t, ln) for a in (0.25, 0.1) for t in (0.5, 8.0, 1600.0) for ln in (1.0, 3.5)],
    ),
}


def export_vdf_other(out: Path) -> dict:
    """Values and derivatives of the four other volume-delay functions on a grid."""
    from aequilibrae.paths.vdf import VDF

    counts = {}
    for name, (pnames, psets) in VDF_GRIDS.items():
        vdf = VDF()
        vdf.function = name.upper()
        rows = []
        for params in psets:
            for cap in VDF_CAPACITIES:
                for t0 in VDF_FFTIMES:
                    for r in VDF_RATIOS:
                        rows.append((*params, cap, t0, r * cap))
        grid = pd.DataFrame(rows, columns=[*pnames, "capacity", "fftime", "flow"])
        n = len(grid)
        time = np.zeros(n)
        deriv = np.zeros(n)
        args = tuple(np.array(grid[c], dtype=np.float64) for c in ["flow", "capacity", "fftime", *pnames]) + (1,)
        vdf.apply_vdf(time, *args)
        vdf.apply_derivative(deriv, *args)
        grid["time"] = time
        grid["derivative"] = deriv
        write_csv(grid, out / "vdf" / f"{name}_grid.csv")
        counts[name] = n
    return counts


# Parameters for the Sioux Falls assignment with each function. BPR2 reuses
# the network's BPR fields. Akcelik leaves alpha out so upstream's default
# 0.25 applies, takes tau as one value, and takes "length" from the
# free_flow_time field so that it varies by link (a test case, not a
# recommended setting).
VDF_ASSIGNMENT_PARAMS = {
    "bpr2": {"alpha": "b", "beta": "power"},
    "conical": {"alpha": 4.0, "beta": 7.0 / 6.0},
    "inrets": {"alpha": 0.9},
    "akcelik": {"tau": 800.0, "length": "free_flow_time"},
}
VDF_ASSIGNMENT_ALGORITHMS = ["msa", "frank-wolfe", "bfw"]
VDF_ASSIGNMENT_STOPS = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 15, 20, 30]


def export_vdf_assignment(project, out: Path) -> dict:
    """Sioux Falls, single class, with each other volume-delay function."""
    summary = {}
    for name, params in VDF_ASSIGNMENT_PARAMS.items():
        for algorithm in VDF_ASSIGNMENT_ALGORITHMS:
            base = out / "vdf_assignment" / name / algorithm
            for k in VDF_ASSIGNMENT_STOPS:
                results, report, skims = run_assignment(
                    project, SINGLE_CLASS, algorithm, k, UNREACHABLE_RGAP, vdf=name.upper(), vdf_params=params
                )
                write_csv(results, base / f"iter_{k:04d}_results.csv")
                if k == VDF_ASSIGNMENT_STOPS[-1]:
                    write_csv(report, base / "report.csv")
                    write_csv(skims, base / "skims.csv")
            summary[f"{name}/{algorithm}"] = {"rgap": float(report.rgap.iloc[-1])}
            print(f"vdf_assignment {name} {algorithm}: {summary[f'{name}/{algorithm}']}", flush=True)
    return summary


# ---------------------------------------------------------------------------
# Select-link analysis.

# Link sets by class. Every set is "any of these links" (`basic_path_finding.pyx:117-133`).
# "dup_9" names link 9 twice, which upstream drops with a warning; "dir0_25"
# selects link 25 in both directions with direction 0.
SELECT_LINKS_SINGLE = {
    "car": {
        "sl_9_or_6": [(9, 1), (6, 1)],
        "just_3": [(3, 1)],
        "sl_39_66_or_73": [(39, 1), (66, 1), (73, 1)],
        "dir0_25": [(25, 0)],
        "dup_9": [(9, 1), (9, 1), (10, 1)],
    }
}
SELECT_LINKS_MULTI = {
    "car": {"sl_9_or_6": [(9, 1), (6, 1)], "just_3": [(3, 1)]},
    "truck": {"sl_39_66_or_73": [(39, 1), (66, 1), (73, 1)]},
    "motorcycle": {"just_3": [(3, 1)], "sl_20": [(20, 1)]},
}
# On the variant network (see variant_network): link 1 is two-way (direction
# 0), so (1, 0) selects both of its edges and (4, -1) only the BA edge of link
# 4; link 35 is stored backwards (direction -1), so it is selected as (35, -1).
SELECT_LINKS_VARIANT = {
    "car": {
        "both_1": [(1, 0)],
        "ba_4": [(4, -1)],
        "rev_35_or_ab_9": [(35, -1), (9, 1)],
    }
}
SELECT_LINK_RUNS = {
    "single_class": (SINGLE_CLASS, SELECT_LINKS_SINGLE, {"msa": [1, 2, 5, 10], "bfw": [1, 2, 3, 4, 5, 6, 10, 20, 30]}),
    "multi_class": (MULTI_CLASS, SELECT_LINKS_MULTI, {"bfw": [1, 2, 3, 4, 5, 10, 20]}),
    "variant": (SINGLE_CLASS, SELECT_LINKS_VARIANT, {"bfw": [1, 2, 3, 5, 10]}),
}


def variant_graphs(project) -> dict:
    """The variant network's car graph, built as export_variant builds it."""
    from aequilibrae.paths import Graph

    db = Path(project.project_base_path) / "project_database.sqlite"
    with sqlite3.connect(db) as conn:
        links = pd.read_sql(
            "select link_id, a_node, b_node, distance, capacity_ab, free_flow_time, b, power from links", conn
        )
    graph = Graph()
    graph.mode = "c"
    graph.network = variant_network(links)
    graph.prepare_graph(np.arange(1, 25, dtype=np.int64))
    return {"c": graph}


def select_link_outputs(assig, classes) -> tuple[pd.DataFrame, pd.DataFrame]:
    """Select-link flows (network form) and select-link OD matrices of every class."""
    flows = assig.select_link_flows().reset_index()
    od = None
    for cls in classes:
        res = cls.results.select_link_od
        # The in-memory matrix's index is never set (all zeros); rows follow the graph's centroids.
        for name in res.names:
            m = res.matrix[name][:, :, 0]
            part = matrix_long(m, cls.graph.centroids, f"{cls._id}_{name}")
            od = part if od is None else od.assign(**{f"{cls._id}_{name}": part[f"{cls._id}_{name}"]})
    return flows, od


def export_select_link(project, out: Path) -> dict:
    summary = {}
    for label, (classes_spec, select_links, stops_by_algorithm) in SELECT_LINK_RUNS.items():
        base = out / "select_link" / label
        graphs = variant_graphs(project) if label == "variant" else None
        algorithms = [("all-or-nothing", [1])] + list(stops_by_algorithm.items())
        for algorithm, stops in algorithms:
            for k in stops:
                captured = {}

                def hook(assig, classes):
                    captured["flows"], captured["od"] = select_link_outputs(assig, classes)

                results, report, _ = run_assignment(
                    project,
                    classes_spec,
                    algorithm,
                    k,
                    UNREACHABLE_RGAP,
                    graphs=graphs,
                    select_links=select_links,
                    hook=hook,
                )
                d = base / ("aon" if algorithm == "all-or-nothing" else algorithm)
                write_csv(results, d / f"iter_{k:04d}_results.csv")
                write_csv(captured["flows"], d / f"iter_{k:04d}_sl_flows.csv")
                write_csv(captured["od"], d / f"iter_{k:04d}_sl_od.csv")
                if algorithm != "all-or-nothing" and k == stops[-1]:
                    write_csv(report, d / "report.csv")
            summary[f"{label}/{algorithm}"] = stops
    print(f"select_link: {summary}", flush=True)
    return summary


# ---------------------------------------------------------------------------
# Connectivity analysis.

# Links cut from Sioux Falls for the connectivity test: every link leaving
# node 7 (so 7 reaches no other zone) and every link entering node 20 (so no
# other zone reaches 20).
CUT_FROM_NODE = 7
CUT_INTO_NODE = 20


def cut_network(links: pd.DataFrame) -> pd.DataFrame:
    """Sioux Falls with the links out of CUT_FROM_NODE and into CUT_INTO_NODE removed."""
    keep = links[(links.a_node != CUT_FROM_NODE) & (links.b_node != CUT_INTO_NODE)].sort_values("link_id")
    rows = []
    for r in keep.itertuples():
        rows.append(
            {
                "link_id": int(r.link_id),
                "a_node": int(r.a_node),
                "b_node": int(r.b_node),
                "direction": 1,
                "modes": "cMT",
                "distance_ab": r.distance,
                "distance_ba": r.distance,
                "capacity_ab": r.capacity_ab,
                "capacity_ba": r.capacity_ab,
                "free_flow_time_ab": r.free_flow_time,
                "free_flow_time_ba": r.free_flow_time,
                "b": r.b,
                "power": r.power,
            }
        )
    return pd.DataFrame(rows)


def connectivity_pairs(graph, block: bool) -> pd.DataFrame:
    from aequilibrae.paths.connectivity_analysis import ConnectivityAnalysis

    graph.set_graph("distance")
    graph.set_blocked_centroid_flows(block)
    conn = ConnectivityAnalysis(graph)
    conn.set_cores(1)
    conn.execute()
    pairs = conn.disconnected_pairs
    if len(pairs) == 0:
        pairs = pd.DataFrame({"origin": pd.Series([], dtype=np.int64), "destination": pd.Series([], dtype=np.int64)})
    return pairs.reset_index(drop=True)


def export_connectivity(project, out: Path) -> dict:
    """Disconnected zone pairs on Sioux Falls, a cut copy of it, and the variant, blocking off and on."""
    from aequilibrae.paths import Graph

    db = Path(project.project_base_path) / "project_database.sqlite"
    with sqlite3.connect(db) as conn:
        links = pd.read_sql(
            "select link_id, a_node, b_node, distance, capacity_ab, free_flow_time, b, power from links", conn
        )
    base = out / "connectivity"
    cut = cut_network(links)
    write_csv(cut, base / "cut_links.csv")

    def custom(net):
        g = Graph()
        g.mode = "c"
        g.network = net
        g.prepare_graph(np.arange(1, 25, dtype=np.int64))
        return g

    graphs = {
        "sioux_falls": project.network.graphs["c"],
        "cut": custom(cut),
        "variant": custom(variant_network(links)),
    }
    summary = {}
    for name, graph in graphs.items():
        for block in (False, True):
            pairs = connectivity_pairs(graph, block)
            tag = f"{name}_{'blocked' if block else 'open'}"
            write_csv(pairs, base / f"{tag}.csv")
            summary[tag] = int(len(pairs))
    print(f"connectivity: {summary}", flush=True)
    return {"cut_from_node": CUT_FROM_NODE, "cut_into_node": CUT_INTO_NODE, "disconnected_pairs": summary}


# Route choice (paths/route_choice.py and the route_choice_*.pyx Cython) on the car
# graph by free-flow time. Each run is made with one core and again with four, to show
# whether thread count changes the choice sets. BFS-LE shuffles its queue
# (route_choice_set.pyx:636-638) only when the route set could fill at that depth, so
# the depth-limited BFS-LE runs never draw a random number; "bfsle_routes" does.
ROUTE_CHOICE_RUNS = {
    "lp": {"algorithm": "lp", "block": False, "params": {"max_routes": 5, "penalty": 1.1}},
    "lp_psl": {
        "algorithm": "lp",
        "block": False,
        "params": {"max_routes": 8, "max_depth": 12, "penalty": 1.05, "beta": 2.0, "cutoff_prob": 0.5},
    },
    "bfsle_depth": {"algorithm": "bfsle", "block": False, "params": {"max_depth": 3}},
    "bfsle_lp_depth": {"algorithm": "bfsle", "block": False, "params": {"max_depth": 3, "penalty": 1.1}},
    "bfsle_routes": {"algorithm": "bfsle", "block": False, "params": {"max_routes": 5, "seed": 0}},
    # Every Sioux Falls node is a centroid, so with blocking only neighbours connect.
    "lp_blocked": {"algorithm": "lp", "block": True, "params": {"max_routes": 3, "penalty": 1.1}},
}


def route_choice_run(project, spec: dict, cores: int):
    from aequilibrae.paths import RouteChoice

    graph = project.network.graphs["c"]
    graph.set_graph("free_flow_time")
    graph.set_blocked_centroid_flows(spec["block"])
    matrix = project.matrices.get_matrix("demand_omx")
    matrix.computational_view(["matrix"])
    rc = RouteChoice(graph)
    rc.set_choice_set_generation(spec["algorithm"], **spec["params"])
    rc.set_cores(cores)
    rc.add_demand(matrix)
    rc.prepare()
    rc.execute(perform_assignment=True)
    routes = rc.get_results().copy()
    loads = rc.get_load_results().reset_index()
    ods = rc.demand.df.reset_index()
    matrix.close()
    return routes, loads, ods


def route_key(df: pd.DataFrame) -> set:
    return {
        (int(o), int(d), tuple(int(x) for x in r))
        for o, d, r in zip(df["origin id"], df["destination id"], df["route set"])
    }


def export_route_choice(project, out: Path) -> dict:
    summary = {}
    for tag, spec in ROUTE_CHOICE_RUNS.items():
        base = out / "route_choice" / tag
        routes, loads, ods = route_choice_run(project, spec, 1)
        routes4, loads4, _ = route_choice_run(project, spec, 4)
        same_sets = route_key(routes) == route_key(routes4)
        cols = ["origin id", "destination id"]
        routes = routes.assign(route_index=routes.groupby(cols).cumcount())
        table = pd.DataFrame(
            {
                "origin": routes["origin id"].astype("int64"),
                "destination": routes["destination id"].astype("int64"),
                "route_index": routes["route_index"].astype("int64"),
                "links": [" ".join(str(int(x)) for x in r) for r in routes["route set"]],
                "cost": routes["cost"],
                "mask": routes["mask"].astype("int64"),
                "path_overlap": routes["path overlap"],
                "probability": routes["probability"],
            }
        )
        write_csv(table, base / "routes.csv")
        write_csv(loads, base / "loads.csv")
        write_csv(
            pd.DataFrame({"origin": ods["origin id"], "destination": ods["destination id"], "demand": ods["matrix"]}),
            base / "ods.csv",
        )
        diff = loads.set_index("link_id") - loads4.set_index("link_id")
        summary[tag] = {
            "spec": spec,
            "ods": int(len(ods)),
            "routes": int(len(table)),
            "choice_sets_same_with_4_cores": bool(same_sets),
            "max_abs_load_difference_4_cores": float(np.nanmax(np.abs(diff.to_numpy()))),
        }
        print(f"route_choice {tag}: {summary[tag]}", flush=True)
    return summary


# ---------------------------------------------------------------------------
# Select-link sets inside route choice (route_choice.py:514-641 and
# route_choice_link_loading_results.pyx:374-487). Each set is OR'd AND sets of
# (link_id, direction); direction 0 takes both directions. Links: 9 = 4-5,
# 35 = 12-3, 27 = 10-11, 34 = 11-14 (consecutive), 1 = 1-2 and 3 = 2-1 (never
# on one route), 25 = 9-10.
ROUTE_CHOICE_SL_SETS = {
    "single_9": [[(9, 1)]],
    "or_9_35": [[(9, 1)], [(35, 1)]],
    "and_27_34": [[(27, 1), (34, 1)]],
    "or_9_and_27_34": [[(9, 1)], [(27, 1), (34, 1)]],
    "and_never_1_3": [[(1, 1), (3, 1)]],
    "dir0_25": [[(25, 0)]],
}
ROUTE_CHOICE_SL_RUNS = ["lp", "bfsle_depth"]


def coo_rows(od: dict) -> pd.DataFrame:
    """Select-link OD matrices as (set, origin index, destination index, value), duplicates summed by todok()."""
    rows = []
    for name, cols in od.items():
        for col, m in cols.items():
            for (o, d), v in m.to_scipy().todok().items():
                rows.append((str(name), str(col), int(o), int(d), float(v)))
    return pd.DataFrame(rows, columns=["set", "column", "origin_index", "destination_index", "value"])


def export_route_choice_sl(project, out: Path) -> dict:
    from aequilibrae.paths import RouteChoice

    summary = {}
    for tag in ROUTE_CHOICE_SL_RUNS:
        spec = ROUTE_CHOICE_RUNS[tag]
        graph = project.network.graphs["c"]
        graph.set_graph("free_flow_time")
        graph.set_blocked_centroid_flows(spec["block"])
        matrix = project.matrices.get_matrix("demand_omx")
        matrix.computational_view(["matrix"])
        rc = RouteChoice(graph)
        rc.set_choice_set_generation(spec["algorithm"], **spec["params"])
        rc.set_cores(1)
        rc.add_demand(matrix)
        rc.set_select_links(ROUTE_CHOICE_SL_SETS)
        rc.prepare()
        rc.execute(perform_assignment=True)
        base = out / "route_choice_sl" / tag
        od = coo_rows(rc.get_select_link_od_matrix_results())
        loads = rc.get_select_link_loading_results().reset_index()
        write_csv(od, base / "sl_od.csv")
        write_csv(loads, base / "sl_loads.csv")
        ods = rc.demand.df.reset_index()
        write_csv(
            pd.DataFrame({"origin": ods["origin id"], "destination": ods["destination id"], "demand": ods["matrix"]}),
            base / "ods.csv",
        )
        matrix.close()
        summary[tag] = {"entries_by_set": {k: int((od["set"] == k).sum()) for k in ROUTE_CHOICE_SL_SETS}}
        print(f"route_choice_sl {tag}: {summary[tag]}", flush=True)
    return {"sets": {k: [[list(x) for x in a] for a in v] for k, v in ROUTE_CHOICE_SL_SETS.items()}, "summary": summary}


# ---------------------------------------------------------------------------
# Sub-area analysis (paths/sub_area.py). The polygons are defined here on
# Sioux Falls' coordinates (EPSG:4326), with vertices snapped to node
# coordinates where a boundary case needs an exact touch:
#
# - "downtown" holds nodes 10, 16, and 17. Node 15 is a vertex of the ring, so
#   it is an interior node (sjoin "intersects") and links that end there only
#   touch the boundary (not gateways). A notch from the east touches link 16-17
#   at one point between its ends (x of node 16, which nodes 8, 16, 17 share),
#   so 16-17 and 17-16 cross the boundary under DE-9IM without leaving.
# - "overlap": a rectangle whose bottom edge runs along link 22-23 (y of nodes
#   22 and 23), so those links meet the boundary along a stretch (not
#   crossing), while 14-15 crosses it twice.
# - "hole": a rectangle with a hole around node 15.
#
# Sub-area runs use the downtown polygon with route choice by link
# penalisation (AequilibraE's own example settings: 3 routes, penalty 1.02)
# and by BFS-LE to depth 2, on one core.
SUB_AREA_RUNS = {
    "lp": {"algorithm": "lp", "params": {"max_routes": 3, "penalty": 1.02}},
    "bfsle": {"algorithm": "bfsle", "params": {"max_depth": 2}},
}


def sub_area_polygons(xy: dict) -> dict:
    """Rings (exterior first, then holes) of each test polygon."""
    x15, y15 = xy[15]
    x16 = xy[16][0]
    y22 = xy[22][1]
    return {
        "downtown": [
            [
                (-96.7400, 43.5350),
                (x15, y15),
                (-96.7200, 43.5340),
                (-96.7050, 43.5380),
                (-96.7050, 43.5420),
                (x16, 43.5440),
                (-96.7050, 43.5460),
                (-96.7050, 43.5475),
                (-96.7400, 43.5475),
            ]
        ],
        "overlap": [[(-96.7450, y22), (-96.7350, y22), (-96.7350, 43.5310), (-96.7450, 43.5310)]],
        "hole": [
            [(-96.7600, 43.5200), (-96.7000, 43.5200), (-96.7000, 43.5600), (-96.7600, 43.5600)],
            [(-96.7350, 43.5260), (-96.7350, 43.5330), (-96.7280, 43.5330), (-96.7280, 43.5260)],
        ],
    }


def ring_text(ring) -> str:
    return ";".join(f"{x!r},{y!r}" for x, y in ring)


def export_sub_area(project, out: Path) -> dict:
    import geopandas as gpd
    from shapely.geometry import Polygon

    from aequilibrae.paths import SubAreaAnalysis

    base = out / "sub_area"
    nodes = gpd.GeoDataFrame(project.network.nodes.data).set_index("node_id")
    links = gpd.GeoDataFrame(project.network.links.data)
    xy = {int(n): (float(g.x), float(g.y)) for n, g in nodes.geometry.items()}
    write_csv(
        pd.DataFrame({"node_id": list(xy), "x": [v[0] for v in xy.values()], "y": [v[1] for v in xy.values()]}),
        base / "geometry" / "nodes.csv",
    )
    # Coordinates as Python reprs, which round-trip exactly.
    write_csv(
        pd.DataFrame({"link_id": links.link_id.astype("int64"), "coords": [ring_text(g.coords) for g in links.geometry]}),
        base / "geometry" / "links.csv",
    )
    polygons = sub_area_polygons(xy)
    summary = {}
    for name, rings in polygons.items():
        poly = gpd.GeoDataFrame(geometry=[Polygon(rings[0], rings[1:])], crs=nodes.crs)
        boundary = poly.union_all().boundary
        crossing = links[links.crosses(boundary)].sort_index()
        inside = nodes.sjoin(poly, how="inner").sort_index()
        d = base / "geometry" / name
        write_csv(pd.DataFrame({"ring": list(range(len(rings))), "coords": [ring_text(r) for r in rings]}), d / "rings.csv")
        write_csv(pd.DataFrame({"link_id": crossing.link_id.astype("int64")}), d / "gateway_links.csv")
        write_csv(pd.DataFrame({"node_id": inside.index.astype("int64")}), d / "interior_nodes.csv")
        summary[f"geometry/{name}"] = {
            "gateway_links": [int(x) for x in crossing.link_id],
            "interior_nodes": [int(x) for x in inside.index],
            "touching_not_crossing": [int(x) for x in links[links.intersects(boundary) & ~links.crosses(boundary)].link_id],
        }

    zones = gpd.GeoDataFrame(geometry=[Polygon(polygons["downtown"][0])], crs=nodes.crs)
    for tag, spec in SUB_AREA_RUNS.items():
        graph = project.network.graphs["c"]
        graph.set_graph("free_flow_time")
        graph.set_blocked_centroid_flows(False)
        matrix = project.matrices.get_matrix("demand_omx")
        matrix.computational_view(["matrix"])
        sa = SubAreaAnalysis(graph, zones, matrix, project=project)
        sa.rc.set_choice_set_generation(spec["algorithm"], **spec["params"], store_results=False)
        sa.rc.set_cores(1)
        sa.rc.execute(perform_assignment=True)
        d = base / tag
        ig = sa.interior_graph.reset_index()
        write_csv(
            pd.DataFrame(
                {
                    "link_id": ig.link_id.astype("int64"),
                    "direction": ig.direction.astype("int64"),
                    "a_node": ig.a_node.astype("int64"),
                    "b_node": ig.b_node.astype("int64"),
                }
            ),
            d / "interior_graph.csv",
        )
        # Every select-link set's OD matrix, in the order the sets were given.
        sl = sa.rc.get_select_link_od_matrix_results()
        rows = []
        for k, key in enumerate(list(sa.single_edges) + list(sa.edge_pairs)):
            for (o, dd), v in sl[key]["matrix"].to_scipy().todok().items():
                rows.append((k, str(key), int(o), int(dd), float(v)))
        write_csv(
            pd.DataFrame(rows, columns=["set_index", "set", "origin_index", "destination_index", "value"]),
            d / "sl_od.csv",
        )
        ods = sa.rc.demand.df.reset_index()
        write_csv(
            pd.DataFrame({"origin": ods["origin id"], "destination": ods["destination id"], "demand": ods["matrix"]}),
            d / "ods.csv",
        )
        stats = {"gateway_edges": len(sa.single_edges), "sets": len(sa.single_edges) + len(sa.edge_pairs)}
        for keep in (False, True):
            dem = sa.post_process(keep_original_ods=keep)
            stats[f"rows_keep_{keep}"] = int(len(dem))
            stats[f"duplicate_keys_keep_{keep}"] = int(dem.index.duplicated().sum())
            flat = dem.reset_index()
            cols = {"origin id": "origin", "destination id": "destination", "matrix": "demand"}
            if keep:
                cols |= {"original origin id": "original_origin", "original destination id": "original_destination"}
            write_csv(flat.rename(columns=cols)[list(cols.values())], d / f"demand_keep_{str(keep).lower()}.csv")
        matrix.close()
        summary[tag] = stats
        print(f"sub_area {tag}: {stats}", flush=True)
    return {"runs": SUB_AREA_RUNS, "summary": summary}


# ---------------------------------------------------------------------------
# Graph.exclude_links (graph.py:348-364) on the car graph: links 10 (4-11),
# 27 (10-11), and 46 (15-22), plus 999, which is not in the network. The graph
# is prepared again by exclude_links itself; the project's graphs are rebuilt
# afterwards so later parts see the full network.
EXCLUDED_LINKS = [10, 27, 46, 999]


def export_exclude_links(project, out: Path) -> dict:
    base = out / "exclude_links"
    graph = project.network.graphs["c"]
    graph.set_blocked_centroid_flows(False)
    graph.exclude_links(EXCLUDED_LINKS)
    graph.set_graph("free_flow_time")
    graph.set_skimming(["free_flow_time", "distance"])
    export_graph(graph, base, "mode_c")
    export_skims(graph, base, "free_flow_time", ["free_flow_time", "distance"])
    results, _, _ = run_assignment(project, SINGLE_CLASS, "all-or-nothing", 1, UNREACHABLE_RGAP, graphs={"c": graph})
    write_csv(results, base / "aon_results.csv")
    results, report, _ = run_assignment(project, SINGLE_CLASS, "bfw", 10, UNREACHABLE_RGAP, graphs={"c": graph})
    write_csv(results, base / "bfw" / "iter_0010_results.csv")
    write_csv(report, base / "bfw" / "report.csv")
    project.network.build_graphs()
    print(f"exclude_links: {EXCLUDED_LINKS}", flush=True)
    return {"excluded": EXCLUDED_LINKS}


# ---------------------------------------------------------------------------
# Preload (traffic_assignment.py:527-572, linear_approximation.py:111-115 and
# :244-249): two named preloads, written out so the Rust test reads the same
# values. On Sioux Falls every third link and five others; on the variant
# network (two-way links, so directions 1 and -1) every fourth graph edge.
PRELOAD_STOPS = {"all-or-nothing": [1], "msa": [1, 2, 5, 10], "frank-wolfe": [1, 2, 5, 10], "cfw": [2, 3, 5, 10],
                 "bfw": [1, 2, 3, 5, 10, 20]}
PRELOAD_VARIANT_STOPS = {"all-or-nothing": [1], "bfw": [5]}


def preload_frames(graph, variant: bool) -> list:
    g = graph.graph.sort_values("__supernet_id__")
    if variant:
        rows = g[["link_id", "direction"]].iloc[::4]
        a = pd.DataFrame({"link_id": rows.link_id.values, "direction": rows.direction.values,
                          "preload": [150.0 + 2.5 * k for k in range(len(rows))]})
        b = pd.DataFrame({"link_id": [3, 9, 1001], "direction": [1, -1, 1], "preload": [400.0, 75.5, 33.0]})
    else:
        ids = sorted(set(int(x) for x in g.link_id))
        a = pd.DataFrame({"link_id": ids[::3], "direction": 1, "preload": [250.0 + 7.5 * i for i in ids[::3]]})
        b = pd.DataFrame({"link_id": [9, 27, 34, 40, 2], "direction": 1,
                          "preload": [120.5, 80.25, 60.0, 45.0, 1000.0]})
    return [("trucks_through", a), ("buses", b)]


def export_preload(project, out: Path) -> dict:
    summary = {}
    for label, graphs, stops in [("sioux_falls", None, PRELOAD_STOPS),
                                 ("variant", variant_graphs(project), PRELOAD_VARIANT_STOPS)]:
        base = out / "preload" / label
        graph = (graphs or project.network.graphs)["c"]
        frames = preload_frames(graph, label == "variant")
        for name, frame in frames:
            write_csv(frame, base / f"preload_{name}.csv")
        for algorithm, ks in stops.items():
            for k in ks:
                results, report, _ = run_assignment(
                    project, SINGLE_CLASS, algorithm, k, UNREACHABLE_RGAP, graphs=graphs, preloads=frames
                )
                d = base / ("aon" if algorithm == "all-or-nothing" else algorithm)
                write_csv(results, d / f"iter_{k:04d}_results.csv")
                if algorithm != "all-or-nothing" and k == ks[-1]:
                    write_csv(report, d / "report.csv")
        summary[label] = stops
    print(f"preload: {summary}", flush=True)
    return {"stops": summary}


# ---------------------------------------------------------------------------
# TrafficAssignment.skim_congested(["distance"]) after a run
# (traffic_assignment.py:582-600, traffic_class.py:191-208).
SKIM_CONGESTED_RUNS = {
    "single_msa": ("single", "msa", 10),
    "single_bfw": ("single", "bfw", 20),
    "multi_bfw": ("multi", "bfw", 10),
    "variant_msa": ("variant", "msa", 5),
}


def export_skim_congested(project, out: Path) -> dict:
    for tag, (kind, algorithm, k) in SKIM_CONGESTED_RUNS.items():
        captured = {}

        def hook(assig, classes):
            mats = assig.skim_congested(["distance"], return_matrices=True)
            frames = None
            for cls in classes:
                m = mats[cls._id]
                for name in m.names:
                    m.computational_view([name])
                    col = f"{cls._id}_{name}"
                    part = matrix_long(m.matrix_view, m.index, col)
                    frames = part if frames is None else frames.assign(**{col: part[col]})
            captured["skims"] = frames

        spec = MULTI_CLASS if kind == "multi" else SINGLE_CLASS
        graphs = variant_graphs(project) if kind == "variant" else None
        results, report, _ = run_assignment(project, spec, algorithm, k, UNREACHABLE_RGAP, graphs=graphs, hook=hook)
        base = out / "skim_congested" / tag
        write_csv(results, base / "results.csv")
        write_csv(report, base / "report.csv")
        write_csv(captured["skims"], base / "skims.csv")
    print(f"skim_congested: {list(SKIM_CONGESTED_RUNS)}", flush=True)
    return {"runs": {k: list(v) for k, v in SKIM_CONGESTED_RUNS.items()}}


# ---------------------------------------------------------------------------
# Early-exit single paths (PathResults.compute_path(..., early_exit=True),
# AoN.pyx:194-347) on the car graph by free-flow time, from every centroid to
# the centroid 11 numbers on. reset() runs first so unscanned nodes skim to inf.
def export_early_exit(project, out: Path) -> dict:
    from aequilibrae.paths import PathResults

    graph = project.network.graphs["c"]
    graph.set_blocked_centroid_flows(False)
    graph.set_graph("free_flow_time")
    graph.set_skimming(["free_flow_time", "distance"])
    res = PathResults()
    res.prepare(graph)
    trees, paths = [], []
    centroids = [int(c) for c in graph.centroids]
    n = graph.num_nodes
    for origin in centroids:
        destination = centroids[(centroids.index(origin) + 11) % len(centroids)]
        res.reset()
        res.compute_path(origin, destination, early_exit=True)
        trees.append(
            pd.DataFrame(
                {
                    "origin": origin,
                    "destination": destination,
                    "node_index": np.arange(n),
                    "node_id": graph.all_nodes[:n],
                    "predecessor": res.predecessors[:n],
                    "connector": res.connectors[:n],
                    "reached_first": res.reached_first[:n],
                    "free_flow_time": res.skims[graph.all_nodes[:n], 0],
                    "distance": res.skims[graph.all_nodes[:n], 1],
                }
            )
        )
        paths.append(
            {
                "origin": origin,
                "destination": destination,
                "links": " ".join(str(int(x)) for x in res.path),
                "directions": " ".join(str(int(x)) for x in res.path_link_directions),
                "nodes": " ".join(str(int(x)) for x in res.path_nodes),
                "mileposts": ";".join(repr(float(x)) for x in res.milepost),
            }
        )
    base = out / "early_exit"
    write_csv(pd.concat(trees, ignore_index=True), base / "trees.csv")
    write_csv(pd.DataFrame(paths), base / "paths.csv")
    print(f"early_exit: {len(paths)} paths", flush=True)
    return {"pairs": len(paths)}


# ---------------------------------------------------------------------------
# Several demand cores in one traffic class (traffic_class.py:48, AoN.pyx
# network_loading with classes > 1): the three cores of demand_mc assigned as
# one class on the car graph, PCE 1.
MULTI_CORE_CLASS = [
    {"name": "all", "mode": "c", "matrix": "demand_mc", "core": ["car", "trucks", "motorcycle"], "pce": 1.0}
]
MULTI_CORE_STOPS = {"all-or-nothing": [1], "msa": [10], "frank-wolfe": [10], "cfw": [10], "bfw": [2, 3, 5, 20]}


def export_multi_core(project, out: Path) -> dict:
    base = out / "multi_core"
    for algorithm, ks in MULTI_CORE_STOPS.items():
        for k in ks:
            results, report, skims = run_assignment(project, MULTI_CORE_CLASS, algorithm, k, UNREACHABLE_RGAP)
            d = base / ("aon" if algorithm == "all-or-nothing" else algorithm)
            write_csv(results, d / f"iter_{k:04d}_results.csv")
            write_csv(skims, d / f"iter_{k:04d}_skims.csv")
            if algorithm != "all-or-nothing":
                write_csv(report, d / f"iter_{k:04d}_report.csv")
    print(f"multi_core: {MULTI_CORE_STOPS}", flush=True)
    return {"class": MULTI_CORE_CLASS, "stops": MULTI_CORE_STOPS}


EXTENSION_PARTS = [
    "astar",
    "vdf_other",
    "vdf_assignment",
    "select_link",
    "connectivity",
    "route_choice",
    "route_choice_sl",
    "sub_area",
    "exclude_links",
    "preload",
    "skim_congested",
    "early_exit",
    "multi_core",
    "transit",
]


def export_extensions(project, out: Path, parts: list[str]) -> dict:
    """The parts added after the first model run. The project's graphs must be built."""
    done = {}
    if "astar" in parts:
        from astar_fixtures import export_astar

        done["astar"] = export_astar(out / "astar")
    if "vdf_other" in parts:
        done["vdf_other"] = {"rows": export_vdf_other(out)}
    if "vdf_assignment" in parts:
        done["vdf_assignment"] = {
            "params": VDF_ASSIGNMENT_PARAMS,
            "algorithms": VDF_ASSIGNMENT_ALGORITHMS,
            "iteration_stops": VDF_ASSIGNMENT_STOPS,
            "summary": export_vdf_assignment(project, out),
        }
    if "select_link" in parts:
        done["select_link"] = {
            "single_class": SELECT_LINKS_SINGLE,
            "multi_class": SELECT_LINKS_MULTI,
            "variant": SELECT_LINKS_VARIANT,
            "summary": export_select_link(project, out),
        }
    if "connectivity" in parts:
        done["connectivity"] = export_connectivity(project, out)
    if "route_choice" in parts:
        done["route_choice"] = export_route_choice(project, out)
    if "route_choice_sl" in parts:
        done["route_choice_sl"] = export_route_choice_sl(project, out)
    if "sub_area" in parts:
        done["sub_area"] = export_sub_area(project, out)
    if "exclude_links" in parts:
        done["exclude_links"] = export_exclude_links(project, out)
    if "preload" in parts:
        done["preload"] = export_preload(project, out)
    if "skim_congested" in parts:
        done["skim_congested"] = export_skim_congested(project, out)
    if "early_exit" in parts:
        done["early_exit"] = export_early_exit(project, out)
    if "multi_core" in parts:
        done["multi_core"] = export_multi_core(project, out)
    if "transit" in parts:
        from transit_fixtures import export_transit

        done["transit"] = export_transit(out.parent / "coquimbo")
    return done


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--only", type=str, default=None, help="comma-separated parts: " + ", ".join(EXTENSION_PARTS))
    args = parser.parse_args()
    out: Path = args.out.resolve()
    only = None
    if args.only:
        only = [x.strip() for x in args.only.split(",") if x.strip()]
        unknown = [x for x in only if x not in EXTENSION_PARTS]
        if unknown:
            parser.error(f"unknown parts {unknown}; choose from {EXTENSION_PARTS}")
        if not (out / "manifest.json").exists():
            parser.error(f"--only needs an existing fixture folder with manifest.json; {out} has none")
    else:
        if out.exists():
            shutil.rmtree(out)
        out.mkdir(parents=True)

    from aequilibrae.utils.create_example import create_example

    work = Path(tempfile.mkdtemp(prefix="aeq_sf_")) / "sioux_falls"
    project = create_example(str(work), "sioux_falls")
    try:
        if only is not None:
            project.network.build_graphs()
            extensions = export_extensions(project, out, only)
        else:
            export_inputs(project, out)
            export_demand(project, out)

            project.network.build_graphs()
            for mode in ["c", "T", "M"]:
                graph = project.network.graphs[mode]
                graph.set_graph("free_flow_time")
                graph.set_skimming(["free_flow_time", "distance"])
                graph.set_blocked_centroid_flows(False)
                export_graph(graph, out, f"mode_{mode}")

            car = project.network.graphs["c"]
            export_path_trees(car, out, "free_flow_time")
            export_path_trees(car, out, "distance")
            export_skims(car, out, "free_flow_time", ["free_flow_time", "distance"])
            export_skims(car, out, "distance", ["distance", "free_flow_time"])
            export_vdf(out)

            summary = {
                "single_class": export_assignments(project, out, "single_class", SINGLE_CLASS),
                "multi_class": export_assignments(project, out, "multi_class", MULTI_CLASS),
            }
            variant_summary = export_variant(project, out)
            project.network.build_graphs()
            extensions = export_extensions(project, out, EXTENSION_PARTS)
    finally:
        project.close()
        shutil.rmtree(work.parent, ignore_errors=True)

    if only is not None:
        manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
        manifest.setdefault("extensions", {}).update(extensions)
        manifest.setdefault("extension_versions", {}).update(
            {p: version(p) for p in ["aequilibrae", "numpy", "scipy", "pandas"]}
        )
        (out / "manifest.json").write_text(json.dumps(manifest, indent=1), encoding="utf-8")
        print(f"wrote parts {only} to {out}")
        return

    manifest = {
        "tool": "aequilibrae",
        "versions": {p: version(p) for p in ["aequilibrae", "numpy", "scipy", "pandas"]},
        "python": sys.version.split()[0],
        "platform": platform.platform(),
        "machine": platform.machine(),
        "cores": 1,
        "vdf": {"function": "BPR", "alpha": "b", "beta": "power"},
        "time_field": "free_flow_time",
        "capacity_field": "capacity",
        "blocked_centroid_flows": False,
        "algorithms": ALGORITHMS,
        "iteration_stops": ITERATION_STOPS,
        "converged_rgap": CONVERGED_RGAP,
        "converged_max_iter": CONVERGED_MAX_ITER,
        "classes": {"single_class": SINGLE_CLASS, "multi_class": MULTI_CLASS},
        "summary": summary,
        "variant": {
            "description": "Sioux Falls with two-way (direction 0) and reversed (direction -1) links and two "
            "spur links for dead-end removal. Graph, trees, skims, and all-or-nothing use centroid blocking; "
            "MSA and BFW runs do not. See variant_network() and export_variant().",
            "iteration_stops": VARIANT_ITERATION_STOPS,
            "summary": variant_summary,
        },
        "extensions": extensions,
    }
    (out / "manifest.json").write_text(json.dumps(manifest, indent=1), encoding="utf-8")
    print(f"wrote fixtures to {out}")


if __name__ == "__main__":
    main()
