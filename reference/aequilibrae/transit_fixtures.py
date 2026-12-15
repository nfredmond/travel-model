"""Coquimbo transit fixtures: AequilibraE 1.7.2's transit graph builder and
optimal-strategies (Spiess and Florian) assignment.

Called by `build_fixtures.py --only transit`, which writes to the folder
`coquimbo` beside the Sioux Falls fixture folder. Everything runs on one core.
Floats are written with 17 significant digits so they round-trip exactly.

Two projects are used. `base` is AequilibraE's own Coquimbo example as
shipped (`create_example(path, "coquimbo")`: 133 zones, one route in two
directions, 78 stops, 1,007 trips). `stations` is a copy edited here to reach
rules the base data never touches: stops grouped into parent stations
(walking edges and transfers between stops), a loop line that visits a stop
twice and shares stops with other lines (transfers within a stop, with
duplicate rows), a line with one trip (the single-trip headway rule), and a
line whose trips repeat a time and run out of trip ID order (zero and
negative headways), and a line that reaches the headway loop's
`pattern_id = row.seq` rule in a short window. See `make_stations_variant`.

The kernel cases on synthetic networks (`sf_paper`, `bell`) reproduce the
networks of AequilibraE's own tests (`tests/aeq/paths/test_hyperpath.py`,
MIT license, Bell's network construction by François Pacull).
"""

from __future__ import annotations

import json
import shutil
import sqlite3
import tempfile
from pathlib import Path

import numpy as np
import pandas as pd

FLOAT = "%.17g"

PREDEFINED_SKIMS = [
    "trav_time",
    "boardings",
    "alightings",
    "inner_transfers",
    "outer_transfers",
    "transfers",
    "on_board_trav_time",
    "dwelling_time",
    "egress_trav_time",
    "access_trav_time",
    "walking_trav_time",
    "transfer_time",
    "in_vehicle_trav_time",
    "waiting_time",
    "freq",
]

AM_PERIOD = (2, 25200, 32400, "am peak, 07:00 to 09:00")
# A window in which line S keeps only its first stop and line Q, next in
# pattern order, starts at the same stop index: upstream's headway loop
# then does not restart its trip index (`pattern_id = row.seq`).
QUIRK_PERIOD = (3, 29900, 30250, "headway loop check")

# name: (project variant, period id, time margin, builder keywords, demand, skims, strategy runs)
GRAPH_CASES = {
    "base_docs": (
        "base",
        1,
        0,
        dict(
            with_outer_stop_transfers=False,
            with_walking_edges=False,
            blocking_centroid_flows=False,
            connector_method="overlapping_regions",
        ),
        "ones",
        True,
        True,
    ),
    "base_default": ("base", 1, 0, dict(), "pattern", True, True),
    "base_bounded": (
        "base",
        1,
        0,
        dict(blocking_centroid_flows=False, connector_method="overlapping_regions", distance_upper_bound=1500.0),
        "ones",
        False,
        False,
    ),
    "stations_full": (
        "stations",
        1,
        0,
        dict(
            with_inner_stop_transfers=True,
            with_outer_stop_transfers=True,
            with_walking_edges=True,
            blocking_centroid_flows=True,
            connector_method="overlapping_regions",
        ),
        "pattern",
        True,
        True,
    ),
    "stations_seq_quirk": (
        "stations",
        QUIRK_PERIOD[0],
        0,
        dict(blocking_centroid_flows=False, connector_method="overlapping_regions"),
        "ones",
        False,
        False,
    ),
    "stations_am": (
        "stations",
        AM_PERIOD[0],
        600,
        dict(
            with_inner_stop_transfers=True,
            with_outer_stop_transfers=False,
            with_walking_edges=True,
            blocking_centroid_flows=False,
            connector_method="nearest_neighbour",
        ),
        "ones",
        True,
        False,
    ),
}

