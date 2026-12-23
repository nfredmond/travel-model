"""Checks that the independent run audit rejects plausible damaged outputs."""
import copy
import csv
import hashlib
import json
import struct
import tempfile
import unittest
from collections import Counter
from pathlib import Path

import audit_region as audit
from audit_comparison import check_comparison


def write_json(path, data):
    path.write_bytes((json.dumps(data, indent=2, ensure_ascii=False) + "\n").encode())


class CountyJobTests(unittest.TestCase):
    def test_unknown_home_state_keeps_jobs_at_local_workplaces(self):
        row = dict(geoid="78030", name=None, workplace_year=None,
                   resident_jobs_there=None, local_jobs_held_by_their_residents=4)
        result = dict(gazetteer_year=None, rows=[row])
        self.assertEqual(audit.check_county_rows(
            result, Counter(), Counter({"78030": 4}), {}, (None, {})), 1)
        with self.assertRaises(ValueError):
            audit.check_county_rows(result, Counter({"78030": 1}), Counter({"78030": 4}),
                                    {}, (None, {}))

    def test_rebuild_directions_order_names_and_missing_workplace_year(self):
        rows = [
            dict(geoid="06001", name="Alameda County, CA", workplace_year=2024,
                 resident_jobs_there=80, local_jobs_held_by_their_residents=20),
            dict(geoid="50011", name=None, workplace_year=2022,
                 resident_jobs_there=77, local_jobs_held_by_their_residents=5),
            dict(geoid="72001", name=None, workplace_year=None,
                 resident_jobs_there=None, local_jobs_held_by_their_residents=140),
        ]

        def recount(items):
            return audit.check_county_rows(
                dict(gazetteer_year=2026, rows=items),
                Counter({"06001": 80, "50011": 77}),
                Counter({"06001": 20, "50011": 5, "72001": 140}),
                {"VT": 2022, "CA": 2024}, (2026, {"06001": "Alameda County, CA"}))

        self.assertEqual(recount(rows), 3)
        for change, text in [
                ([rows[1], rows[0], rows[2]], "order"),
                ([dict(rows[0], resident_jobs_there=20), *rows[1:]], "Resident jobs"),
                ([dict(rows[0], name="Other"), *rows[1:]], "Wrong name"),
                ([rows[0], dict(rows[1], workplace_year=2024), rows[2]], "workplace year"),
                ([*rows[:2], dict(rows[2], resident_jobs_there=0)], "Missing jobs")]:
            with self.assertRaisesRegex(ValueError, text):
                recount(change)


class SourceTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.cache = self.root / "data"
        self.cache.mkdir()
        self.file = self.cache / "counts.csv"
        self.file.write_bytes(b"link,count\n1,32\n")
        self.record = dict(dataset_id="hpms-example", title="Daily counts", publisher="Test agency",
                           source_url="https://example.org/counts", vintage="2025", vintage_method="file year",
                           retrieved_utc="2026-01-15T00:00:00Z", license="Test terms", attribution="Test agency",
                           cache_path=self.file.name, size_bytes=self.file.stat().st_size,
                           sha256=hashlib.sha256(self.file.read_bytes()).hexdigest())

    def check(self, *records):
        write_json(self.root / "provenance.json", {"ledger": {"records": records}})
        return audit.check_sources(self.root, self.cache)

    def test_records_sharing_a_source_count_the_file_once(self):
        second = dict(self.record, dataset_id="second-use", vintage="undated")
        self.assertEqual(self.check(self.record, second),
                         dict(records=2, files=1, bytes=self.file.stat().st_size, publishers=1,
                              no_year_in_vintage=["second-use"]))
        with self.assertRaisesRegex(ValueError, "Conflicting"):
            self.check(self.record, dict(second, sha256="0" * 64))
        with self.assertRaisesRegex(ValueError, "Repeated"):
            self.check(self.record, self.record)

    def test_source_labels_and_paths_are_required(self):
        with self.assertRaisesRegex(ValueError, "No data source records"):
            self.check()
        for field in ("publisher", "vintage", "license", "attribution", "vintage_method", "retrieved_utc"):
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, field):
                self.check(dict(self.record, **{field: "  "}))
        for url in ("relative", "file:///counts", "https://person@example.org/counts"):
            with self.subTest(url=url), self.assertRaisesRegex(ValueError, "publisher URL"):
                self.check(dict(self.record, source_url=url))
        for path in ("../counts.csv", "/counts.csv", "a/../counts.csv", "C:/counts.csv", "a\\counts.csv"):
            with self.subTest(path=path), self.assertRaisesRegex(ValueError, "cache path"):
                self.check(dict(self.record, cache_path=path))

    def test_source_bytes_match_even_when_the_size_is_unchanged(self):
        self.check(self.record)
        with self.assertRaisesRegex(ValueError, "size"):
            self.check(dict(self.record, size_bytes=False))
        self.file.write_bytes(b"link,count\n1,33\n")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            self.check(self.record)
        self.file.unlink()
        with self.assertRaisesRegex(ValueError, "Missing or redirected"):
            self.check(self.record)


