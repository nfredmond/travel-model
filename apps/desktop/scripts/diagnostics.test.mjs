import assert from "node:assert/strict";
import test from "node:test";
import { allTrafficMiles, assignmentLabel, boundaryDownload, checkedFiles, compareRuns, comparisonCandidates, comparisonValues, convergenceMessage, dailyRoadDemand, exportStatus, feedbackChange, inputVintages, metTarget, rampDifference, requireIterations, residentBasis, samplePercent, verifiedConvergence } from "../src/diagnostics.ts";

test("a size check counts only outstanding Census block group files", () => {
  const zones = { id: "tiger-bg", state: "to_download", missing: [{ size_bytes: 9001 }, { size_bytes: 3456 }] };
  const roads = { id: "osm", state: "to_download", missing: [{ size_bytes: 5e8 }] };
  const report = { complete: true, offline: false, steps: [roads, zones] };
  assert.deepEqual(boundaryDownload(report), { bytes: 12457 });
  assert.equal(boundaryDownload({ ...report, offline: true }), null);
  assert.equal(boundaryDownload({ ...report, complete: false }), null);
  assert.equal(boundaryDownload({ ...report, steps: [roads] }), null);
  for (const state of ["ready", "failed", "not_run", "cancelled"]) {
    assert.equal(boundaryDownload({ ...report, steps: [{ ...zones, state }] }), null);
  }
});

test("an incomplete boundary size is never displayed as the whole download", () => {
  const estimate = (missing, not_sized) => boundaryDownload({
    complete: true, offline: false, steps: [{ id: "tiger-bg", state: "to_download", missing, not_sized }],
  });
  const one = { size_bytes: 100 };
  assert.deepEqual(estimate([]), { bytes: null });
  assert.deepEqual(estimate([one], "another state"), { bytes: null });
  assert.deepEqual(estimate([one, { ...one, is_listing: true }]), { bytes: null });
  for (const size_bytes of [null, undefined, 0, -1, 0.5, Infinity, Number.MAX_SAFE_INTEGER]) {
    assert.deepEqual(estimate([one, { size_bytes }]), { bytes: null });
  }
});

const periods = ["EA", "AM", "MD", "PM", "EV"];
const verified = { verified: true, files: 44, results_sha256: "a".repeat(64) };
function convergence() {
  return {
    tested: true, converged: true, threshold_percent: 2, feedback_stable: true, assignment_converged: true,
    assignment_gap_targets: Object.fromEntries(periods.map((p) => [p, 0.001])),
    full_population_iterations_averaged_in_link_volumes: 2,
    iterations: [
      { sample_share: 1, iterations_averaged: 1, converged: false, volume_change_percent: null, skim_change_percent: null },
      { sample_share: 1, iterations_averaged: 2, converged: true, volume_change_percent: 1.99, skim_change_percent: 0.2,
        assignment: periods.map((period) => ({ period, converged: true, final_relative_gap: 0.001 })) },
    ],
  };
}

function study(dir) {
  return {
    dir,
    integrity: { ...verified },
    run: { counties: ["33019", "50027"], seed: 1, build: "v1", run_key: "key",
      model_pack: { sha256_of_files: "b".repeat(64) } },
    summary: { region: { name: dir, counties: ["50027", "33019"], zones: 101 }, seed: 1, convergence: convergence() },
    provenance: { records: [
      { dataset_id: "jobs", vintage: "2024", sha256: "c".repeat(64) },
      { dataset_id: "roads", vintage: "2025", sha256: "d".repeat(64) },
    ] },
  };
}