# Builder settings upstream fails on; the error is recorded, not a graph.
FAILING_CASES = {
    "base_max_connectors": ("base", 1, 0, dict(blocking_centroid_flows=False, max_connectors_per_zone=2)),
}


def write_csv(df: pd.DataFrame, path: Path, index: bool = False) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    df.to_csv(path, index=index, float_format=FLOAT, lineterminator="\n")


def point_xy(wkb) -> tuple[float, float]:
    import shapely

    if wkb is None:
        return (np.nan, np.nan)
    p = shapely.from_wkb(wkb)
    return (p.x, p.y)


# ---------------------------------------------------------------- inputs


def export_pt_tables(project, out: Path) -> None:
    """The public transport tables the builder reads, in rowid order."""
    with project.transit_connection as conn:
        stops = pd.read_sql(
            "SELECT CAST(stop_id AS TEXT) stop_id, CAST(parent_station AS TEXT) parent_station, "
            "ST_AsBinary(geometry) AS geometry FROM stops ORDER BY rowid",
            conn,
        )
        routes = pd.read_sql(
            "SELECT pattern_id, CAST(shortname AS TEXT) shortname FROM routes ORDER BY rowid", conn
        )
        route_links = pd.read_sql(
            "SELECT pattern_id, transit_link, seq, CAST(from_stop AS TEXT) from_stop, "
            "CAST(to_stop AS TEXT) to_stop FROM route_links ORDER BY rowid",
            conn,
        )
        trips = pd.read_sql("SELECT trip_id, pattern_id FROM trips ORDER BY rowid", conn)
        schedule = pd.read_sql(
            "SELECT trip_id, seq, arrival, departure FROM trips_schedule ORDER BY rowid", conn
        )
        # The builder's own stop query has no ORDER BY; SQLite scans the table.
        plain = pd.read_sql("SELECT CAST(stop_id AS TEXT) stop_id, ST_AsBinary(geometry) AS g FROM stops", conn)
    assert plain.stop_id.tolist() == stops.stop_id.tolist(), "stop query order is not rowid order"
    xy = [point_xy(g) for g in stops.geometry]
    stops = stops.drop(columns="geometry").assign(lon=[p[0] for p in xy], lat=[p[1] for p in xy])
    stops["parent_station"] = stops["parent_station"].fillna("")
    routes["shortname"] = routes["shortname"].fillna("")
    write_csv(stops, out / "stops.csv")
    write_csv(routes, out / "routes.csv")
    write_csv(route_links, out / "route_links.csv")
    write_csv(trips, out / "trips.csv")
    write_csv(schedule, out / "trips_schedule.csv")
    with project.db_connection as conn:
        periods = pd.read_sql("SELECT period_id, period_start, period_end FROM periods ORDER BY period_id", conn)
    write_csv(periods, out / "periods.csv")


def export_zones(project, out: Path) -> None:
    """Zone polygons as coordinate rows, in the order `zoning.all_zones()` gives them."""
    rows = []
    for zone in project.zoning.all_zones().values():
        geom = zone.geometry
        polys = list(geom.geoms) if geom.geom_type == "MultiPolygon" else [geom]
        for p, poly in enumerate(polys):
            rings = [poly.exterior] + list(poly.interiors)
            for r, ring in enumerate(rings):
                for v, (x, y) in enumerate(ring.coords):
                    rows.append((zone.zone_id, p, r, v, x, y))
    df = pd.DataFrame(rows, columns=["zone_id", "polygon", "ring", "vertex", "lon", "lat"])
    write_csv(df, out / "zones.csv")


# ---------------------------------------------------------------- variant


