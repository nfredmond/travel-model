"""Keep diagnostic routing separate from the modeled assignment and volumes."""
import unittest
from audit_route_access import exposure, cost


class RouteAccessTests(unittest.TestCase):
    def setUp(self):
        # Travel from 1 to 4 can use either branch. The reverse path is direct.
        self.graph = {1: [(2, 1.), (3, 1.)], 2: [(4, 1.)], 3: [(4, 2.)], 4: [(1, 1.)]}
        self.zones = {10: [(0.5, 1)], 20: [(0.25, 4)]}

    def test_alternative_and_exact_tie(self):
        movement = (1, 3, 1.)
        result = exposure(self.graph, self.zones, movement)
        self.assertEqual(result["ordered_pairs"], 2)
        self.assertEqual(result["possible_fastest_pairs_including_ties"], 0)
        self.assertEqual(result["closest"], {"excess_minutes": 1., "origin": 10,
                                             "destination": 20, "fastest_minutes": 2.75})
        self.graph[3] = [(4, 1.)]
        self.assertEqual(exposure(self.graph, self.zones, movement)["possible_fastest_pairs_including_ties"], 1)

    def test_alternate_connector_can_bypass_road(self):
        movement = (1, 2, 1.)
        self.assertEqual(exposure(self.graph, self.zones, movement)["possible_fastest_pairs_including_ties"], 1)
        self.zones[10].append((0.25, 3))
        result = exposure(self.graph, self.zones, movement)
        self.assertEqual(result["possible_fastest_pairs_including_ties"], 0)
        self.assertEqual(result["closest"]["excess_minutes"], 0.25)

    def test_unsupported_direction_unreachable_pairs_and_bad_costs(self):
        with self.assertRaisesRegex(ValueError, "absent"):
            exposure(self.graph, self.zones, (2, 1, 1.))
        del self.graph[4]
        with self.assertRaisesRegex(ValueError, "No road path"):
            exposure(self.graph, self.zones, (1, 2, 1.))
        for value in ["nan", "inf", "-0.4"]:
            with self.assertRaisesRegex(ValueError, "Invalid"):
                cost(value)
        self.assertEqual(cost("0"), .00001)


if __name__ == "__main__":
    unittest.main()