test("comparison offers only other finished folders with exactly the same county codes", () => {
  const open = study("C:/runs/open");
  const entry = { dir: "c:/runs/base", state: "finished", finished: true, counties: ["50027", "33019"] };
  const entries = [entry, { ...entry, dir: "C:\\Runs\\BASE\\" }, { ...entry, dir: "c:/runs/Open" },
    { ...entry, dir: "one", counties: ["33019"] }, { ...entry, dir: "twice", counties: ["33019", "33019"] },
    { ...entry, dir: "partial", state: "running" }, { ...entry, dir: "gone", finished: false },
    { ...entry, dir: "other", counties: ["50027", "33017"] }, { ...entry, dir: "old", counties: undefined }];
  assert.deepEqual(comparisonCandidates(open, entries), [entry]);
  open.run.counties = [];
  assert.deepEqual(comparisonCandidates(open, entries), []);
});

test("matching signatures use independent checks and ignore source order and duplicate downloads", () => {
  const current = study("test"), base = study("reference");
  base.run.counties.reverse();
  base.provenance.records.reverse();
  base.provenance.records.push({ ...base.provenance.records[0], retrieved_utc: "2026-12-01" });
  assert.deepEqual(compareRuns(structuredClone(current), current, base), { match: true, changes: [], changedSources: [] });
  base.run.build = "previous";
  base.provenance.records[1].vintage = "2023";
  const report = compareRuns(current, current, base);
  assert.equal(report.match, true, "an engine rebuild can produce the same outputs");
  assert.match(report.changes.join(" "), /different engine builds/);
  assert.deepEqual(report.changedSources, ["jobs"]);
});

test("a study name can change the signature even when the counties and settings match", () => {
  const current = study("open"), base = study("previous");
  base.integrity.results_sha256 = "f".repeat(64);
  current.summary.region.name = "Upper Valley";
  base.summary.region.name = "Upper Valley weekday";
  const report = compareRuns(current, current, base);
  assert.equal(report.match, false);
  assert.match(report.changes.join(" "), /study area names differ.*signature/i);
  base.summary.region.name = current.summary.region.name;
  assert.deepEqual(compareRuns(current, current, base).changes, []);
});

test("comparison exposes seed, pack, settings, source and convergence differences", () => {
  const current = study("open"), base = study("previous");
  base.integrity.results_sha256 = "f".repeat(64);
  base.run.run_key = "alternate";
  assert.match(compareRuns(current, current, base).changes.join(" "), /settings differ/);
  base.run.seed = base.summary.seed = 0;
  base.run.model_pack.sha256_of_files = "e".repeat(64);
  base.summary.region.zones = 90;
  base.summary.convergence.converged = false;
  current.summary.convergence.tested = false;
  base.provenance.records[0].sha256 = "0".repeat(64);
  base.provenance.records.pop();
  base.provenance.records.push({ dataset_id: "schools", vintage: "2024", sha256: "0".repeat(64) });
  const report = compareRuns(current, current, base);
  assert.equal(report.match, false);
  for (const warning of ["Different seeds", "pack files differ", "zones differs", "reference run did not", "open run did not"]) {
    assert.ok(report.changes.some(line => line.includes(warning)), warning);
  }
  assert.deepEqual(report.changedSources, ["jobs", "roads", "schools"]);
  delete base.run.run_key;
  delete base.provenance.records[0].sha256;
  const missing = compareRuns(current, current, base);
  assert.match(missing.changes.join(" "), /settings could not be compared/);
  assert.match(missing.changes.join(" "), /lacks a date or file checksum/);
});

test("comparison finds concurrent changes even when a different seed changes the run key", () => {
  const a = study("a"), b = study("b");
  a.run.feedback = { sample_shares: [0.25, 0.5], max_iterations: 4 };
  b.run.feedback = { max_iterations: 4, sample_shares: [0.25, 0.5] };
  assert.deepEqual(compareRuns(a, a, b).changes, []);
  b.run.feedback.sample_shares.reverse();
  b.run.run_key = "changed";
  b.run.seed = b.summary.seed = 0;
  a.run.include_private_schools = true;
  b.run.include_private_schools = false;
  b.run.constant_adjustment = { steps: 2 };
  b.run.run_options = { telecommute: { frequency: true } };
  const warnings = compareRuns(a, a, b).changes.join(" ");
  for (const check of [/Different seeds/, /feedback settings/, /private school/, /adjusting model constants/, /model options/]) {
    assert.match(warnings, check);
  }
});