def make_stations_variant(project) -> dict:
    """Edit a copy of the Coquimbo project. Returns a description of the edits."""
    with project.transit_connection as conn:
        stops = pd.read_sql(
            "SELECT CAST(stop_id AS TEXT) stop_id, ST_X(geometry) x, ST_Y(geometry) y FROM stops ORDER BY rowid",
            conn,
        )
        links = pd.read_sql(
            "SELECT pattern_id, seq, CAST(from_stop AS TEXT) a, CAST(to_stop AS TEXT) b FROM route_links "
            "ORDER BY pattern_id, seq",
            conn,
        )
        patterns = sorted(links.pattern_id.unique().tolist())
        seq_a = links[links.pattern_id == patterns[0]]
        seq_b = links[links.pattern_id == patterns[1]]
        stops_a = seq_a.a.tolist() + [seq_a.b.tolist()[-1]]
        stops_b = seq_b.a.tolist() + [seq_b.b.tolist()[-1]]
        xy = stops.set_index("stop_id")

        # Parent stations: each stop of direction A with the nearest stop of
        # direction B when that is within 80 m (equirectangular estimate).
        k = 0
        stations = {}
        used_b = set()
        for s in stops_a:
            lat0 = np.radians(xy.loc[s, "y"])
            dx = (xy.loc[stops_b, "x"].to_numpy() - xy.loc[s, "x"]) * np.cos(lat0) * 111320.0
            dy = (xy.loc[stops_b, "y"].to_numpy() - xy.loc[s, "y"]) * 110540.0
            d = np.hypot(dx, dy)
            j = int(np.argmin(d))
            if d[j] <= 80.0 and stops_b[j] not in used_b:
                used_b.add(stops_b[j])
                k += 1
                stations[f"ST{k:02d}"] = [s, stops_b[j]]
        # One station of three stops.
        first = next(iter(stations))
        third = [s for s in stops_a if all(s not in v for v in stations.values())][0]
        stations[first].append(third)
        for name, members in stations.items():
            for s in members:
                conn.execute("UPDATE stops SET parent_station = ? WHERE stop_id = ?", (name, s))

        route_id, agency_id = conn.execute("SELECT route_id, agency_id FROM routes LIMIT 1").fetchone()
        next_link = conn.execute("SELECT MAX(transit_link) FROM route_links").fetchone()[0] + 1
        next_trip = conn.execute("SELECT MAX(trip_id) FROM trips").fetchone()[0] + 1

        def add_pattern(pattern_id, shortname, stop_list, trips):
            nonlocal next_link
            conn.execute(
                "INSERT INTO routes (pattern_id, route_id, route, agency_id, shortname, longname, route_type) "
                "VALUES (?, ?, ?, ?, ?, ?, 3)",
                (pattern_id, route_id, shortname, agency_id, shortname, f"fixture line {shortname}"),
            )
            for seq, (a, b) in enumerate(zip(stop_list[:-1], stop_list[1:])):
                conn.execute(
                    "INSERT INTO route_links (transit_link, pattern_id, seq, from_stop, to_stop, distance, geometry) "
                    "VALUES (?, ?, ?, ?, ?, 0, MakeLine(MakePoint(?, ?, 4326), MakePoint(?, ?, 4326)))",
                    (
                        next_link,
                        pattern_id,
                        seq,
                        int(a),
                        int(b),
                        float(xy.loc[a, "x"]),
                        float(xy.loc[a, "y"]),
                        float(xy.loc[b, "x"]),
                        float(xy.loc[b, "y"]),
                    ),
                )
                next_link += 1
            for trip_id, start, step in trips:
                conn.execute(
                    "INSERT INTO trips (trip_id, trip, dir, pattern_id) VALUES (?, ?, 0, ?)",
                    (trip_id, f"{shortname}{trip_id}", pattern_id),
                )
                for seq in range(len(stop_list)):
                    t = start + seq * step
                    conn.execute(
                        "INSERT INTO trips_schedule (trip_id, seq, arrival, departure) VALUES (?, ?, ?, ?)",
                        (trip_id, seq, t, t),
                    )

        loop_stops = [stops_a[3], stops_a[4], stops_b[10], stops_a[3], stops_a[5]]
        t = next_trip
        add_pattern(10001005000, "L", loop_stops, [(t, 25200, 120), (t + 1, 26100, 120), (t + 2, 27000, 130)])
        add_pattern(10001007000, "S", [stops_b[2], stops_a[6]], [(t + 3, 30000, 300)])
        add_pattern(10001008000, "Q", [stops_b[3], stops_a[7]], [(t + 7, 30000, 400), (t + 8, 30120, 400)])
        add_pattern(
            10001009000,
            "Z",
            [stops_a[8], stops_b[5], stops_a[9]],
            [(t + 4, 33000, 200), (t + 5, 32000, 200), (t + 6, 32000, 200)],
        )
    for period in (AM_PERIOD, QUIRK_PERIOD):
        project.network.periods.new_period(*period).save()
    return {
        "stations": stations,
        "loop_line": loop_stops,
        "single_trip_line": [stops_b[2], stops_a[6]],
        "headway_loop_line": [stops_b[3], stops_a[7]],
        "zero_and_negative_headway_line": [stops_a[8], stops_b[5], stops_a[9]],
    }


