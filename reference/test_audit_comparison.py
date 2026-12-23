"""Provenance controls for target labels and the paired observation frame."""
import copy
import unittest

from audit_comparison import check_targets, observed_targets


def example():
    def comparison(group, dataset, year, keys, observations):
        distance = group == "commute_distance"
        rows = [dict(key=k, cells=[dict(number=n)]) for k, n in zip(keys, observations, strict=True)]
        table = dict(key="measures" if distance else "region", rows=rows,
                     columns=[dict(key="lodes" if distance else "acs_share")])
        return dict(key=group, sources=[dict(dataset=dataset, vintage=year)], target="Fitted",
                    tables=[table])

    ownership = ["0", "1", "2", "3", "4+"]
    modes = ["drove_alone", "carpool", "transit", "walk", "bicycle"]
    rows = [
        comparison("vehicles_available", "ACS table B25044: Vehicles", "2019 to 2023", ownership,
                   [5, 45, 25, 20, 5]),
        comparison("commute_mode", "ACS table B08301", "2019 to 2023", modes + ["taxi"],
                   [54, 9, 0, 18, 9, 10]),
        comparison("commute_distance", "LODES", "2023", ["mean_straight"], [5]),
    ]
    keys = [row["key"] for row in rows]
    report = dict(comparisons=rows, adjustment=dict(targets=keys.copy(), checks=[]))
    targets = dict(auto=[dict(key=k, target=x) for k, x in zip(ownership, [5, 45, 25, 20, 5])],
                   mode=[dict(key=k, target=x) for k, x in zip(modes, [60, 10, 0, 20, 10])],
                   distance=dict(target=5))
    fit = dict(passes=[{"pass": 1, "measures": targets}],
               sources=["ACS 2019 to 2023 table B25044", "ACS 2019 to 2023 table B08301", "LODES 2023"],
               targets=[dict(comparison=k) for k in keys])
    digest = dict(comparisons=[dict(key=k, target="Fitted") for k in keys])
    return fit, report, digest


class ObservationTests(unittest.TestCase):
    def test_revised_target_cannot_be_marked_fitted_or_independent(self):
        fit, original, digest = example()
        self.assertEqual(check_targets(fit, original, digest), 3)
        for reason in ("year", "table", "value", "source missing", "row missing", "other state"):
            report = copy.deepcopy(original)
            short = copy.deepcopy(digest)
            i = 2 if reason == "other state" else 0
            row = report["comparisons"][i]
            if reason == "year":
                row["sources"][0]["vintage"] = "2020 to 2024"
            elif reason == "table":
                row["sources"][0]["dataset"] = "ACS B25044X"
            elif reason == "value":
                row["tables"][0]["rows"][1]["cells"][0]["number"] = 44.99999999999999
            elif reason == "source missing":
                row["sources"] = []
            elif reason == "row missing":
                row["tables"][0]["rows"].pop()
            else:
                row["sources"].append(dict(dataset="LODES", vintage="2024"))
            with self.subTest(reason=reason):
                with self.assertRaises(ValueError):
                    check_targets(fit, report, short)
                row["target"] = None
                note = report["adjustment"]
                note["unconfirmed_targets"] = [note["targets"].pop(i)]
                with self.assertRaises(ValueError):
                    check_targets(fit, report, short)
                short["comparisons"][i]["target"] = None
                self.assertEqual(check_targets(fit, report, short), 2)
                note["checks"] = note["unconfirmed_targets"]
                with self.assertRaises(ValueError):
                    check_targets(fit, report, short)

    def test_rescaled_mode_share_and_unavailable_target(self):
        fit, report, digest = example()
        frame = observed_targets(report)
        self.assertEqual(frame["commute_mode"][1]["transit"], 0)
        self.assertEqual(frame["commute_mode"][1]["drove_alone"], 60)
        report["comparisons"].pop(1)
        digest["comparisons"].pop(1)
        report["adjustment"]["targets"].remove("commute_mode")
        with self.assertRaises(ValueError):
            check_targets(fit, report, digest)
        report["adjustment"]["unconfirmed_targets"] = ["commute_mode"]
        self.assertEqual(check_targets(fit, report, digest), 2)

    def test_duplicate_comparison_and_invented_badge(self):
        fit, report, digest = example()
        with self.assertRaises(ValueError):
            check_targets(None, report, digest)
        report["comparisons"].append(report["comparisons"][0])
        with self.assertRaises(ValueError):
            observed_targets(report)