test("comparison reads old daily demand by class and never changes the definition of assigned miles", () => {
  const s = { totals: { vehicle_miles_daily_assigned_inside_region: 321, vehicle_trips_daily: 99 } };
  assert.equal(dailyRoadDemand(s), null);
  assert.equal(allTrafficMiles(s), null);
  s.totals.vehicle_miles_per_person_inside_region_all_traffic = 0;
  assert.equal(allTrafficMiles(s), 321);
  const classes = [{ class: "auto", daily_vehicle_trips: 42.25 }, { class: "truck", daily_vehicle_trips: 7.25 }];
  s.external_and_trucks = { by_class: classes };
  assert.equal(dailyRoadDemand(s), 49.5);
  s.totals.road_demand_vehicle_trips_daily = 0;
  assert.equal(dailyRoadDemand(s), 0);
  s.totals.road_demand_vehicle_trips_daily = null;
  assert.equal(dailyRoadDemand(s), null);
  delete s.totals.road_demand_vehicle_trips_daily;
  for (const rows of [[], [...classes, classes[1]], [{ class: "truck" }],
    [{ class: "auto", daily_vehicle_trips: -1 }], [{ class: "auto", daily_vehicle_trips: "9" }]]) {
    s.external_and_trucks.by_class = rows;
    assert.equal(dailyRoadDemand(s), null);
  }
});

test("comparison refuses damaged or replaced runs and mismatched geographies", () => {
  const shown = study("open"), current = study("open"), base = study("reference");
  for (const [run, pattern] of [[current, /open run failed/], [base, /reference run failed/], [shown, /open run changed/]]) {
    const integrity = run.integrity;
    run.integrity = { verified: true, files: 0, results_sha256: "" };
    assert.throws(() => compareRuns(shown, current, base), pattern);
    run.integrity = integrity;
  }
  for (const change of [{ dir: "changed" }, { integrity: { ...verified, results_sha256: "0".repeat(64) } },
    { run: { ...current.run, build: "changed" } }]) {
    assert.throws(() => compareRuns(shown, { ...current, ...change }, base), /open run changed/);
  }
  assert.throws(() => compareRuns(shown, current, study("OPEN/")), /different run folder/);
  for (const counties of [[], ["33019"], ["33019", "33019"], ["50027", "33017"], ["invalid"]]) {
    const other = study("other");
    other.summary.region.counties = counties;
    assert.throws(() => compareRuns(shown, current, other), /county lists/);
  }
  base.run.counties = ["33019"];
  assert.throws(() => compareRuns(shown, current, base), /county lists/);
  base.run.counties = current.run.counties;
  base.summary.seed = 99;
  assert.throws(() => compareRuns(shown, current, base), /seed is missing or inconsistent/);
});

test("differences use open minus reference, full precision, percentage points and missing values", () => {
  assert.deepEqual(comparisonValues(1500, 1497, 0), ["1,500", "1,497", "−3"]);
  assert.deepEqual(comparisonValues(0.12, 0.15, 2, 100), ["12.00", "15.00", "+3.00"]);
  assert.deepEqual(comparisonValues(1.003, 1.002, 2), ["1.00", "1.00", "−0.001"]);
  assert.deepEqual(comparisonValues(10, 10 - 1e-11, 0), ["10", "10", "Down <0.01"]);
  assert.deepEqual(comparisonValues(0, 1e-8, 2, 100), ["0.00", "0.00", "Up <0.0001"]);
  assert.deepEqual(comparisonValues(0, 0.01, 0), ["0", "0", "+0.01"]);
  assert.deepEqual(comparisonValues(9, 9, 0), ["9", "9", "0"]);
  for (const missing of [Infinity, undefined, null, "0", NaN]) {
    assert.deepEqual(comparisonValues(0, missing, 2), ["0.00", "Unavailable", "Unavailable"]);
    assert.deepEqual(comparisonValues(missing, 42, 0), ["Unavailable", "42", "Unavailable"]);
  }
});