# ---------------------------------------------------------------- graphs


def export_builder(graph, out: Path) -> None:
    seg = graph._TransitGraphBuilder__line_segments.copy()
    write_csv(seg[["pattern_id", "seq", "from_stop", "to_stop", "line_id", "trav_time", "headway", "freq"]], out / "line_segments.csv")
    v = graph.vertices.copy()
    xy = [point_xy(g) for g in v.geometry]
    v = v.drop(columns="geometry").assign(lon=[p[0] for p in xy], lat=[p[1] for p in xy])
    write_csv(v, out / "vertices.csv")
    write_csv(graph.edges, out / "edges.csv")
    write_csv(graph.od_node_mapping, out / "od_node_mapping.csv")


def export_prepared(tg, out: Path) -> None:
    g = tg.graph
    cols = ["link_id", "a_node", "b_node", "direction", "id", "__supernet_id__", "trav_time", "freq"]
    write_csv(g[cols], out / "prepared_graph.csv")
    arrays = {
        "num_nodes": int(tg.num_nodes),
        "num_links": int(tg.num_links),
        "num_zones": int(tg.num_zones),
        "centroids": tg.centroids.tolist(),
        "all_nodes": tg.all_nodes.tolist(),
        "nodes_to_indices": tg.nodes_to_indices.tolist(),
    }
    (out / "prepared_arrays.json").write_text(json.dumps(arrays, indent=1), encoding="utf-8")


def demand_matrix(kind: str, n: int) -> np.ndarray:
    if kind == "ones":
        return np.full((n, n), 1.0)
    i = np.arange(n).reshape(-1, 1)
    j = np.arange(n).reshape(1, -1)
    m = ((i * 7 + j * 13) % 11) * 0.37
    m[i == j] = 0.0
    return m


def run_assignment(tg, demand: np.ndarray, skims: bool):
    from aequilibrae.matrix import AequilibraeMatrix
    from aequilibrae.paths import TransitAssignment, TransitClass

    n = len(tg.centroids)
    mat = AequilibraeMatrix()
    mat.create_empty(zones=n, matrix_names=["pt"], memory_only=True)
    mat.index = tg.centroids[:]
    mat.matrices[:, :, 0] = demand
    mat.computational_view()
    cls = TransitClass(name="pt", graph=tg, matrix=mat)
    assig = TransitAssignment()
    assig.add_class(cls)
    assig.set_time_field("trav_time")
    assig.set_frequency_field("freq")
    if skims:
        assig.set_skimming_fields(PREDEFINED_SKIMS)
    assig.set_cores(1)
    assig.set_algorithm("os")
    cls.set_demand_matrix_core("pt")
    assig.execute()
    res = assig.results()
    volumes = pd.DataFrame({"link_id": res.index.to_numpy(), "volume": res["pt_volume"].to_numpy()})
    skim_df = None
    if skims:
        sk = assig.get_skim_results()["pt"]
        idx = np.asarray(sk.index)
        frames = {"origin": np.repeat(idx, n), "destination": np.tile(idx, n)}
        for name in sk.names:
            frames[name] = np.asarray(sk.matrix[name], dtype=np.float64).reshape(-1)
        skim_df = pd.DataFrame(frames)
    mat.close()
    return volumes, skim_df