class DemandTests(unittest.TestCase):
    """One joint tour, two individual tours and a zone with no households."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.run_dir = Path(folder.name)
        for sub in ("inputs", "results", "work/state"):
            (self.run_dir / sub).mkdir(parents=True)
        self.table("inputs/zone_crosswalk", "zone_id geoid", [(1, "50001001"), (2, "50001002"), (3, "50001003")])
        self.table("inputs/land_use", "TAZ TOTEMP", [(3, 0), (1, 0), (2, 2)])
        self.table("results/households", "household_id home_zone_id hhsize auto_ownership", [(11, 1, 2, 2), (12, 2, 1, 1)])
        self.table("results/persons", "person_id household_id home_zone_id is_worker is_student work_from_home "
                   "workplace_zone_id school_zone_id", [
                       (1, 11, 1, True, False, False, 2, -1), (2, 11, 1, False, True, False, -1, 1),
                       (3, 12, 2, True, False, True, -1, -1)])
        self.table("results/joint_tour_participants", "participant_id tour_id household_id person_id",
                   [(901, 21, 11, 1), (902, 21, 11, 2)])
        self.table("results/tours", "tour_id person_id household_id tour_category number_of_participants tour_mode", [
            (21, 1, 11, "joint", 2, "SHARED2FREE"), (22, 3, 12, "mandatory", 1, "DRIVEALONEPAY"),
            (23, 1, 11, "non_mandatory", 1, "TNC_SINGLE")])
        self.table("results/trips", "trip_id tour_id person_id household_id origin destination trip_mode purpose", [
            (31, 21, 1, 11, 1, 2, "SHARED2FREE", "shopping"), (32, 21, 1, 11, 2, 1, "WALK_LOC", "home"),
            (33, 22, 3, 12, 2, 2, "DRIVEALONEFREE", "work"), (34, 22, 3, 12, 2, 2, "DRIVEALONEFREE", "home"),
            (35, 23, 1, 11, 1, 2, "TNC_SINGLE", "eatout"), (36, 23, 1, 11, 2, 1, "BIKE", "home")])
        self.table("results/zone_summary", "zone_id geoid households persons vehicles_per_household resident_workers "
                   "jobs workers_placed jobs_minus_workers_placed students_placed trips_produced trips_attracted "
                   "average_trip_miles share_drive_alone share_shared_ride share_walk share_bike share_transit "
                   "share_ride_hail", [
                       (1, "50001001", 1, 2, 2, 1, 0, 0, 0, 1, 3, 3, 3, 0, 2/3, 0, 0, 0, 1/3),
                       (2, "50001002", 1, 1, 1, 1, 2, 1, 1, 0, 5, 5, 3.2, .4, 0, 0, .2, .4, 0),
                       (3, "50001003", 0, 0, "", 0, 0, 0, 0, 0, 0, 0, "", "", "", "", "", "", "")])
        self.skim = self.run_dir / "work/state/skims.bin"
        self.matrix()
        self.summary = dict(
            model_status="uncalibrated", region=dict(zones=3, counties=["50001"]),
            totals=dict(households_simulated=2, persons_simulated=3, workers=2, students=1, workers_at_home=1,
                        workers_placed_in_region=1, students_placed_in_region=1, jobs_in_region_lodes=2,
                        tour_records=3, person_tours=4, trip_records=6, person_trips=8,
                        vehicle_trips_daily=3, vehicle_trips_intrazonal_not_assigned=2,
                        share_of_vehicle_trips_intrazonal=2/3, vehicle_miles_daily_from_trips=7,
                        ride_hail_person_trips_not_assigned=1, tours_per_person=4/3, trips_per_person=8/3,
                        vehicles_per_household=1.5, average_trip_miles=25/8),
            mode_shares=dict(person_trips_by_mode=dict(SHARED2FREE=2, WALK_LOC=2, DRIVEALONEFREE=2, TNC_SINGLE=1, BIKE=1),
                             person_trips=dict(drive_alone=.25, shared_ride=.25, bike=.125, transit=.25, ride_hail=.125),
                             person_tours=dict(shared_ride=.5, drive_alone=.25, ride_hail=.25)),
            trips_by_purpose=dict(shopping=2, work=1, eatout=1, home=4))

    def table(self, name, header, values):
        with (self.run_dir / (name + ".csv")).open("w", newline="") as f:
            writer = csv.writer(f)
            writer.writerow([*header.split(), "model_status"])
            for row in values:
                writer.writerow([*row, "uncalibrated"])

    def matrix(self, labels=("OTHER", "DIST"), zones=(1, 2, 3), outbound=3.0):
        line = json.dumps(dict(names=labels, zones=zones)).encode() + b"\n"
        self.skim.write_bytes(line + bytes(72) + struct.pack("<9d", 1, outbound, 9, 4, 2, 9, 9, 9, 1))

    def check(self, working=True):
        return audit.check_demand(self.run_dir, self.summary, working=working)

    def test_joint_parties_and_directional_miles(self):
        result = self.check()
        self.assertEqual(result["distance_source"], "DIST")
        self.assertEqual(result["trip_records"], 6)
        self.assertEqual(result["person_trips"], 8)
        self.assertEqual(result["vehicle_trips_before_adjustments"], 3.0)
        self.skim.unlink()
        self.assertEqual(self.check(False)["distance_source"], "zone averages")
        self.summary["totals"]["average_trip_miles"] = 3.4
        with self.assertRaisesRegex(ValueError, "average_trip_miles"):
            self.check(False)

    def test_three_or_more_occupancy_applies_to_people_and_only_to_road_modes(self):
        path = self.run_dir / "results/trips.csv"
        path.write_bytes(path.read_bytes().replace(b"SHARED2FREE", b"SHARED3PAY"))
        counts = self.summary["mode_shares"]["person_trips_by_mode"]
        counts["SHARED3PAY"] = counts.pop("SHARED2FREE")
        self.summary["totals"].update(vehicle_trips_daily=2 + 2/3.33,
                                      share_of_vehicle_trips_intrazonal=2 / (2 + 2/3.33),
                                      vehicle_miles_daily_from_trips=4 + 6/3.33)
        self.check()
        self.summary["totals"]["vehicle_trips_daily"] = 2 + 2/3
        with self.assertRaisesRegex(ValueError, "vehicle_trips_daily"):
            self.check()

    def test_mismatched_counts_shares_and_assignments_are_rejected(self):
        for section, field, value in [
                ("totals", "workers_at_home", True), ("totals", "tour_records", 4),
                ("totals", "person_trips", 6), ("totals", "person_tours", 3),
                ("totals", "jobs_in_region_lodes", 3), ("totals", "vehicle_trips_daily", 4),
                ("totals", "vehicle_miles_daily_from_trips", 9), ("totals", "trips_per_person", 2),
                ("totals", "ride_hail_person_trips_not_assigned", 0),
                ("trips_by_purpose", "shopping", 1), ("person_trips_by_mode", "SHARED2FREE", 1),
                ("person_trips", "bike", .25), ("person_tours", "ride_hail", .125)]:
            data = self.summary.get(section, self.summary["mode_shares"].get(section))
            saved = data[field]
            data[field] = value
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, field):
                self.check()
            data[field] = saved
        self.check()

    def test_bad_references_empty_zone_rates_and_duplicate_ids(self):
        for name, old, new, pattern in [
                ("households", "11,1,2,2", "11,1,3,2", "Household sizes"),
                ("persons", "1,11,1,True", "1,12,1,True", "home zone"),
                ("joint_tour_participants", "902,21,11,2", "902,21,11,1", "joint participant"),
                ("tours", "joint,2", "joint,3", "participant count"),
                ("trips", "32,21", "31,21", "Duplicate trip_id"),
                ("trips", "32,21", "32,25", "matching tour"),
                ("trips", "BIKE,home", "UNMAPPED,home", "Unclassified mode"),
                ("trips", "31,21,1,11,1,2", "31,21,1,11,1,7", "Unknown endpoint"),
                ("trips", "uncalibrated", "other", "Wrong model status"),
                ("zone_summary", "50001002,1,1,1", "50001002,1,2,1", "Zone 2 persons"),
                ("zone_summary", "3.2,0.4", "3.2,0.5", "share_drive_alone"),
                ("zone_summary", "50001003,0,0,,", "50001003,0,0,0,", "no denominator")]:
            path = self.run_dir / "results" / (name + ".csv")
            saved = path.read_bytes()
            self.assertIn(old.encode(), saved)
            path.write_bytes(saved.replace(old.encode(), new.encode(), 1))
            with self.subTest(table=name, change=new), self.assertRaisesRegex(ValueError, pattern):
                self.check()
            path.write_bytes(saved)
        self.check()

    def test_damaged_skim_and_misdirected_distance_fail(self):
        for kwargs, pattern in [
                (dict(labels=["DIST", "DIST"]), "skim names"), (dict(zones=[2, 1, 3]), "zone order"),
                (dict(outbound=float("nan")), "Invalid DIST"), (dict(outbound=4), "vehicle_miles_daily")]:
            self.matrix(**kwargs)
            with self.subTest(case=pattern), self.assertRaisesRegex(ValueError, pattern):
                self.check()
        self.skim.write_bytes(self.skim.read_bytes()[:-1])
        with self.assertRaisesRegex(ValueError, "skim file size"):
            self.check()


class ConvergenceTests(unittest.TestCase):
    def setUp(self):
        self.options = {"max_iterations": 3, "sample_shares": [0.25], "converge_percent": 2}
        self.settings = {"feedback": self.options}
        self.c = {"iterations": [], "assignment_gap_targets": dict(audit.GAP_TARGETS),
                  "tested": True, "threshold_percent": 2.0, "feedback_stable": True,
                  "assignment_converged": True, "converged": True,
                  "full_population_iterations_averaged_in_link_volumes": 2}
        self.rows = self.c["iterations"]
        self.add(0.25, 1)
        self.add(1, 1)
        self.add(1, 2, 1.999, 0)

    def add(self, share, count, volume=None, skim=None):
        self.rows.append({
            "iteration": len(self.rows) + 1, "sample_share": share, "iterations_averaged": count,
            "volume_change_percent": volume, "skim_change_percent": skim,
            "converged": volume is not None and volume < 2 and skim < 2,
            "assignment": [{"period": p, "final_relative_gap": audit.GAP_TARGETS[p],
                            "converged": True} for p in audit.PERIODS]})

    def check(self):
        return audit.check_convergence({"convergence": self.c}, self.settings)

    def test_gaps_include_equality_but_feedback_requires_strict_improvement(self):
        self.assertTrue(self.check()["converged"])
        last = self.rows[-1]
        for v in (None, -0.001, float("inf"), float("nan"), False):
            with self.subTest(change=v), self.assertRaisesRegex(ValueError, "invalid changes"):
                last["volume_change_percent"] = v
                self.check()
        last["volume_change_percent"] = 2.0
        with self.assertRaisesRegex(ValueError, "wrong convergence decision"):
            self.check()
        last["converged"] = False
        self.c.update(converged=False, feedback_stable=False)
        self.assertFalse(self.check()["converged"])
        self.options["max_iterations"] = 4
        with self.assertRaisesRegex(ValueError, "stopped early"):
            self.check()
        self.add(1, 3, 0.001, 1.1)
        self.c.update(converged=True, feedback_stable=True,
                      full_population_iterations_averaged_in_link_volumes=3)
        self.assertTrue(self.check()["converged"])
        self.add(1, 4, 0, 0)
        with self.assertRaisesRegex(ValueError, "Extra iterations"):
            self.check()

    def test_new_traffic_from_zero_has_no_relative_volume_change(self):
        last = self.rows[-1]
        last.update(volume_change_from_zero=True, volume_change_percent=None, converged=False)
        self.c.update(tested=False, feedback_stable=False, converged=False)
        self.assertFalse(self.check()["tested"])
        last["volume_change_percent"] = 0.0
        with self.assertRaisesRegex(ValueError, "invalid zero baseline"):
            self.check()
        last["volume_change_percent"] = None
        last["volume_change_from_zero"] = "true"
        with self.assertRaisesRegex(ValueError, "zero baseline flag"):
            self.check()
        last["volume_change_from_zero"] = True
        self.rows[1]["volume_change_from_zero"] = True
        with self.assertRaisesRegex(ValueError, "Iteration 2 invalid zero baseline"):
            self.check()

    def test_failed_gap_and_missing_gap_block_a_claim_of_convergence(self):
        periods = self.rows[-1]["assignment"]
        for gap in (0.000501, None):
            with self.subTest(gap=gap):
                periods[1].update(converged=True, final_relative_gap=gap)
                with self.assertRaisesRegex(ValueError, "assignment status for AM"):
                    self.check()
                periods[1]["converged"] = False
                self.c.update(assignment_converged=False, converged=False)
                self.rows[-1]["converged"] = False
                self.assertFalse(self.check()["assignment_converged"])
        for field in ("tested", "feedback_stable", "assignment_converged", "converged"):
            self.c[field] = int(self.c[field])
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, field):
                self.check()
            self.c[field] = bool(self.c[field])
        periods[1]["final_relative_gap"] = -1
        with self.assertRaisesRegex(ValueError, "invalid gap"):
            self.check()
        periods.pop(1)
        with self.assertRaisesRegex(ValueError, "misordered period"):
            self.check()
        self.c["assignment_gap_targets"]["PM"] = 0.5
        with self.assertRaisesRegex(ValueError, "gap targets"):
            self.check()

    def test_samples_restart_averaging_and_comparisons(self):
        self.rows.clear()
        self.options.update(max_iterations=4, sample_shares=[1, 0.25, 0.5, 0.75])
        self.add(1, 1)
        self.add(0.25, 1)
        self.add(0.5, 2)
        self.add(1, 1)
        self.c.update(tested=False, feedback_stable=False, converged=False,
                      full_population_iterations_averaged_in_link_volumes=1)
        self.assertFalse(self.check()["tested"])
        self.rows[1]["iterations_averaged"] = 2
        with self.assertRaisesRegex(ValueError, "assignments averaged"):
            self.check()
        self.rows[1]["iterations_averaged"] = 1
        self.rows[-1]["volume_change_percent"] = 0
        with self.assertRaisesRegex(ValueError, "nonconsecutive"):
            self.check()
        self.rows[-1]["sample_share"] = 0.75
        with self.assertRaisesRegex(ValueError, "unexpected sample share"):
            self.check()

    def test_adjustment_keeps_a_separate_comparison_and_average(self):
        self.settings["constant_adjustment"] = {"loop_iterations_after": 3}
        for r in self.rows:
            r["phase"] = "borrowed constants"
        self.add(1, 1)
        self.add(1, 2, 0.5, 0.6)
        for r in self.rows[3:]:
            r["phase"] = "adjusted constants"
        self.assertEqual(self.check()["full_iterations_averaged"], 2)
        self.c["full_population_iterations_averaged_in_link_volumes"] = 4
        with self.assertRaisesRegex(ValueError, "final link volume average"):
            self.check()
        self.rows[3].update(skim_change_percent=0, volume_change_percent=0)
        with self.assertRaisesRegex(ValueError, "nonconsecutive"):
            self.check()
        self.rows[3]["phase"] = "borrowed constants"
        with self.assertRaisesRegex(ValueError, "wrong phase"):
            self.check()
        self.options["converge_percent"] = 1.5
        with self.assertRaisesRegex(ValueError, "threshold"):
            self.check()


class FeedbackStateTests(unittest.TestCase):
    """Hand solutions for the choice of route and the two raw assignments."""

    def test_routes_use_both_access_legs_and_keep_direction(self):
        # Zone 7 has a short connector to a slow road and a longer one to a fast road.
        graph = {1: [(3, 12)], 2: [(4, 1), (3, 6)], 4: [(3, 1)], 3: [(1, 4), (2, 8)]}
        access = {7: [(0.25, 1), (1, 2)], 9: [(0.5, 3)]}
        self.assertEqual(list(audit.skim_minutes(graph, access)), [1.75, 3.5, 4.75, 2.375])
        # The two distinct zones use the same road node. Apply the time floor last.
        self.assertEqual(list(audit.skim_minutes({}, {1: [(0.006, 2)], 2: [(0.006, 2)]})),
                         [0.01, 0.012, 0.012, 0.01])
        del graph[3]
        with self.assertRaisesRegex(ValueError, "Cannot drive from zone 9 to 7"):
            list(audit.skim_minutes(graph, access))

    def test_delay_curves_at_capacity_and_zero_load(self):
        link = dict(ab_time_min=3, ab_capacity_vph=20, ab_bpr_alpha=0.25, ab_bpr_beta=2)
        self.assertEqual(audit.road_minutes(link, "ab", 4, 80), 3.75)
        self.assertEqual(audit.road_minutes(link, "ab", 4, 160), 6)
        link.update(volume_delay_curve="akcelik", ab_akcelik_delay_h2=1/64)
        self.assertEqual(audit.road_minutes(link, "ab", 4, 80), 10.5)
        self.assertEqual(audit.road_minutes(link, "ab", 4, 0), 3)
        link["ab_time_min"] = 0
        self.assertEqual(audit.road_minutes(link, "ab", 4, 0), 1e-5)
        for change, reason in [({"volume_delay_curve": "other"}, "Unknown delay curve"),
                               ({"ab_akcelik_delay_h2": -1}, "Invalid Akcelik"),
                               ({"ab_capacity_vph": 0}, "Invalid road cost"),
                               ({"ab_time_min": -1}, "Invalid road cost"),
                               ({"volume_delay_curve": "bpr", "ab_bpr_beta": 0}, "Invalid BPR")]:
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, reason):
                audit.road_minutes(link | change, "ab", 4, 80)

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        for folder in ("inputs", "results", "work/feedback"):
            (self.root / folder).mkdir(parents=True)

    def table(self, file, row):
        with (self.root / file).open("w", newline="") as out:
            writer = csv.DictWriter(out, fieldnames=list(row))
            writer.writeheader()
            writer.writerow(row)

    def example(self, start=10, end=10):
        # Two zones, one two-way road. Per hour, start cars become end trucks.
        # The two connectors add one minute. BA stays at four minutes including access.
        (self.root / "inputs/zone_crosswalk.csv").write_text("zone_id\n7\n9\n")
        (self.root / "inputs/zone_connectors.csv").write_text(
            "mode,zone_id,node_id,time_min\ncar,7,8,0.5\ncar,9,6,0.5\nwalk,7,5,1\n")
        ids = dict(link_id=12, a_node=8, b_node=6, two_way="true")
        self.road = dict(ids, ab_capacity_vph=10, ba_capacity_vph=10, ab_time_min=2, ba_time_min=3,
                         ab_bpr_alpha=1, ab_bpr_beta=2, ba_bpr_alpha=1, ba_bpr_beta=2)
        self.output = dict(ids, capacity_vph_ab=10, capacity_vph_ba=10, free_flow_min_ab=2,
                           free_flow_min_ba=3)
        classes = ("drive_alone", "shared_ride_2", "shared_ride_3", "external_auto",
                   "commercial_light", "truck_single_unit", "truck_combination", "resident_external_auto")
        self.output.update({"daily_" + k: 0 for k in classes})
        self.output.update(daily_drive_alone=12 * start, daily_truck_combination=12 * end)

        def record(cars, trucks):
            return dict(ab=[[cars], [0], [0], [0], [0], [0], [trucks], [0]],
                        ba=[[0] for _ in classes], pce=[1, 1, 1, 1, 1, 1.5, 2, 1])

        means, latest = [], []
        for p, hours in zip(("EA", "AM", "MD", "PM", "EV"), (3, 4, 5, 4, 8), strict=True):
            means.append(record(start * hours / 2, end * hours / 2))
            latest.append(record(0, end * hours))
            ratio = (start + 2 * end) / 20
            self.output.update({"volume_ab_" + p: (start + end) * hours / 2,
                                "voc_ab_" + p: ratio, "time_min_ab_" + p: 2 + 2 * ratio ** 2,
                                "volume_ba_" + p: 0, "voc_ba_" + p: 0, "time_min_ba_" + p: 3})
        # Default AB goes from 5 to 11. Each diagonal contributes half the off-diagonal.
        change = {(10, 10): (200, 100 * 9 / 13.5), (0, 10): (None, 100 * 12 / 10.5),
                  (0, 0): (0, 0)}[start, end]
        self.last = dict(volume_change_percent=change[0], skim_change_percent=change[1],
                         volume_change_from_zero=change[0] is None)
        self.state = dict(iterations=[{}, self.last], finished=True, average_is_full=True,
                          averaged=2, converged=False, volumes=means, last_full_assigned=latest)
        self.summary = {"convergence": dict(iterations=self.state["iterations"], converged=False,
                                            full_population_iterations_averaged_in_link_volumes=2)}

    def check(self):
        self.table("inputs/network_links.csv", self.road)
        self.table("results/link_volumes.csv", self.output)
        write_json(self.root / "work/feedback/state.json", self.state)
        return audit.check_feedback_state(self.root, self.summary)

    def test_reconstructs_changes_by_class_even_when_total_vehicles_are_constant(self):
        self.example()
        result = self.check()
        self.assertEqual(result["skim_cells_per_assignment"], 20)
        self.assertEqual(result["volume_change_percent"], 200)
        self.assertAlmostEqual(result["skim_change_percent"], 100 * 2 / 3)
        for field, reason in [("volume_change_percent", "Reconstructed volume change"),
                              ("skim_change_percent", "Reconstructed travel time change")]:
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, reason):
                self.example()
                self.last[field] = 0
                self.check()

    def test_zero_baseline_is_distinct_from_no_change(self):
        self.example(0, 0)
        self.assertEqual(self.check()["volume_change_percent"], 0)
        self.example(0, 10)
        self.assertIsNone(self.check()["volume_change_percent"])
        self.last["volume_change_percent"] = 0
        with self.assertRaisesRegex(ValueError, "undefined volume"):
            self.check()
        self.last["volume_change_from_zero"] = False
        with self.assertRaisesRegex(ValueError, "zero traffic baseline"):
            self.check()

    def test_rejects_inconsistent_state_and_network_exports(self):
        for field, value, reason in [
                ("b_node", 11, "endpoints"), ("capacity_vph_ab", 9, "Road capacity"),
                ("free_flow_min_ba", 2, "Road free_flow"), ("daily_drive_alone", 0, "Class average"),
                ("volume_ab_PM", 43, "Directional average"), ("voc_ab_AM", 1.4, "Directional passenger"),
                ("time_min_ab_MD", 6, "Congested time")]:
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, reason):
                self.example()
                self.output[field] = value
                self.check()
        self.example()
        self.state["finished"] = False
        with self.assertRaisesRegex(ValueError, "disagrees with summary"):
            self.check()
        self.state["finished"] = True
        period = self.state["last_full_assigned"][0]
        period["pce"][6] = 1
        with self.assertRaisesRegex(ValueError, "Passenger car equivalents differ"):
            self.check()
        period["pce"][6] = 2
        period["ab"][6][0] += 1
        with self.assertRaisesRegex(ValueError, "Negative reconstructed load"):
            self.check()
        period["ab"].pop()
        with self.assertRaisesRegex(ValueError, "dimensions"):
            self.check()
        self.example()
        self.road["two_way"] = self.output["two_way"] = "false"
        self.state["last_full_assigned"][0]["ba"][0][0] = 1
        with self.assertRaisesRegex(ValueError, "Reverse traffic"):
            self.check()
        self.example()
        (self.root / "inputs/zone_crosswalk.csv").write_text("zone_id\n7\n7\n")
        with self.assertRaisesRegex(ValueError, "Duplicate zone"):
            self.check()
        self.example()
        (self.root / "inputs/zone_connectors.csv").write_text("mode,zone_id,node_id,time_min\ncar,9,5,1\n")
        with self.assertRaisesRegex(ValueError, "Unknown connector"):
            self.check()

    def test_single_and_longer_averages_cannot_recover_a_pair(self):
        for count in (1, 3):
            self.example()
            self.state["averaged"] = count
            self.summary["convergence"]["full_population_iterations_averaged_in_link_volumes"] = count
            self.state["last_full_assigned"] = copy.deepcopy(self.state["volumes"])
            report = self.check()
            self.assertFalse(report["reconstructed_last_pair"])
            self.assertNotIn("volume_change_percent", report)
            self.state["last_full_assigned"][2]["ab"][0][0] = 100
            reason = "Single assignment" if count == 1 else "Last load exceeds"
            with self.subTest(count=count), self.assertRaisesRegex(ValueError, reason):
                self.check()


class RegionalAuditTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.results = self.root / "results"
        self.results.mkdir()
        (self.root / "inputs").mkdir()
        (self.root / "inputs" / "data.csv").write_bytes(b"zone\n1\n")

    def test_new_map_link_identity_and_assignment_eligibility(self):
        link = dict(link_id="1", a_node="2", b_node="3", two_way="true",
                    inside_region="true", osm_way_ids="9;17")
        row = dict(link, assignable="false", daily_total="0")
        props = dict(a_node=2, b_node=3, inside_region=True, assignable=False, osm_way_ids=[9, 17])
        audit.check_road_identity(link, row, props)
        with self.assertRaisesRegex(ValueError, "traffic on a road marked unavailable"):
            audit.check_road_identity(link, dict(row, daily_total="12"), props)
        for broken in (dict(assignable=True), dict(inside_region=1), dict(a_node=3),
                       dict(b_node="3"), dict(osm_way_ids=[17, 9])):
            with self.subTest(broken=broken), self.assertRaisesRegex(ValueError, "Map"):
                audit.check_road_identity(link, row, dict(props, **broken))

    def test_one_way_approach_needs_both_access_points_even_with_zero_volume(self):
        def road(i, a, b, two=False):
            return dict(link_id=str(i), a_node=a, b_node=b, two_way=str(two).lower())

        network = [road(1, 1, 2, True), road(2, 2, 3), road(3, 3, 4), road(4, 3, 5)]
        self.assertEqual(audit.reachable_roads(network, {1}), {"1"})
        self.assertEqual(audit.reachable_roads(network, {1, 4}), {"1", "2", "3"})
        self.assertEqual(audit.reachable_roads(network, {4, 5}), set())

    def make_working_files(self):
        files = {}
        for rel in ("work/state/zones.json", "work/state/network.json", "work/feedback/state.json",
                    "work/resume.json", "work/state/fetch.json"):
            file = self.root / rel
            file.parent.mkdir(exist_ok=True, parents=True)
            file.write_bytes(b"{}")
            files[rel] = {"bytes": 2, "sha256": hashlib.sha256(b"{}").hexdigest()}
        return files

    def test_reconstruction_inventory_is_optional_for_archives_but_exact_when_present(self):
        _, _, _, manifest, path = self.make_study(self.root)
        self.assertFalse(audit.check_observation_inputs(self.root)["verified"])
        files = self.make_working_files()
        write_json(path, dict(manifest, observation_inputs=files))
        self.assertEqual(audit.check_observation_inputs(self.root), {"verified": True, "files": 5})
        extra = self.root / "work/state/external.json"
        extra.write_bytes(b"{}")
        with self.assertRaisesRegex(ValueError, "Unrecorded"):
            audit.check_observation_inputs(self.root)
        extra.unlink()
        (self.root / "work/state/fetch.json").write_bytes(b"[]")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            audit.check_observation_inputs(self.root)
        self.assertEqual(audit.check_manifest(self.root), manifest["results_sha256"])

    def test_projection_retains_raw_number_text_and_nested_fields(self):
        file = self.root / "run.json"
        # Re-serializing this JSON in Python changes the exponent spelling.
        text = ('{\n  "build": {\n    "year": 2026\n  },\n'
                '  "data": {\n    "build": "same",\n    "value": 1e-7\n  },\n'
                '  "name": "Québec, }",\n  "run_key": "code"\n}\n')
        file.write_bytes(text.encode())
        expected = ('{\n  "data": {\n    "build": "same",\n    "value": 1e-7\n  },\n'
                    '  "name": "Québec, }"\n}\n')
        omitted = {"build", "run_key"}
        self.assertEqual(audit.model_digest(file, omitted), hashlib.sha256(expected.encode()).hexdigest())
        file.write_bytes(text.replace('"name":', '"data":').encode())
        with self.assertRaisesRegex(ValueError, "Duplicate field"):
            audit.model_digest(file, omitted)

    def make_study(self, root, *, threads=1, resumed=0, seed=77, key="key", build="demo",
                   trips=b"sample", timing_change=None, pack=None):
        status = "uncalibrated (test)"
        timing = {"threads": threads, "timings": {"stages": [
            {"stage": name, "resumed": i < resumed} for i, name in enumerate(audit.STAGES)]}}
        if timing_change:
            timing_change(timing)
        files = {
            "run.json": {"program": "travel-model", "model_status": status,
                         "seed": seed, "run_key": key, "build": build},
            "summary.json": {"model_status": status, "total": 128, "reality_check": {"count": 1}},
            "provenance.json": {"source": "demo"},
            "notices.json": [],
            "timings.json": timing,
            "reality_check.json": {},
        }
        if pack is not None:
            files["run.json"]["model_pack"] = {"sha256_of_files": pack}
        (root / "results").mkdir(parents=True, exist_ok=True)
        (root / "inputs").mkdir(exist_ok=True)
        (root / "README.txt").write_bytes(b"information")
        (root / "inputs" / "data.csv").write_bytes(b"zone\n1\n")
        (root / "inputs" / "zones.geojson").write_bytes(b"zones")
        for file, data in files.items():
            write_json(root / file, data)
        for file in ("link_volumes.csv", "link_volumes.geojson", "zone_summary.csv", "trips.csv"):
            (root / "results" / file).write_bytes(trips if file == "trips.csv" else b"sample")
        entries = []
        digest = hashlib.sha256()
        paths = (p for p in root.rglob("*") if p.is_file())
        for path in sorted(paths, key=lambda p: p.relative_to(root).parts):
            rel = path.relative_to(root).as_posix()
            checksum = hashlib.sha256(path.read_bytes()).hexdigest()
            item = {"path": rel, "bytes": path.stat().st_size,
                    "sha256": checksum, "repeats": rel not in {
                        "provenance.json", "notices.json", "timings.json", "reality_check.json"}}
            if rel == "run.json":
                model = dict(program="travel-model", model_status=status, seed=seed)
                if pack is not None:
                    model["model_pack"] = {"sha256_of_files": pack}
                projection = (json.dumps(model, indent=2) + "\n").encode()
                checksum = hashlib.sha256(projection).hexdigest()
                item["sha256_without_build"] = checksum
            if rel == "summary.json":
                checksum = hashlib.sha256(b'{\n  "model_status": "uncalibrated (test)",\n  "total": 128\n}\n').hexdigest()
                item["sha256_without_reality_check"] = checksum
            if item["repeats"]:
                digest.update(f"{rel}\0{checksum}\n".encode())
            entries.append(item)
        manifest = {"files": entries, "results_sha256": digest.hexdigest(), "model_status": status}
        path = root / "manifest.json"
        write_json(path, manifest)
        return files, entries, digest, manifest, path

    def make_export(self, *, legacy=False):
        pack = "c" * 64
        files, _, _, manifest, record = self.make_study(self.root, build="a" * 32, pack=pack)
        work = self.make_working_files()
        if not legacy:
            write_json(record, dict(manifest, observation_inputs=work))
        folder = self.root / "exports/check-example"
        folder.mkdir(parents=True)
        label = ("Unverified reconstruction. " if legacy else "") + "Uncalibrated example"
        status = files["run.json"]["model_status"]
        receipt = dict(model_status=status, checked_utc="2026-01-02T14:32:40Z", files=[],
                       model_build="a" * 32, comparison_build="b" * 32, pack_sha256=pack,
                       results_sha256=manifest["results_sha256"], working_files_verified=not legacy,
                       observation_inputs=work, original_manifest_sha256=hashlib.sha256(record.read_bytes()).hexdigest())
        for name, content in (
                ("observations.json", dict(model_status=status, ledger={"records": []})),
                ("notices.json", dict(model_status=status)),
                ("reality_check.json", dict(model_label=label, comparisons=[dict(model_label=label)], not_run=[])),
                ("digest.json", dict(model_label=label, file="reality_check.json", not_run=[]))):
            write_json(folder / name, content)
            raw = (folder / name).read_bytes()
            receipt["files"].append(dict(path=name, bytes=len(raw), sha256=hashlib.sha256(raw).hexdigest()))
        write_json(folder / "comparison.json", receipt)
        return folder, receipt

    def test_export_is_separate_from_the_study_and_requires_its_own_receipt(self):
        folder, receipt = self.make_export()
        path = folder / "comparison.json"
        expected = hashlib.sha256(path.read_bytes()).hexdigest()
        result = check_comparison(self.root, folder, expected=expected)
        self.assertTrue(result["trusted_receipt_matched"])
        self.assertEqual(result["files_checked"], 4)
        for edit, message in ((dict(original_manifest_sha256="0" * 64), "original study"),
                              (dict(pack_sha256="0" * 64), "model pack"),
                              (dict(working_files_verified=False), "working-file status"),
                              (dict(files=[receipt["files"][0]] * 4), "inventory")):
            write_json(path, dict(receipt, **edit))
            with self.subTest(message=message), self.assertRaisesRegex(ValueError, message):
                check_comparison(self.root, folder)
        write_json(path, dict(receipt, checked_utc="2026-01-02T14:32:45Z"))
        with self.assertRaisesRegex(ValueError, "trusted receipt"):
            check_comparison(self.root, folder, expected=expected)
        write_json(path, receipt)
        payload = folder / "digest.json"
        payload.write_bytes(payload.read_bytes() + b" ")
        self.assertEqual(audit.check_manifest(self.root), receipt["results_sha256"])
        with self.assertRaisesRegex(ValueError, "Changed comparison file digest"):
            check_comparison(self.root, folder)

    def test_an_earlier_export_cannot_certify_unrecorded_working_files(self):
        folder, receipt = self.make_export(legacy=True)
        report = check_comparison(self.root, folder)
        self.assertFalse(report["working_files_verified_at_original_run"])
        self.assertFalse(report["trusted_receipt_matched"])
        self.assertIn("Unverified reconstruction", report["model_label"])
        write_json(folder / "comparison.json", dict(receipt, working_files_verified=True))
        with self.assertRaisesRegex(ValueError, "working-file status"):
            check_comparison(self.root, folder)
        write_json(folder / "comparison.json", receipt)
        (self.root / "work/state/network.json").write_bytes(b"[]")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            check_comparison(self.root, folder)

    def test_repeats_require_distinct_executions_and_matching_model_results(self):
        first, parallel, restart = (self.root / name for name in ("one", "four", "restart"))
        self.make_study(first)
        self.make_study(parallel, threads=4)
        self.make_study(restart, threads=4, resumed=7)
        answer = audit.check_replays([first, parallel, restart])
        self.assertEqual(answer["results_sha256"], audit.check_manifest(first))
        self.assertEqual(answer["seed"], 77)
        self.assertEqual([run["threads"] for run in answer["runs"]], [1, 4, 4])
        self.assertEqual(answer["runs"][2]["resumed_stages"], list(audit.STAGES[:7]))
        automatic = self.root / "automatic"
        self.make_study(automatic, threads=0)
        replay = audit.check_replays([automatic, restart])
        self.assertEqual([run["threads"] for run in replay["runs"]], [0, 4])
        with self.assertRaisesRegex(ValueError, "at least two"):
            audit.check_replays([first])
        with self.assertRaisesRegex(ValueError, "timing record"):
            audit.check_replays([first, parallel, first])
        for label, options, message in (
                ("copy", {"threads": 1}, "timing record"),
                ("seed", {"seed": 78}, "Different seed"),
                ("build", {"build": "new"}, "Different engine build"),
                ("settings", {"key": "changed"}, "Different model settings"),
                ("trips", {"trips": b"altered"}, "Different model inputs or results"),
                ("workers", {"threads": True}, "worker count"),
                ("negative", {"threads": -1}, "worker count"),
                ("fraction", {"threads": 1.5}, "worker count"),
                ("missing", {"timing_change": lambda t: t["timings"]["stages"].pop()}, "stages"),
                ("order", {"timing_change": lambda t: t["timings"]["stages"].reverse()}, "stages"),
                ("flag", {"timing_change": lambda t: t["timings"]["stages"][0].update(resumed=1)},
                 "resumed stage flag")):
            with self.subTest(label=label):
                repeat = self.root / label
                self.make_study(repeat, **{"threads": 4, **options})
                with self.assertRaisesRegex(ValueError, message):
                    audit.check_replays([first, repeat])
        (parallel / "results" / "trips.csv").write_bytes(b"damage")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            audit.check_replays([first, parallel])

    def test_signature_rejects_stale_projections_and_missing_files(self):
        files, entries, digest, manifest, path = self.make_study(self.root)
        self.assertEqual(audit.check_manifest(self.root), digest.hexdigest())
        def signature(entries, override=None):
            result = hashlib.sha256()
            for x in entries:
                if not x["repeats"]:
                    continue
                name = x["path"]
                digest = x.get("sha256_without_build", x.get("sha256_without_reality_check", x["sha256"]))
                if override and name in override:
                    digest = override[name]
                result.update(f"{name}\0{digest}\n".encode())
            return result.hexdigest()

        self.assertEqual(signature(entries), manifest["results_sha256"])
        # Recompute the aggregate after each deliberate defect. A signature
        # alone cannot tell us which files belong to a reproducible result.
        exports = self.root / "exports"
        exports.mkdir()
        (exports / "map.png").write_bytes(b"image")
        (self.root / "planner.txt").write_bytes(b"notes")
        self.assertEqual(audit.check_manifest(self.root), digest.hexdigest())
        stray = {"path": "exports/map.png", "bytes": 5, "repeats": True,
                 "sha256": hashlib.sha256(b"image").hexdigest()}
        for defect, altered, message in (
                ("export", [stray, *entries], "Unexpected manifest path"),
                ("permutation", list(reversed(entries)), "order"),
                ("missing entry", [x for x in entries if x["path"] != "timings.json"], "Unlisted"),
                ("wrong projection", [dict(x, sha256_without_build=x["sha256"])
                                      if x["path"] == "results/trips.csv" else x for x in entries],
                 "checksum fields")):
            with self.subTest(defect=defect):
                write_json(path, dict(manifest, files=altered, results_sha256=signature(altered)))
                with self.assertRaisesRegex(ValueError, message):
                    audit.check_manifest(self.root)
        with self.subTest(defect="changed status"):
            write_json(path, dict(manifest, model_status="calibrated"))
            with self.assertRaisesRegex(ValueError, "status"):
                audit.check_manifest(self.root)
        write_json(path, manifest)
        interrupted = self.results / "trips.csv.partial"
        interrupted.write_bytes(b"interrupted")
        with self.subTest(defect="ignored interrupted write"):
            self.assertEqual(audit.check_manifest(self.root), digest.hexdigest())
        interrupted.unlink()
        changed = copy.deepcopy(manifest)
        next(x for x in changed["files"] if x["path"] == "run.json")["repeats"] = False
        changed["results_sha256"] = signature(changed["files"])
        write_json(path, changed)
        with self.assertRaisesRegex(ValueError, "repeat flag"):
            audit.check_manifest(self.root)
        write_json(path, manifest)
        unlisted = self.results / "new.csv"
        unlisted.write_bytes(b"unlisted")
        with self.assertRaisesRegex(ValueError, "Unlisted"):
            audit.check_manifest(self.root)
        unlisted.unlink()
        file = self.root / "summary.json"
        files["summary.json"]["total"] += 1
        write_json(file, files["summary.json"])
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            audit.check_manifest(self.root)
        # Updating the file checksum alone must not preserve the model signature.
        entry = next(x for x in entries if x["path"] == "summary.json")
        entry["sha256"] = hashlib.sha256(file.read_bytes()).hexdigest()
        # Even a recomputed aggregate cannot authenticate a stale projection.
        new_projection = hashlib.sha256(b'{\n  "model_status": "uncalibrated (test)",\n  "total": 129\n}\n').hexdigest()
        manifest["results_sha256"] = signature(entries, {"summary.json": new_projection})
        write_json(path, manifest)
        with self.assertRaisesRegex(ValueError, "Projected checksum mismatch"):
            audit.check_manifest(self.root)

    def test_pack_audit_checks_the_saved_description_and_all_configs(self):
        pack = self.root / "pack"
        configs = pack / "options" / "cars"
        configs.mkdir(parents=True)
        spec = configs / "cost.csv"
        spec.write_bytes(b"price\n2.00\n")
        facts = {
            "name": "donor", "title": "Test model", "status": "uncalibrated",
            "source": {"version": 2}, "license": "license text",
            "coefficients_origin": "another region", "estimation_survey": "unknown",
            "region": "Elsewhere", "dollar_year": "2000", "known_limits": ["one zone system"],
            "notes": "not locally estimated",
        }
        write_json(pack / "pack.json", dict(facts, options={"cars": True}))
        expected = hashlib.sha256()
        for name in ("options/cars/cost.csv", "pack.json"):
            digest = hashlib.sha256((pack / name).read_bytes()).hexdigest()
            expected.update(f"{name}\0{digest}\n".encode())
        saved = {"name": "donor", "sha256_of_files": expected.hexdigest(), "facts": facts}
        run = {"model_pack": saved, "model_status": "uncalibrated (borrowed)"}
        for name in ("summary", "manifest"):
            write_json(self.root / f"{name}.json", {"model_status": run["model_status"]})
        write_json(self.root / "run.json", run)
        self.assertEqual(audit.check_pack(self.root, pack)["files"], 2)

        for replacement in (b"price\n2.01\n", b""):
            spec.write_bytes(replacement)
            with self.assertRaisesRegex(ValueError, "pack SHA-256"):
                audit.check_pack(self.root, pack)
        spec.write_bytes(b"price\n2.00\n")
        for field in ("name", "status", "source", "dollar_year", "known_limits", "license"):
            changed = copy.deepcopy(run)
            changed["model_pack"]["facts"][field] = "different"
            write_json(self.root / "run.json", changed)
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, "pack facts"):
                audit.check_pack(self.root, pack)
        write_json(self.root / "run.json", run)
        write_json(self.root / "summary.json", {"model_status": "calibrated"})
        with self.assertRaisesRegex(ValueError, "status in summary"):
            audit.check_pack(self.root, pack)
        for name in ("run", "manifest", "summary"):
            write_json(self.root / f"{name}.json", dict(run, model_status="calibrated"))
        with self.assertRaisesRegex(ValueError, "uncalibrated label"):
            audit.check_pack(self.root, pack)

    def test_routes_use_published_sections_and_identify_direct_inputs(self):
        (self.results / "external_stations.csv").write_text(
            "hpms_state_fips,hpms_year,hpms_objectid,hpms_aadt\n09,2025,2,100\n")
        (self.results / "freeway_ramps.csv").write_text(
            "hpms_state_fips,hpms_year,hpms_objectids,hpms_aadt,used_for_reservation\n"
            "09,2025,3 4,200,true\n33,2025,2,200,false\n")
        (self.results / "link_volumes.csv").write_text(
            "link_id,name,ref\n5,Main St,US 1\n2,,NH 5\n")
        detail = {"count_sections": [], "matches": []}

        def group(state, count, parts, direct, route="A"):
            fields = dict(layer={"state_fips": state, "year": 2025}, route_id=route, aadt=count)
            matched = [(n, m) for _, n, m in parts if m is not None]
            miles = sum(n for n, _ in matched)
            for i, n, m in parts:
                detail["matches"].append(dict(fields, objectid=i, length_mi=n, model_volume=m,
                                               main_link=i if route == "A" else None))
            detail["count_sections"].append(dict(
                fields, direct_model_input=direct, sections=[i for i, _, _ in parts],
                length_mi=sum(n for _, n, _ in parts), matched_length_mi=miles,
                model_volume=sum(n * m for n, m in matched) / miles if miles else None))

        group("09", 100, [(1, 1, 111), (2, 2, 400)], True)
        group("09", 200, [(3, 1, 1000), (4, 1, 400)], True)
        group("09", 200, [(5, 1, 100), (6, 1, None)], False)
        group("09", 100, [(7, 0.25, 200), (8, 0.75, 0)], False)
        group("33", 200, [(2, 1, 300)], False)
        group("33", 200, [(3, 1, 500), (4, 1.01, None)], False)
        group("33", 0, [(5, 1, 10)], False, "B")
        columns = ["difference", "count_vmt", "model_vmt", "vmt_difference", "matched_miles",
                   "count_sections", "example_link"]

        def row(key, label, example, *values):
            cells = [{"number": v} if v is not None else {"missing": "zero"} for v in values]
            cells.append({"text": example} if example else {"missing": "no link"})
            return dict(key=key, label=label, cells=cells)

        table = {"key": "route_differences", "columns": [{"key": c} for c in columns], "rows": [
            row("09-2025-A", "CT · 2025 · A · Main St (US 1)", "5", -150, 300, 150, -50, 2, 2),
            row("33-2025-A", "NH · 2025 · A · NH 5", "2", 100, 200, 300, 50, 1, 1),
            row("33-2025-B", "NH · 2025 · B", None, 10, 0, 10, None, 1, 1)]}
        check = {"traffic_detail": detail,
                 "comparisons": [{"key": "traffic_volumes", "tables": [table]}]}
        result = audit.check_routes(check, self.results, required=True)
        self.assertEqual((result["routes"], result["count_sections"], result["count_vmt"],
                          result["model_vmt"], result["direct_source_sections"]), (3, 4, 500, 460, 3))
        self.assertFalse(audit.check_routes({}, self.results)["verified"])
        with self.assertRaisesRegex(ValueError, "Missing HPMS"):
            audit.check_routes({}, self.results, required=True)
        wrong = copy.deepcopy(check)
        wrong["traffic_detail"]["count_sections"][0]["direct_model_input"] = False
        with self.assertRaisesRegex(ValueError, "input role"):
            audit.check_routes(wrong, self.results)
        table["rows"].reverse()
        with self.assertRaisesRegex(ValueError, "route order"):
            audit.check_routes(check, self.results)
        table["rows"].reverse()
        table["rows"][0]["cells"][-1]["text"] = "2"
        with self.assertRaisesRegex(ValueError, "example road"):
            audit.check_routes(check, self.results)
        table["rows"][0]["cells"][-1]["text"] = "5"
        table["rows"][0]["cells"][0]["number"] = 150
        with self.assertRaisesRegex(ValueError, "09-2025-A difference"):
            audit.check_routes(check, self.results)

    def test_directional_capacity_weights_trucks_and_counts_only_inside_lane_miles(self):
        # Six vehicles eastbound represent seven passenger cars. Three
        # westbound cars reach exactly 1.0 and should not count as over.
        row = {"link_id": "37", "two_way": "true", "inside_region": "true",
               "lanes_ab": "2", "lanes_ba": "1", "capacity_vph_ab": "2", "capacity_vph_ba": "1"}
        for p in audit.PERIODS:
            for d in ("ab", "ba"):
                row[f"volume_{d}_{p}"] = row[f"voc_{d}_{p}"] = "0"
        row.update(volume_ab_EA="6", voc_ab_EA=str(7 / 6), volume_ba_EA="3", voc_ba_EA="1")
        above = audit.Counter()
        traffic = {"drive_alone": 8, "truck_combination": 1}
        self.assertEqual(audit.check_capacity(row, traffic, 2, 3, above), 6)
        self.assertEqual(dict(above), {"EA": 4})
        row["inside_region"] = "false"
        audit.check_capacity(row, {"drive_alone": 7, "truck_single_unit": 2}, 2, 3, above)
        self.assertEqual(dict(above), {"EA": 4})
        with self.assertRaisesRegex(ValueError, "Daily passenger car equivalents"):
            audit.check_capacity(row, {"drive_alone": 9}, 2, 3, above)
        with self.assertRaisesRegex(ValueError, "Lanes on link"):
            audit.check_capacity(row, traffic, 2, 4, above)
        row["voc_ab_PM"] = "1e-12"
        with self.assertRaisesRegex(ValueError, "Impossible passenger car equivalents"):
            audit.check_capacity(row, traffic, 2, 3, above)

    def test_small_nonzero_flows_and_opposite_directions(self):
        periods = audit.PERIODS
        row = {"link_id": "11", "model_status": "uncalibrated", "name": "First",
               "ref": "R 1", "class": "Local", "inside_region": "true", "length_mi": 2,
               "daily_total": 5, "daily_ab": 2, "daily_ba": 3, "daily_drive_alone": 5, "max_voc": 0.02}
        props = {k: row[k] for k in ("link_id", "name", "ref", "class", "model_status",
                                     "daily_ab", "daily_ba", "max_voc")}
        row["two_way"] = "true"
        props["two_way"] = True
        props["daily_volume"] = 5
        row.update(lanes_ab=1, lanes_ba=1, capacity_vph_ab=20, capacity_vph_ba=20)
        props["lanes"] = 2
        for i, p in enumerate(periods):
            for direction, n in (("ab", 2), ("ba", 3)):
                row[f"volume_{direction}_{p}"] = int(i < n) * (0.0001 if i == 0 else 1.9999 if i == 1 else 1)
                row[f"voc_{direction}_{p}"] = row[f"volume_{direction}_{p}"] / (20 * audit.CAPACITY_HOURS[p])
            props[f"volume_{p}"] = row[f"volume_ab_{p}"] + row[f"volume_ba_{p}"]
            props[f"voc_{p}"] = max(row[f"voc_ab_{p}"], row[f"voc_ba_{p}"])
        row["max_voc"] = props["max_voc"] = max(props[f"voc_{p}"] for p in periods)
        summary = {
            "model_status": "uncalibrated",
            "totals": {f"vehicle_miles_daily_assigned_{name}": 10
                       for name in ("all_links", "inside_region", "inside_region_residents")},
            "roads": {"capacity_hours_by_period": dict(audit.CAPACITY_HOURS),
                      "volume_to_capacity_by_period": [
                          {"period": p, "highest": props[f"voc_{p}"],
                           "share_of_lane_miles_over_1_inside_region": 0} for p in periods]},
        }

        def check():
            with (self.results / "link_volumes.csv").open("w", newline="") as f:
                writer = csv.DictWriter(f, fieldnames=row.keys())
                writer.writeheader()
                writer.writerow(row)
            write_json(self.results / "link_volumes.geojson",
                       {"unrounded_traffic": True, "features": [{"properties": props}]})
            return audit.check_roads(self.results, summary)

        self.assertEqual(check(), {"11": 5.0})
        summary["roads"]["capacity_hours_by_period"]["AM"] = 5
        with self.assertRaisesRegex(ValueError, "capacity hours"):
            check()
        summary["roads"]["capacity_hours_by_period"]["AM"] = 4
        summary["roads"]["volume_to_capacity_by_period"][0]["share_of_lane_miles_over_1_inside_region"] = 0.1
        with self.assertRaisesRegex(ValueError, "Lane miles over capacity"):
            check()
        summary["roads"]["volume_to_capacity_by_period"][0]["share_of_lane_miles_over_1_inside_region"] = 0
        props["volume_EA"] = 0
        with self.assertRaisesRegex(ValueError, "volume_EA_false_zero"):
            check()
        props["volume_EA"] = 0.0002
        props["daily_ab"] = row["daily_ab"] = 3
        props["daily_ba"] = row["daily_ba"] = 2
        with self.assertRaisesRegex(ValueError, "Direction ab"):
            check()

        # A two-way road can have unused capacity in the reverse direction.
        row["daily_ab"] = props["daily_ab"] = 5
        row["daily_ba"] = props["daily_ba"] = 0
        for i, p in enumerate(periods):
            row[f"volume_ab_{p}"] = props[f"volume_{p}"]
            row[f"voc_ab_{p}"] = props[f"voc_{p}"] = props[f"volume_{p}"] / (20 * audit.CAPACITY_HOURS[p])
            summary["roads"]["volume_to_capacity_by_period"][i]["highest"] = props[f"voc_{p}"]
            row[f"volume_ba_{p}"] = row[f"voc_ba_{p}"] = 0
        row["max_voc"] = props["max_voc"] = max(props[f"voc_{p}"] for p in periods)
        self.assertEqual(check(), {"11": 5.0})
        for wrong in (False, 1, "true", None):
            props["two_way"] = wrong
            with self.assertRaisesRegex(ValueError, "Map two_way"):
                check()
        del props["two_way"]
        with self.assertRaisesRegex(ValueError, "Map two_way"):
            check()

        row["two_way"] = "false"
        props["two_way"] = False
        with self.assertRaisesRegex(ValueError, "Reverse direction field"):
            check()
        props["lanes"] = 1
        row["daily_ba"] = row["lanes_ba"] = row["capacity_vph_ba"] = ""
        for p in periods:
            row[f"volume_ba_{p}"] = row[f"voc_ba_{p}"] = ""
        self.assertEqual(check(), {"11": 5.0})
        props["volume_PM"] = False
        with self.assertRaisesRegex(ValueError, "volume_PM"):
            check()
        props["volume_PM"] = 0
        row["volume_ab_PM"] = ""
        with self.assertRaisesRegex(ValueError, "Missing forward direction"):
            check()


if __name__ == "__main__":
    unittest.main()
