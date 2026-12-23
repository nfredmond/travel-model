"""Could a trip to or from a station use this interior movement at the saved costs?

Only positive final-iteration external OD pairs are tested. A station can have
separate inbound and outbound road connections. Condition on each legal pair
of connections, so the two alternatives share identical station access costs.
If the road fails even this test, no least-time path for the pair can use it.
Passing the test cannot establish actual route choice or link flow.
"""
import argparse
import json
import math
from collections import defaultdict
from pathlib import Path

from audit_region import PERIODS, check_manifest, equal, read_json, require, rows
from audit_route_access import cost, finish, network, shortest


def station_ports(stations, crossings, roads):
    """Use the recorded outer node and legal direction, never the closest point."""
    checks = {int(g["station_id"]): g for g in crossings}
    require(len(checks) == len(crossings) == len(stations) > 0, "Missing or duplicate station")
    links = {int(r["link_id"]): r for r in roads}
    require(len(links) == len(roads), "Duplicate link ID")
    blocked, ports = set(), {}
    for s in stations:
        sid = int(s["station_id"])
        gate = checks.get(sid)
        require(sid not in ports and gate and gate["directionally_connected"] == "true",
                f"Station {sid} lacks a verified directional connection")
        require(gate["crossing_links"].split() == s["crossing_links"].split(),
                f"Conflicting crossing links for station {sid}")
        outer = set(map(int, s["nodes"].split()))
        found, starts, ends = set(), set(), set()
        for key in map(int, s["crossing_links"].split()):
            require(key not in blocked and key in links, f"Repeated or absent crossing {key}")
            blocked.add(key)
            r = links[key]
            a, b = int(r["a_node"]), int(r["b_node"])
            require((a in outer) != (b in outer) and r["two_way"] in ("true", "false"),
                    f"Ambiguous crossing endpoints or direction on {key}")
            found.add(a if a in outer else b)
            directions = [(a, b)] if r["two_way"] == "false" else [(a, b), (b, a)]
            for u, v in directions:
                if u in outer:
                    starts.add(v)
                else:
                    ends.add(u)
        require(outer == found and starts and ends, f"Incomplete crossing at station {sid}")
        # A trip from an outside station arrives at an inner node. A trip
        # to a station leaves from one. Do not let a route through the region
        # enter the road buffer by way of any other verified crossing.
        ports[sid] = (sorted(starts), sorted(ends))
    return ports, blocked


def positive_pairs(records, zones, stations):
    pairs = {p: set() for p in ("free_flow", *PERIODS)}
    endpoints = zones | stations
    for r in records:
        o, d = int(r["origin"]), int(r["destination"])
        require(o != d and o in endpoints and d in endpoints
                and (o in stations or d in stations), f"Bad external endpoints {o}, {d}")
        total = 0.
        for period in PERIODS:
            volume = float(r[f"trips_{period}"])
            require(math.isfinite(volume) and volume >= 0, f"Bad external demand {o}, {d}")
            total += volume
            if volume > 0:
                pairs[period].add((o, d))
                pairs["free_flow"].add((o, d))
        equal(float(r["daily"]), total, f"Sum of external periods {o}, {d}")
    return pairs


def station_exposure(graph, access, ports, movement, pairs):
    """Check all possible crossings, counting any tie just once per positive OD."""
    a, b, minutes = movement
    require((b, minutes) in graph.get(a, ()), "Movement absent from graph")
    tail = shortest(graph, [(0., b)])
    result = {k: dict(positive_pairs=0, possible_fastest_pairs_including_ties=0, closest=None)
              for k in ("from_station", "to_station", "between_stations")}
    destinations = defaultdict(list)
    for o, d in sorted(pairs):
        destinations[o].append(d)

    def connectors(site, end):
        # All car connectors of one internal zone compete at their actual costs.
        if site in access:
            return [access[site]]
        return [[(0., node)] for node in ports[site][end]]

    for origin, targets in destinations.items():
        feasible, extra = set(), {}
        for entrance in connectors(origin, 0):
            direct = shortest(graph, entrance)
            via = direct.get(a, math.inf) + minutes
            for d in targets:
                for exit_leg in connectors(d, 1):
                    best = finish(direct, exit_leg)
                    if not math.isfinite(best):
                        continue
                    feasible.add(d)
                    forced = via + finish(tail, exit_leg)
                    if not math.isfinite(forced):
                        continue
                    tied = math.isclose(best, forced, rel_tol=1e-12, abs_tol=1e-10)
                    require(tied or forced > best, "Forced path shorter than ordinary path")
                    extra[d] = min(extra.get(d, math.inf), 0. if tied else forced - best)
        for d in targets:
            require(d in feasible, f"No legal station path for positive demand from {origin} to {d}")
            gap = extra.get(d)
            kind = ("to_station" if origin in access else
                    "from_station" if d in access else "between_stations")
            group = result[kind]
            group["positive_pairs"] += 1
            group["possible_fastest_pairs_including_ties"] += int(gap == 0)
            closest = group["closest"]
            if gap is not None and (closest is None or gap < closest["extra_minutes"]):
                group["closest"] = dict(origin=origin, destination=d, extra_minutes=gap)
    return result


def audit(run, link, direction, periods):
    signature = check_manifest(run)
    info = read_json(run / "run.json")
    ext = read_json(run / "summary.json").get("external_and_trucks")
    require(ext and ext["crossing_audit"]["terminal_routing"] is True, "Missing terminal routing")
    access = {int(r["zone_id"]): [] for r in rows(run / "inputs/zone_crosswalk.csv")}
    for r in rows(run / "inputs/zone_connectors.csv"):
        if r["mode"] == "car":
            access[int(r["zone_id"])].append((cost(r["time_min"]), int(r["node_id"])))
    require(access and all(access.values()), "Missing internal car connectors")
    ports, blocked = station_ports(list(rows(run / "results/external_stations.csv")),
                                   list(rows(run / "results/station_crossings.csv")),
                                   list(rows(run / "inputs/network_links.csv")))
    require(set(ports).isdisjoint(access) and len(ports) == ext["stations"], "Station ID conflict")
    require(link not in blocked, "Choose a road other than a station crossing")
    pairs = positive_pairs(rows(run / "results/external_trips.csv"), set(access), set(ports))
    table = {}
    for period in periods:
        graph, movement = network(run, period, link, direction.lower(), terminal_crossings=blocked)
        table[period] = station_exposure(graph, access, ports, movement, pairs[period])
        del graph
    require(check_manifest(run) == signature, "Study changed during station check")
    return dict(results_sha256=signature, model_build=info["build"], model_status=info["model_status"],
                link_id=link, direction=direction, internal_zones=len(access), stations=len(ports),
                periods=table, scope="Positive final external OD pairs, once per pair and period. "
                "Free flow tests the union of those pairs. Each comparison fixes the terminal "
                "crossings. A possible fastest walk may tie or use a less attractive crossing. "
                "No route shares, traffic volumes or assignment history are inferred.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    parser.add_argument("link", type=int)
    parser.add_argument("direction", choices=("AB", "BA"))
    parser.add_argument("--period", action="append", choices=("free_flow", *PERIODS))
    args = parser.parse_args()
    print(json.dumps(audit(args.run, args.link, args.direction, args.period or ("free_flow", *PERIODS)),
                     indent=2, allow_nan=False))