def hyperpath_for(tg):
    """The kernel object exactly as OptimalStrategies builds it (`optimal_strategies.py:43-68`)."""
    from aequilibrae.paths.cython.public_transport import HyperpathGenerating

    m = tg.od_node_mapping.copy()
    m["idx"] = m.index
    m = m.set_index("taz_id")
    o_key, d_key = ("node_id", "node_id") if len(tg.od_node_mapping.columns) == 2 else ("o_node_id", "d_node_id")
    hp = HyperpathGenerating(
        tg.graph,
        head="a_node",
        tail="b_node",
        trav_time="trav_time",
        freq="freq",
        skim_cols=None,
        o_vert_ids=m[o_key].to_numpy(),
        d_vert_ids=m[d_key].to_numpy(),
        nodes_to_indices=tg.nodes_to_indices,
    )
    return hp, m[o_key].to_numpy(), m[d_key].to_numpy(), m.index.to_numpy()


def export_strategies(tg, out: Path) -> dict:
    """Per destination: edges with flow when every origin sends one trip, and the labels of a single-pair run."""
    hp, o_nodes, d_nodes, tazs = hyperpath_for(tg)
    flows = []
    labels = []
    for d_node, taz in zip(d_nodes, tazs):
        hp.assign(
            o_nodes.astype(np.uint32),
            np.full(len(o_nodes), d_node, dtype=np.uint32),
            np.full(len(o_nodes), 1.0),
            threads=1,
        )
        vol = hp._edges["volume"].to_numpy()
        rows = np.nonzero(vol > 0.0)[0]
        flows.append(pd.DataFrame({"destination": taz, "edge": rows, "volume": vol[rows]}))
        # One demand entry: upstream then returns the label vector (`hyperpath.pyx:356-358`).
        origin = o_nodes[0] if o_nodes[0] != d_node else o_nodes[1]
        hp.assign(np.array([origin], dtype=np.uint32), np.array([d_node], dtype=np.uint32), np.array([1.0]), threads=1)
        labels.append(pd.DataFrame({"destination": taz, "vertex": np.arange(len(hp.u_i_vec)), "u": hp.u_i_vec.copy()}))
    write_csv(pd.concat(flows), out / "strategy_flows.csv")
    write_csv(pd.concat(labels), out / "labels.csv")
    return {"destinations": len(d_nodes)}


def build_case(project, period_id: int, margin: int, kwargs: dict):
    from aequilibrae.transit import Transit

    data = Transit(project)
    return data.create_graph(period_id=period_id, time_margin=margin, num_threads=1, **kwargs)


