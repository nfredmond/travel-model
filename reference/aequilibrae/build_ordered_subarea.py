"""Independent ordered-subarea evidence, with actual pinned upstream routes.

reference/.venvs/aequilibrae/Scripts/python -B reference/aequilibrae/build_ordered_subarea.py

Writes only fixtures/ordered_subarea (or --out). Uses one upstream core. It
never calls SubAreaAnalysis or treats its known buggy output as a reference.
Geometry traces are explicit inputs to the native method. The separate oracle
clips each route segment with Shapely and merges positive-length interior
intervals along cumulative route distance, rather than pairing gateway sets.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
from importlib.metadata import version
from pathlib import Path

os.environ["OMP_NUM_THREADS"] = "1"
os.environ["OPENBLAS_NUM_THREADS"] = "1"

import numpy as np
import pandas as pd
from aequilibrae.paths import Graph, RouteChoice
from shapely.geometry import LineString, Point, Polygon

ROOT = Path(__file__).resolve().parents[2]
COORDS = {
    101: (-2, 0), 407: (0, 0), 809: (1, 0), 1201: (2, 0),
    1601: (3, 0), 2003: (5, 0), 2407: (-2, 2), 2801: (5, 2),
    3203: (8, 8), 3607: (9, 8),
}
LINKS = [
    (1, 101, 407, 0, 1.0), (2, 407, 809, 0, 1.1),
    (3, 809, 1201, 0, 1.2), (4, 1201, 1601, 0, 1.3),
    (5, 1601, 2003, 0, 1.4), (6, 101, 2407, 0, 2.1),
    (7, 2407, 2801, 0, 5.1), (8, 2801, 2003, 0, 2.2),
    (9, 101, 809, 0, 2.4), (10, 1201, 2003, 0, 2.8),
    (11, 809, 1201, 0, 3.1), (12, 101, 2003, 0, 6.4),
    (13, 2407, 407, 0, 2.6), (14, 3203, 3607, 0, 1.5),
]
POLYGON = Polygon([(0, -1), (3, -1), (3, 1), (0, 1)])


def geometry(link, a, b):
    if link == 11:
        # An interior-interior edge leaves and reenters the polygon.
        return LineString([COORDS[a], (1, -2), (2, -2), COORDS[b]])
    return LineString([COORDS[a], COORDS[b]])


def parts(geom):
    if geom.is_empty:
        return []
    if hasattr(geom, "geoms"):
        return [p for g in geom.geoms for p in parts(g)]
    return [geom]


def write(rows, path):
    pd.DataFrame(rows).to_csv(path, index=False, float_format="%.17g", lineterminator="\n")


def close(a, b):
    return abs(a - b) < 1e-10


def main():
    global POLYGON
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures/ordered_subarea")
    parser.add_argument("--case", choices=["all", "simple", "hole", "tangent"], default="all")
    args = parser.parse_args()
    if args.case == "all":
        for case in ["simple", "hole", "tangent"]:
            folder = args.out if case == "simple" else args.out / case
            subprocess.run([sys.executable, "-B", str(Path(__file__).resolve()),
                            "--case", case, "--out", str(folder)], check=True)
        return
    if args.case == "hole":
        POLYGON = Polygon(POLYGON.exterior.coords,
                          [[(.75, -.25), (1.25, -.25), (1.25, .25), (.75, .25)]])
    elif args.case == "tangent":
        POLYGON = Polygon([(0, -1), (3, -1), (3, 1), (2, 1), (1.5, 2), (1, 1), (0, 1)])
    assert version("aequilibrae") == "1.7.2"
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    network = pd.DataFrame(LINKS, columns=["link_id", "a_node", "b_node", "direction", "cost"])
    network["modes"] = "c"
    network.to_csv(out / "links.csv", index=False, float_format="%.17g")
    # Every node is a centroid, so neither implementation contracts edges.
    # Scrambled, noncontiguous IDs distinguish matrix positions from node IDs.
    centroids = [2003, 809, 101, 3607, 407, 2801, 1201, 3203, 2407, 1601]
    write([dict(node_id=n) for n in centroids], out / "centroids.csv")
    location = lambda n: ("I" if POLYGON.contains(Point(COORDS[n])) else
                          "B" if POLYGON.touches(Point(COORDS[n])) else "O")
    write([dict(node_id=n, location=location(n), x=xy[0], y=xy[1])
           for n, xy in COORDS.items()], out / "nodes.csv")
    write([dict(ring=i, coords=";".join(f"{x},{y}" for x, y in ring.coords))
           for i, ring in enumerate([POLYGON.exterior, *POLYGON.interiors])],
          out / "polygon.csv")
    directed = {}
    for link, a, b, _, _ in LINKS:
        line = geometry(link, a, b)
        for signed, tail, head, curve in [(link, a, b, line),
                (-link, b, a, LineString(list(line.coords)[::-1]))]:
            # Trace inputs come from boundary cuts and midpoint classification.
            cuts = sorted({0.0, curve.length, *[
                curve.project(p) for p in parts(curve.intersection(POLYGON.boundary))
                if p.geom_type == "Point"]})
            assert all(p.geom_type == "Point" for p in parts(curve.intersection(POLYGON.boundary)))
            sides = ["I" if POLYGON.contains(curve.interpolate((x + y) / 2)) else "O"
                     for x, y in zip(cuts, cuts[1:])]
            transitions = [cuts[i] for i in range(1, len(sides)) if sides[i-1] != sides[i]]
            collapsed = [s for i, s in enumerate(sides) if i == 0 or sides[i-1] != s]
            directed[signed] = dict(a=tail, b=head, curve=curve,
                                    transitions=transitions, sides=" ".join(collapsed))
    write([dict(signed_link=s, sides=t["sides"], coords=";".join(f"{x},{y}" for x, y in t["curve"].coords))
           for s, t in directed.items()], out / "traces.csv")

    graph = Graph()
    graph.network = network.copy()
    graph.prepare_graph(np.array(centroids, dtype=np.int64), remove_dead_ends=False)
    graph.set_graph("cost")
    graph.set_blocked_centroid_flows(False)
    demand = pd.DataFrame([
        {"origin id": o, "destination id": d, "demand": float(1 + i * 3 + j) / 4}
        for i, o in enumerate(centroids) for j, d in enumerate(centroids)
    ]).set_index(["origin id", "destination id"])
    rc = RouteChoice(graph)
    rc.set_choice_set_generation("bfsle", max_depth=2)
    rc.set_cores(1)
    rc.add_demand(demand)
    rc.prepare()
    rc.execute(perform_assignment=True)
    routes = rc.get_results().copy()
    ods = rc.demand.df.reset_index()
    write([dict(origin=int(r["origin id"]), destination=int(r["destination id"]), demand=r["demand"])
           for _, r in ods.iterrows()], out / "ods.csv")
    od_key = {(int(r["origin id"]), int(r["destination id"])): (i, float(r["demand"]))
              for i, r in ods.iterrows()}
    route_rows, visit_rows, counters = [], [], {}
    for _, row in routes.iterrows():
        o, d = int(row["origin id"]), int(row["destination id"])
        oi, q = od_key[o, d]
        ri = counters.get((o, d), 0)
        counters[o, d] = ri + 1
        signed_links = [int(s) for s in row["route set"]]
        route_rows.append(dict(od_index=oi, route_index=ri, origin=o, destination=d,
                               links=" ".join(map(str, signed_links)), cost=row["cost"],
                               mask=int(row["mask"]), path_overlap=row["path overlap"],
                               probability=row["probability"]))
        # Independent oracle: clip each *geometric segment* against the polygon,
        # project positive-length intersections onto cumulative route distance,
        # then merge touching intervals. No side-state machine or gateway pairs.
        intervals, offset, edge_ranges = [], 0.0, []
        for signed in signed_links:
            t = directed[signed]
            curve = t["curve"]
            edge_ranges.append((offset, offset + curve.length, signed, t))
            local = offset
            for a, b in zip(curve.coords, list(curve.coords)[1:]):
                segment = LineString([a, b])
                for clipped in parts(segment.intersection(POLYGON)):
                    if clipped.geom_type != "LineString" or clipped.length == 0:
                        continue
                    # A boundary-only interval has no strict-interior length.
                    if not POLYGON.contains(clipped.interpolate(0.5, normalized=True)):
                        continue
                    u, v = sorted([segment.project(Point(clipped.coords[0])),
                                   segment.project(Point(clipped.coords[-1]))])
                    intervals.append((local + u, local + v))
                local += segment.length
            offset += curve.length
        merged = []
        for lo, hi in sorted(intervals):
            if merged and close(merged[-1][1], lo):
                merged[-1] = (merged[-1][0], hi)
            else:
                merged.append((lo, hi))

        def endpoint(distance, origin):
            if close(distance, 0):
                return f"n:{o}"
            if close(distance, offset):
                return f"n:{d}"
            for lo, hi, signed, t in edge_ranges:
                for at, node in [(lo, t["a"]), (hi, t["b"])]:
                    if close(at, distance) and location(node) == "B":
                        return f"b:{node}"
                for crossing, at in enumerate(t["transitions"]):
                    if close(lo + at, distance):
                        return f"e:{signed}:{crossing}"
            raise AssertionError((distance, edge_ranges, origin))

        if float(row["probability"]) > 0:
            for vi, (lo, hi) in enumerate(merged):
                a, b = endpoint(lo, True), endpoint(hi, False)
                flow = ("Interior" if a.startswith("n:") and b.startswith("n:") else
                        "Exited" if a.startswith("n:") else
                        "Entered" if b.startswith("n:") else "Through")
                visit_rows.append(dict(od_index=oi, route_index=ri, visit_index=vi,
                                       origin=a, destination=b, flow=flow,
                                       demand=q * float(row["probability"])))
    for (o, d), (oi, q) in od_key.items():
        if o == d and location(o) == "I":
            visit_rows.append(dict(od_index=oi, route_index=-1, visit_index=0,
                                   origin=f"n:{o}", destination=f"n:{d}", flow="Interior", demand=q))
    write(route_rows, out / "routes.csv")
    write(visit_rows, out / "visits.csv")
    sources = [ROOT / "reference/upstream/aequilibrae/aequilibrae/paths" / p
               for p in ["route_choice.py", "cython/route_choice_set_results.pyx", "sub_area.py"]]
    manifest = dict(source="AequilibraE 1.7.2", intended_source_commit="2fe3537715f9e5ae191112a98915cec620c707a5",
                    source_sha256={str(p.relative_to(ROOT)): hashlib.sha256(p.read_bytes()).hexdigest() for p in sources},
                    packages={p: version(p) for p in ["aequilibrae", "numpy", "pandas", "shapely"]},
                    cores=1, algorithm="bfsle", max_depth=2, block_centroid_flows=False,
                    ods=len(od_key), routes=len(route_rows), visits=len(visit_rows), demand_units="vehicle trips",
                    polygon_case=args.case,
                    extraction_reference="Independent Shapely geometric clipping, not legacy SubAreaAnalysis",
                    limitations="Native constructor rejects boundary overlaps and unresolved geometry; no county run",
                    builder_sha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                    fixture_sha256={p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                                    for p in sorted(out.glob("*.csv"))})
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    main()
