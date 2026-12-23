"""Can any fastest trip between internal zones use a selected road movement?

Independent diagnostic of the saved road costs, with all *internal* ordered
zone pairs weighted equally. No trip table, external-station routing, turn
restrictions, path shares or equilibrium iterations are reconstructed.
"""
import argparse
import heapq
import json
import math
from collections import defaultdict
from pathlib import Path

from audit_region import PERIODS, check_manifest, read_json, require, rows

# The physical road time floor in tm-roadnet/src/zones.rs.
MIN_MINUTES = 1e-5


def cost(value):
    t = float(value)
    require(math.isfinite(t) and t >= 0, "Invalid road or connector time")
    return max(MIN_MINUTES, t)


def shortest(graph, starts):
    best = {}
    queue = list(starts)
    heapq.heapify(queue)
    while queue:
        minutes, node = heapq.heappop(queue)
        if node in best:
            continue
        best[node] = minutes
        for nxt, time in graph.get(node, ()):
            if nxt not in best:
                heapq.heappush(queue, (minutes + time, nxt))
    return best


def finish(best, ends):
    return min(best.get(node, math.inf) + time for time, node in ends)


def exposure(graph, access, movement):
    """A strictly positive excess rules out that edge on any fastest path.

    A forced walk can double back. Its excess is a lower bound for a simple
    via-route, not a suggested detour. A zero can include tied paths.
    """
    a, b, minutes = movement
    require(len(access) >= 2 and all(access.values()), "Need two or more connected zones")
    require((b, minutes) in graph.get(a, ()), "Movement absent from graph")
    tail = shortest(graph, [(0.0, b)])
    remaining = {z: finish(tail, stops) for z, stops in access.items()}
    possible = pairs = 0
    closest = None
    for origin, starts in access.items():
        direct = shortest(graph, starts)
        via = direct.get(a, math.inf) + minutes
        for dest, ends in access.items():
            if dest == origin:
                continue
            pairs += 1
            best = finish(direct, ends)
            require(math.isfinite(best), f"No road path from zone {origin} to {dest}")
            forced = via + remaining[dest]
            if not math.isfinite(forced):
                continue
            # The two sums can add the same edge times in different order.
            # Count near-ties conservatively. This is not a parity test.
            tied = math.isclose(best, forced, rel_tol=1e-12, abs_tol=1e-10)
            require(tied or forced > best, "A forced walk cannot beat the fastest path")
            possible += int(tied)
            candidate = (0.0 if tied else forced - best, origin, dest, best)
            if closest is None or candidate < closest:
                closest = candidate
    return {"ordered_pairs": pairs, "possible_fastest_pairs_including_ties": possible,
            "closest": None if closest is None else {
                "excess_minutes": closest[0], "origin": closest[1], "destination": closest[2],
                "fastest_minutes": closest[3]}}


def network(run, period, link, direction, *, terminal_crossings=frozenset()):
    graph = defaultdict(list)
    selected = None
    require(period in ("free_flow", *PERIODS), "Unknown period")
    require(direction in ("ab", "ba"), "Specify AB or BA")
    for r in rows(run / "results/link_volumes.csv"):
        require(r.get("assignable") in ("true", "false"),
                "This diagnostic needs a study with recorded road eligibility")
        if r["assignable"] == "false":
            require(float(r["daily_total"]) == 0, f"Traffic on an unavailable link {r['link_id']}")
            continue
        if int(r["link_id"]) in terminal_crossings:
            continue
        a, b = int(r["a_node"]), int(r["b_node"])
        require(r["two_way"] in ("true", "false"), "Missing road direction")
        for d, u, v in (("ab", a, b), ("ba", b, a)):
            if d == "ba" and r["two_way"] == "false":
                continue
            field = f"free_flow_min_{d}" if period == "free_flow" else f"time_min_{d}_{period}"
            time = cost(r[field])
            graph[u].append((v, time))
            if int(r["link_id"]) == link and d == direction:
                require(selected is None, "Duplicate road ID")
                selected = u, v, time
    require(selected is not None, "Unknown, unavailable or prohibited movement")
    return graph, selected


def audit(run, link, direction, periods):
    signature = check_manifest(run)
    info = read_json(run / "run.json")
    access = {int(r["zone_id"]): [] for r in rows(run / "inputs/zone_crosswalk.csv")}
    for r in rows(run / "inputs/zone_connectors.csv"):
        if r["mode"] == "car":
            zone = int(r["zone_id"])
            require(zone in access, "Connector refers to an unknown zone")
            access[zone].append((cost(r["time_min"]), int(r["node_id"])))
    table = {}
    for period in periods:
        graph, movement = network(run, period, link, direction.lower())
        table[period] = exposure(graph, access, movement)
        del graph
    require(check_manifest(run) == signature, "Study changed during route check")
    return {"results_sha256": signature, "model_build": info["build"], "model_status": info["model_status"],
            "link_id": link, "direction": direction, "internal_zones": len(access), "periods": table,
            "scope": "Physical road times and car connectors between internal zones. Includes ties. "
                     "No demand weights, station endpoints, within-zone trips or assignment history. "
                     "A closest forced walk can double back. Its excess is a lower bound, not a route."}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    parser.add_argument("link", type=int)
    parser.add_argument("direction", choices=("AB", "BA"))
    parser.add_argument("--period", action="append", choices=("free_flow", *PERIODS))
    args = parser.parse_args()
    print(json.dumps(audit(args.run, args.link, args.direction, args.period or ("free_flow", *PERIODS)),
                     indent=2, allow_nan=False))