def export_graph_cases(projects: dict, out: Path) -> dict:
    summary = {}
    for name, (variant, period_id, margin, kwargs, demand_kind, skims, strategy) in GRAPH_CASES.items():
        folder = out / "cases" / name
        graph = build_case(projects[variant], period_id, margin, kwargs)
        export_builder(graph, folder)
        tg = graph.to_transit_graph()
        export_prepared(tg, folder)
        demand = demand_matrix(demand_kind, len(tg.centroids))
        volumes, skim_df = run_assignment(tg, demand, skims)
        write_csv(volumes, folder / "volumes.csv")
        if skim_df is not None:
            write_csv(skim_df, folder / "skims.csv")
        info = {
            "project": variant,
            "period_id": period_id,
            "time_margin": margin,
            "start": int(graph.start),
            "end": int(graph.end),
            "builder": {k: (v if not isinstance(v, float) or np.isfinite(v) else "inf") for k, v in kwargs.items()},
            "demand": demand_kind,
            "skims": PREDEFINED_SKIMS if skims else [],
            "vertices": int(len(graph.vertices)),
            "edges": int(len(graph.edges)),
            "edge_types": graph.edges.link_type.value_counts().to_dict(),
            "total_volume": float(volumes.volume.sum()),
        }
        if strategy:
            info["strategy"] = export_strategies(tg, folder)
        (folder / "case.json").write_text(json.dumps(info, indent=1), encoding="utf-8")
        summary[name] = info
    for name, (variant, period_id, margin, kwargs) in FAILING_CASES.items():
        try:
            graph = build_case(projects[variant], period_id, margin, kwargs)
            graph.to_transit_graph()
            summary[name] = {"error": None, "note": "upstream did not fail"}
        except Exception as e:  # noqa: BLE001 - the failure itself is the fixture
            summary[name] = {"error": type(e).__name__, "message": str(e)[:400], "builder": kwargs}
    return summary


# ---------------------------------------------------------------- kernel


def sf_paper_network(dwell_time=1.0e-6, board_alight_ratio=0.5):
    """`create_SF_network` from AequilibraE's `tests/aeq/paths/test_hyperpath.py` (MIT)."""
    import importlib.util
    import sys

    here = Path(__file__).resolve().parents[1] / "upstream" / "aequilibrae" / "tests" / "aeq" / "paths" / "test_hyperpath.py"
    spec = importlib.util.spec_from_file_location("aeq_test_hyperpath", here)
    mod = importlib.util.module_from_spec(spec)
    sys.modules.setdefault("pytest", __import__("types").SimpleNamespace(fixture=lambda *a, **k: (lambda f: f), mark=__import__("types").SimpleNamespace(parametrize=lambda *a, **k: (lambda f: f))))
    spec.loader.exec_module(mod)
    return mod