test("every period must have a measured gap at or below its own target", () => {
  const c = convergence();
  assert.match(convergenceMessage(c), /model converged/);
  const am = c.iterations.at(-1).assignment[1];
  for (const gap of [null, NaN, Infinity, -0.1, 0.0011]) {
    am.final_relative_gap = gap;
    assert.equal(metTarget(am, 0.001), false);
    assert.match(convergenceMessage(c), /did not meet every target \(AM\)/);
    assert.equal(assignmentLabel(c.iterations.at(-1), c.assignment_gap_targets), "4 of 5");
  }
  am.final_relative_gap = 0.0003;
  am.converged = false;
  assert.match(convergenceMessage(c), /did not meet every target \(AM\)/);
  c.iterations.at(-1).assignment.splice(1, 1);
  assert.match(convergenceMessage(c), /did not meet every target \(AM\)/);
});

test("rounding changes does not report a false zero or round a pass up to the stopping limit", () => {
  for (const [v, text] of [[0, "0.00"], [0.001, "<0.01"], [1.992, "1.99"], [1.99999, "<2"],
    [2, "2.00"], [2.005, "2.01"], [null, "Not measured"], [Infinity, "Not measured"], [-1, "Not measured"]]) {
    assert.equal(feedbackChange(v, 2), text);
  }
  assert.equal(feedbackChange(0.003, 0.004), "<0.004");
  assert.equal(feedbackChange(0.004, 0.004), "≥0.004");
});

test("an increase from zero has no relative change and a partial sample stays distinguishable", () => {
  const c = convergence();
  c.iterations.at(-1).volume_change_from_zero = true;
  assert.equal(verifiedConvergence(c), false);
  c.tested = c.converged = c.feedback_stable = false;
  c.iterations.at(-1).volume_change_percent = null;
  c.iterations.at(-1).converged = false;
  assert.match(convergenceMessage(c), /previous assignment had zero traffic/);
  assert.doesNotMatch(convergenceMessage(c), /too few|model converged/);
  assert.equal(samplePercent(0.25), "25");
  assert.equal(samplePercent(0.00001), "<0.01");
  assert.equal(samplePercent(0.99999), ">99.99");
  assert.equal(samplePercent(0.999), "99.9");
  assert.equal(samplePercent(1), "100");
});

test("feedback stability and a converged assignment are separate", () => {
  const c = convergence();
  c.converged = false;
  c.assignment_converged = false;
  assert.match(convergenceMessage(c), /did not meet every target/);
  c.assignment_converged = true;
  c.feedback_stable = false;
  c.iterations.at(-1).converged = false;
  c.iterations.at(-1).skim_change_percent = 2;
  assert.match(convergenceMessage(c), /at the iteration limit/);
  c.tested = false;
  assert.match(convergenceMessage(c), /too few/);
});

test("a success flag cannot substitute for measured changes between two full runs in one phase", () => {
  const c = convergence();
  assert.equal(verifiedConvergence(c), true);
  for (const change of [2, 4, Infinity, NaN, null, undefined, -0.01]) {
    for (const key of ["volume_change_percent", "skim_change_percent"]) {
      const copy = structuredClone(c);
      copy.iterations.at(-1)[key] = change;
      assert.equal(verifiedConvergence(copy), false, key + " " + change);
      assert.doesNotMatch(convergenceMessage(copy), /model converged|each changed by less/);
    }
  }
  for (const fault of [
    (c) => { c.iterations.shift(); },
    (c) => { c.iterations[0].sample_share = 0.25; },
    (c) => { c.iterations.at(-1).sample_share = 0.25; },
    (c) => { c.iterations.at(-1).phase = "adjusted constants"; },
    (c) => { c.iterations.at(-1).converged = false; },
    (c) => { c.iterations.at(-1).iterations_averaged = 3; },
    (c) => { c.full_population_iterations_averaged_in_link_volumes = 1; },
    (c) => { c.threshold_percent = Infinity; },
    (c) => { delete c.feedback_stable; },
    (c) => { c.feedback_stable = "true"; },
    (c) => { c.assignment_converged = "false"; },
    (c) => { c.iterations.at(-1).assignment[1].converged = "false"; },
  ]) {
    const copy = structuredClone(c);
    fault(copy);
    assert.equal(verifiedConvergence(copy), false, String(fault));
    assert.doesNotMatch(convergenceMessage(copy), /model converged/);
  }
  const adjusted = structuredClone(c);
  adjusted.iterations.forEach((it) => { it.phase = "adjusted constants"; });
  adjusted.iterations.unshift({ sample_share: 1, phase: "borrowed constants", iterations_averaged: 1 });
  assert.equal(verifiedConvergence(adjusted), true);
});

