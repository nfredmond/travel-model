"""Small road diagrams exercise direction, station gates and conditional bounds."""
import unittest

from audit_region import PERIODS
from audit_station_access import positive_pairs, station_ports, station_exposure


class GateTests(unittest.TestCase):
    def setUp(self):
        self.stations = [dict(station_id="9", nodes="1 4", crossing_links="20 22"),
                         dict(station_id="10", nodes="6", crossing_links="30")]
        self.checks = [dict(s, directionally_connected="true") for s in self.stations]
        self.roads = [dict(link_id=20, a_node=1, b_node=2, two_way="false"),
                      dict(link_id=22, a_node=3, b_node=4, two_way="false"),
                      dict(link_id=30, a_node=5, b_node=6, two_way="true")]

    def test_one_way_gate_uses_opposite_carriageways_and_two_way_uses_both(self):
        ports, blocked = station_ports(self.stations, self.checks, self.roads)
        self.assertEqual(ports, {9: ([2], [3]), 10: ([5], [5])})
        self.assertEqual(blocked, {20, 22, 30})
        graph = {2: [(5, 1.)], 5: [(3, 1.)]}
        result = station_exposure(graph, {7: [(0.25, 5)]}, ports, (2, 5, 1.),
                                  {(9, 7), (7, 9), (9, 10), (10, 9)})
        self.assertEqual(result["from_station"]["possible_fastest_pairs_including_ties"], 1)
        self.assertEqual(result["to_station"]["possible_fastest_pairs_including_ties"], 0)
        self.assertIsNone(result["to_station"]["closest"])
        self.assertEqual(result["between_stations"]["positive_pairs"], 2)
        self.assertEqual(result["between_stations"]["possible_fastest_pairs_including_ties"], 1)

    def test_ambiguous_ungated_and_incomplete_crossings_stop_the_diagnostic(self):
        for i, message in [(0, "directional"), (1, "Ambiguous"), (2, "Incomplete"), (3, "Conflicting")]:
            with self.subTest(case=i), self.assertRaisesRegex(ValueError, message):
                stations, gates, roads = map(lambda a: [r.copy() for r in a],
                                             (self.stations, self.checks, self.roads))
                if i == 0:
                    gates[0]["directionally_connected"] = "false"
                elif i == 1:
                    stations[0]["nodes"] = "1 2 4"
                elif i == 2:
                    roads[2]["two_way"] = "false"
                else:
                    gates[0]["crossing_links"] = "20"
                station_ports(stations, gates, roads)

    def test_conditional_gate_choices_are_an_upper_bound_and_ties_count_once(self):
        # Entry 1 can avoid link 2-4, but it ties on entry 2. The two
        # entrance alternatives are one OD, even with a second tied route.
        ports = {9: ([1, 2], [4])}
        graph = {1: [(4, 0.5)], 2: [(4, 2.), (3, 1.)], 3: [(4, 1.)]}
        access = {7: [(0.5, 4)]}
        group = station_exposure(graph, access, ports, (2, 4, 2.), {(9, 7)})["from_station"]
        self.assertEqual((group["positive_pairs"], group["possible_fastest_pairs_including_ties"]), (1, 1))
        graph[2][0] = (4, 3.)
        group = station_exposure(graph, access, ports, (2, 4, 3.), {(9, 7)})["from_station"]
        self.assertEqual(group["closest"]["extra_minutes"], 1.)
        self.assertEqual(group["possible_fastest_pairs_including_ties"], 0)
        with self.assertRaisesRegex(ValueError, "No legal station path"):
            station_exposure(graph, {7: [(0.5, 8)]}, ports, (2, 4, 3.), {(9, 7)})

    def test_pairs_count_demand_once_and_refuse_bad_endpoints_or_totals(self):
        row = dict(origin=2, destination=5, daily=4, **{"trips_" + p: 0 for p in PERIODS})
        row["trips_PM"] = 4
        result = positive_pairs([row, row], {2, 3}, {5})
        self.assertEqual(result["free_flow"], {(2, 5)})
        self.assertEqual(result["PM"], {(2, 5)})
        self.assertEqual(result["AM"], set())
        for change in [dict(destination=3), dict(destination=4), dict(daily=5), dict(trips_AM=-1)]:
            with self.assertRaises(ValueError):
                positive_pairs([row | change], {2, 3}, {5})


if __name__ == "__main__":
    unittest.main()