def export_kernel(out: Path) -> dict:
    from aequilibrae.paths.cython.public_transport import HyperpathGenerating

    mod = sf_paper_network()
    summary = {}

    # Spiess and Florian's paper network, as in test_SF_run_01 and test_SF_skimming_01.
    for case, dwell in [("sf_paper", 1.0e-6), ("sf_paper_dwell10", 10.0)]:
        edges, demand = mod.create_SF_network(dwell_time=dwell)
        centroids = np.array([0, 12])
        all_nodes = np.unique(np.hstack((edges["head"].values, edges["tail"].values)))
        n2i = np.full(all_nodes.max() + 1, -1, dtype="int64")
        n2i[all_nodes] = np.arange(len(all_nodes))
        folder = out / "kernel" / case
        write_csv(edges.drop(columns=["volume_ref"]), folder / "edges.csv")
        hp = HyperpathGenerating(edges, o_vert_ids=centroids, d_vert_ids=centroids, nodes_to_indices=n2i)
        hp.run(origin=0, destination=12, volume=1.0)
        write_csv(pd.DataFrame({"volume": hp._edges["volume"].to_numpy()}), folder / "volumes.csv")
        write_csv(pd.DataFrame({"u": hp.u_i_vec}), folder / "labels.csv")
        skim_cols = ["boardings", "alightings", "transfers", "waiting_time", "in_vehicle_trav_time"]
        hp = HyperpathGenerating(
            edges, skim_cols=skim_cols, o_vert_ids=centroids, d_vert_ids=centroids, nodes_to_indices=n2i
        )
        hp.assign(
            demand["origin_vertex_id"].values.astype(np.uint32),
            demand["destination_vertex_id"].values.astype(np.uint32),
            demand["demand"].values.astype(np.float64),
            threads=1,
        )
        sk = hp.skim_matrix
        frames = {"origin": np.repeat(centroids, 2), "destination": np.tile(centroids, 2)}
        for name in sk.names:
            frames[name] = np.asarray(sk.matrix[name], dtype=np.float64).reshape(-1)
        write_csv(pd.DataFrame(frames), folder / "skims.csv")
        write_csv(pd.DataFrame({"volume": hp._edges["volume"].to_numpy()}), folder / "skim_run_volumes.csv")
        summary[case] = {"dwell_time": dwell, "skims": list(sk.names)}

    # Bell's grid network, as in test_bell_assign_parallel_agreement, plus all-pairs skims.
    for case, n, alpha, seed in [("bell_10", 10, 10.0, 124), ("bell_20", 20, 1.0, 7)]:
        vertices = mod.create_vertices(n)
        edges = mod.create_edges(n, seed=seed)
        delay_base = edges.delay_base.to_numpy(copy=True)
        zero = np.where(delay_base == 0.0)
        delay_base[zero] = 1.0
        edges["delay_base"] = delay_base
        freq_base = 1.0 / delay_base
        freq_base[zero] = np.inf
        edges["freq"] = freq_base / alpha
        nodes = vertices.index.to_numpy()
        n2i = np.full(nodes.max() + 1, -1, dtype="int64")
        n2i[nodes] = np.arange(len(nodes))
        orig = nodes[:10]
        dest = np.flip(nodes[-10:])
        dem = np.arange(1, 11, dtype=np.float64) * 0.75
        folder = out / "kernel" / case
        write_csv(edges, folder / "edges.csv")
        write_csv(pd.DataFrame({"origin": orig, "destination": dest, "demand": dem}), folder / "demand.csv")
        hp = HyperpathGenerating(
            edges,
            skim_cols=["trav_time", "delay_base"],
            o_vert_ids=nodes,
            d_vert_ids=nodes,
            nodes_to_indices=n2i,
        )
        hp.assign(orig.astype(np.uint32), dest.astype(np.uint32), dem, threads=1)
        write_csv(pd.DataFrame({"volume": hp._edges["volume"].to_numpy()}), folder / "volumes.csv")
        sk = hp.skim_matrix
        frames = {"origin": np.repeat(nodes, len(nodes)), "destination": np.tile(nodes, len(nodes))}
        for name in sk.names:
            frames[name] = np.asarray(sk.matrix[name], dtype=np.float64).reshape(-1)
        write_csv(pd.DataFrame(frames), folder / "skims.csv")
        summary[case] = {"n": n, "alpha": alpha, "seed": seed, "skims": list(sk.names)}
    return summary


# ---------------------------------------------------------------- entry


def export_transit(out: Path) -> dict:
    """Build every Coquimbo transit fixture into `out` (wiped first)."""
    from aequilibrae.utils.create_example import create_example

    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    work = Path(tempfile.mkdtemp(prefix="aeq_cq_"))
    projects = {}
    try:
        projects["base"] = create_example(str(work / "base"), "coquimbo")
        projects["stations"] = create_example(str(work / "stations"), "coquimbo")
        edits = make_stations_variant(projects["stations"])
        for name, project in projects.items():
            export_pt_tables(project, out / "inputs" / name)
            export_zones(project, out / "inputs" / name)
        cases = export_graph_cases(projects, out)
        kernel = export_kernel(out)
    finally:
        for project in projects.values():
            project.close()
        shutil.rmtree(work, ignore_errors=True)
    from importlib.metadata import version

    manifest = {
        "tool": "aequilibrae",
        "example": "coquimbo",
        "versions": {p: version(p) for p in ["aequilibrae", "numpy", "scipy", "pandas", "shapely", "pyproj"]},
        "sqlite": sqlite3.sqlite_version,
        "cores": 1,
        "stations_variant": edits,
        "cases": cases,
        "kernel": kernel,
    }
    (out / "manifest.json").write_text(json.dumps(manifest, indent=1, default=str), encoding="utf-8")
    return {"folder": str(out), "cases": sorted(cases), "kernel": sorted(kernel)}