test("old results retain their original coverage and convergence basis", () => {
  const c = convergence();
  delete c.assignment_converged;
  delete c.assignment_gap_targets;
  assert.match(convergenceMessage(c), /did not record a combined check/);
  c.iterations.at(-1).assignment[3].converged = false;
  assert.match(convergenceMessage(c), /did not meet every target \(PM\)/);
  const s = { totals: {}, external_and_trucks: {} };
  assert.match(residentBasis(s), /excluding replacement/);
  s.totals.resident_miles_include_boundary_trips = true;
  assert.match(residentBasis(s), /including trips to the boundary/);
});

test("rounded ties never appear as an excess or a shortfall", () => {
  for (const delta of [0, 1e-9, -1e-9, 0.0499, -0.0499]) {
    assert.match(rampDifference(delta), /matches/);
  }
  assert.match(rampDifference(0.05), /0\.1 above/);
  assert.match(rampDifference(-1010.55), /1,010\.6 below/);
  assert.match(rampDifference(NaN), /unavailable/);
});

test("an older or incomplete verification record always carries a warning", () => {
  for (const integrity of [null, undefined, {}, { verified: false }, { verified: true }, { ...verified, files: 0 },
    { ...verified, files: 0.5 }, { ...verified, results_sha256: "a".repeat(63) }, { ...verified, verified: "true" }]) {
    const result = checkedFiles(integrity);
    assert.equal(result.verified, false);
    assert.match(result.problem, /Reopen the run/);
    const run = { integrity, model_status: "Uncalibrated.", summary: { convergence: convergence() } };
    assert.match(exportStatus(run), /could not be verified/);
  }
  assert.equal(checkedFiles(verified), verified);
  const mismatch = { verified: false, problem: "trips.csv differs" };
  assert.equal(checkedFiles(mismatch), mismatch);
});

test("a saved map carries a failed file check alongside its calibration status", () => {
  const run = { model_status: "Uncalibrated test run.", summary: { convergence: convergence() },
    integrity: verified };
  assert.equal(exportStatus(run), "Uncalibrated test run.");
  run.integrity = { verified: false, problem: "Changed trips.csv" };
  assert.match(exportStatus(run), /^Uncalibrated test run\. Saved files could not be verified\./);
  run.summary.convergence.tested = false;
  assert.match(exportStatus(run), /could not be verified.*did not demonstrate convergence/);
});

test("maps keep the status of the run and require five distinct measured targets", () => {
  const r = { model_status: "Borrowed coefficients.", summary: { convergence: convergence() }, integrity: verified };
  assert.equal(exportStatus(r), "Uncalibrated. Borrowed coefficients.");
  for (const fault of [
    (c) => { c.iterations.at(-1).assignment[0].period = "AM"; },
    (c) => { delete c.assignment_gap_targets.PM; },
    (c) => { c.assignment_gap_targets.EV = Infinity; },
    (c) => { c.iterations.at(-1).assignment.pop(); },
    (c) => { c.iterations.at(-1).assignment[0].final_relative_gap = null; },
    (c) => { c.feedback_stable = false; },
    (c) => { c.converged = false; },
    (c) => { c.tested = false; },
  ]) {
    const c = r.summary.convergence = convergence();
    fault(c);
    assert.equal(verifiedConvergence(c), false);
    assert.doesNotMatch(convergenceMessage(c), /model converged/);
    assert.match(exportStatus(r), /Uncalibrated.*did not demonstrate convergence/);
  }
  delete r.summary.convergence.assignment_converged;
  assert.match(exportStatus(r), /not recorded/);
});

