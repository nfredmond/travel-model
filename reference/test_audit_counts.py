"""Negative controls for the development-only comparison audit."""
import math
import unittest

from audit_counts import check_stats


class CountAuditTests(unittest.TestCase):
    def test_opposing_errors_and_coverage(self):
        pairs = [(0, 10), (70, 50), (90, None)]
        valid = dict(submitted=3, matched=2, mean_observed=35.0, mean_modeled=30.0,
                     mean_bias=-5.0, mae=15.0, rmse=math.sqrt(250),
                     percent_bias=-1000 / 70, percent_rmse=100 * math.sqrt(250) / 35)
        check_stats(valid, pairs)
        for key in valid:
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_stats(dict(valid, **{key: valid[key] + .1}), pairs)

    def test_incomplete_crossing_set(self):
        pairs = [(10, 20), (30, None)]
        valid = dict(submitted=2, matched=1, observed=None, modeled=None,
                     difference=None, percent_difference=None)
        check_stats(valid, pairs, line=True)
        for key in ("observed", "modeled", "difference", "percent_difference"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_stats(dict(valid, **{key: 0}), pairs, line=True)

    def test_unavailable_percentages(self):
        valid = dict(submitted=1, matched=1, mean_observed=0, mean_modeled=5,
                     mean_bias=5, mae=5, rmse=5, percent_bias=None, percent_rmse=None)
        check_stats(valid, [(0, 5)])
        for key in ("percent_bias", "percent_rmse"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_stats(dict(valid, **{key: 0}), [(0, 5)])
        missing = dict.fromkeys(valid)
        missing.update(submitted=1, matched=0)
        check_stats(missing, [(20, None)])


if __name__ == "__main__":
    unittest.main()
