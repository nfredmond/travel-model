"""Negative controls for the independent paired report checks."""
import copy
import hashlib
import json
import math
from pathlib import Path
import tempfile
import unittest

from audit_pairs import SavedNumber, check_inputs, check_metric, signature, traffic


class PairAuditTests(unittest.TestCase):
    def test_wrong_evidence_can_leave_every_reported_mean_unchanged(self):
        compact = '{"tolerance":1e-7,"label":"École \\"A\\""}'
        self.assertEqual(signature(json.loads(compact, parse_float=SavedNumber)),
                         hashlib.sha256(compact.encode("utf-8")).hexdigest())
        with tempfile.TemporaryDirectory() as temp:
            run = Path(temp)
            inputs = {"inputs/zones.csv": "a" * 64}
            files = [dict(path=k, sha256=v) for k, v in inputs.items()]
            files.append(dict(path="inputs/adjusted_constants/mode.csv", sha256="b" * 64))
            sources = [dict(dataset_id="survey", vintage="2024", sha256="c" * 64, size_bytes=5)]
            sections = [dict(aadt=123, model_volume=127.0), dict(aadt=88, model_volume=None)]
            for name, obj in (
                    ("manifest", dict(files=files)), ("provenance", dict(ledger=dict(records=sources))),
                    ("run", dict(seed=3, run_key="example", feedback=True, constant_adjustment={})),
                    ("reality_check", dict(traffic_detail=dict(count_sections=sections)))):
                (run / (name + ".json")).write_text(json.dumps(obj), encoding="utf-8")
            report = dict(sources_sha256=signature(sources), settings_sha256=signature(dict(feedback=True)),
                          hpms_frame_sha256=signature([dict(aadt=123, model_volume=0.), sections[1]]))
            pair = dict(seed="3", common_inputs_sha256=signature(inputs))
            check_inputs(report, pair, run)
            for record in (report, pair):
                for key in record.keys() - {"seed"}:
                    original = record[key]
                    record[key] = "0" * 64
                    with self.subTest(key=key), self.assertRaises(ValueError):
                        check_inputs(report, pair, run)
                    record[key] = original

    def test_sample_spread_and_seed_order(self):
        observed = [(4, 1), (4, 7)]
        report = dict(key="demo", paired=2, values=[
            dict(seed="1", borrowed=4, adjusted=1, change=-3),
            dict(seed="7", borrowed=4, adjusted=7, change=3),
        ], summary=dict(mean_borrowed=4, mean_adjusted=4, mean_change=0,
                        sd_change=math.sqrt(18), min_change=-3, max_change=3,
                        increases=1, decreases=1))
        check_metric(report, observed, ["1", "7"])
        for key in report["summary"]:
            bad = copy.deepcopy(report)
            bad["summary"][key] += 1
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_metric(bad, observed, ["1", "7"])
        with self.assertRaisesRegex(ValueError, "order"):
            check_metric(report, observed, ["7", "1"])
        with self.assertRaisesRegex(ValueError, "Missing pair"):
            check_metric(report, observed + [(9, 8)], ["1", "7", "9"])

    def test_overlap_and_unweighted_section_errors(self):
        row = dict(aadt=100, model_volume=112, length_mi=1, matched_length_mi=.5,
                   direct_model_input=False)
        cases = [row, dict(row, aadt=200, model_volume=194, matched_length_mi=1.),
                 dict(row, direct_model_input=True), dict(row, direct_model_input=None),
                 dict(row, matched_length_mi=.49), dict(row, model_volume=None)]
        count, data = traffic({"traffic_detail": {"count_sections": cases}})
        self.assertEqual(count, 2)
        self.assertEqual(data["hpms_vmt_difference_pct"], 0)
        self.assertAlmostEqual(data["hpms_percent_rmse"], math.sqrt(90) / 1.5)


if __name__ == "__main__":
    unittest.main()