test("map notes distinguish employment, primary commute flows, auxiliary vintages and road extracts", () => {
  const records = [
    ["lodes8-wac-ct-S000-JT00", "2024"], ["lodes8-wac-ct-S000-JT01", "2023"],
    ["lodes8-od-main-ct-JT01", "2023"], ["lodes8-od-aux-mi-JT01", "2021"],
    ["lodes8-od-aux-ak-JT01", "2016"], ["lodes8-od-aux-ri-JT01", "2023"],
    ["hpms-ct", "2025"], ["hpms-ct", "2025"],
  ].map(([dataset_id, vintage]) => ({ dataset_id, vintage }));
  const r = {
    summary: { population: { acs_year: 2024 }, lodes: {
      employment_job_type: "JT00", employment_states: ["Connecticut 2024"],
      commute_job_type: "JT01", commute_study_states: { states: ["Connecticut 2023"] },
    } },
    run: { data: { openstreetmap: { edits_up_to: "2026-11-15T21:22:28Z", neighbors: [{ edits_up_to: "2026-11-16T01:10:00Z" }] } } },
    provenance: { records },
  };
  assert.deepEqual(inputVintages(r), [
    ["Census ACS", "2020–2024"], ["LODES employment", "2024 all jobs (JT00)"],
    ["LODES commuting", "2023 primary jobs (JT01), auxiliary files AK 2016, MI 2021"],
    ["FHWA HPMS", "2025"], ["OpenStreetMap extracts", "2026-11-15, 2026-11-16"],
  ]);
  records.push({ dataset_id: "lodes8-od-main-ct-JT00", vintage: "2024" });
  assert.match(Object.fromEntries(inputVintages(r))["LODES commuting"], /2023 primary/);
  r.summary.external_and_trucks = { commuting: { basis: { earlier_states: [{ usps: "MI", year: 2020 }] } } };
  assert.equal(Object.fromEntries(inputVintages(r))["LODES commuting"], "2023 primary jobs (JT01), auxiliary files MI 2020");
  delete r.summary.external_and_trucks;
  delete r.summary.lodes;
  assert.match(Object.fromEntries(inputVintages(r))["LODES commuting"], /unconfirmed/);
  r.provenance.records = records.filter((x) => !x.dataset_id.endsWith("JT01"));
  assert.equal(Object.fromEntries(inputVintages(r))["LODES commuting"], "2024 all jobs (JT00)");
  assert.deepEqual(inputVintages({ summary: {}, run: {}, provenance: {} }), []);
});

test("a summary without its iterations is refused before any view is drawn", () => {
  const partial = { convergence: { converged: false, feedback_stable: false, assignment_converged: true } };
  for (const summary of [undefined, null, {}, partial, { convergence: { iterations: [] } }, { convergence: { iterations: "2" } }]) {
    assert.throws(() => requireIterations(summary), /no record of the run's iterations/);
  }
  assert.doesNotThrow(() => requireIterations({ convergence: { iterations: [{ iteration: 1 }] } }));
});

test("a comparison refuses either run without its iterations", () => {
  const partial = study("partial");
  delete partial.summary.convergence.iterations;
  const whole = study("whole");
  assert.throws(() => compareRuns(whole, whole, partial), /no record of the run's iterations/);
  assert.throws(() => compareRuns(partial, partial, whole), /no record of the run's iterations/);
  assert.doesNotThrow(() => compareRuns(whole, whole, study("other")));
});
