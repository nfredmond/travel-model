import assert from "node:assert/strict";
import test from "node:test";
import { assignmentExclusions, boundaryExposure, countyJobs, fitNotes, fitLine, gapCoverage, pairNumber, pairSelection, throughShortfall, zeroMismatch } from "../src/evidence.ts";
import { missingTerms } from "../src/dom.ts";
import { filterCounties } from "../src/map-labels.ts";

test("a publisher credit alone cannot resolve missing data terms", () => {
  const files = [
    { title: "Rail", license: "not stated", attribution: "Rail Authority" },
    { title: "Bus", license: "  " },
    { title: "Ferry", license: "feed_license in the feed's feed_info.txt: " },
    { title: "Rapid", license: "license named in the Mobility Database catalog:  ; feed_license in the feed's feed_info.txt:  " },
    { title: "HPMS", license: "No terms stated: the feature service's copyright and license fields are empty." },
    { title: "Census", license: "Public domain. No license is required; credit requested." },
    { title: "Roads", license: "Open Database License" },
    { title: "Stops", license: "license named in the Mobility Database catalog: https://example.org/" },
  ];
  assert.deepEqual(missingTerms(files), ["Rail", "Bus", "Ferry", "Rapid", "HPMS"]);
  assert.deepEqual(missingTerms([]), []);
});

const flows = {
  resident_jobs_inside: 60, resident_jobs_outside: 40, jobs_held_by_nonresidents: 20,
  basis: { study_year: 2024, outbound_read: true, missing_states: ["NV"],
    earlier_states: [{ usps: "OR", year: 2021, jobs_from_region: 4 }, { usps: "KY", year: 2019, jobs_from_region: 0 }] },
  unrouted_vehicle_trips: 2.8,
};

test("a shortfall in through crossings can remain even when some trips pass through", () => {
  const onePair = { target_ends: 121, paired_ends: 21 };
  assert.equal(throughShortfall(onePair), 100);
  assert.equal(throughShortfall({ ...onePair, paired_ends: 0 }), 121);
  assert.equal(throughShortfall({ ...onePair, paired_ends: 120.99999999999999 }), null);
  assert.equal(throughShortfall({ target_ends: 0, paired_ends: 0 }), null);
  assert.equal(throughShortfall(null), null);
});

test("two letters search the state only, while county names and codes remain searchable", () => {
  const counties = [
    { name: "Caledonia County, VT", geoid: "50005" },
    { name: "Los Angeles County, CA", geoid: "06037" },
    { name: "Doña Ana County, NM", geoid: "35013" },
    { name: null, geoid: "09001" },
  ];
  const codes = query => filterCounties(counties, query).map(c => c.geoid);
  assert.deepEqual(codes(" ca "), ["06037"]);
  assert.deepEqual(codes("VT"), ["50005"]);
  assert.deepEqual(codes("OR"), []);
  assert.deepEqual(codes("Caled"), ["50005"]);
  assert.deepEqual(codes("Dona Ana"), ["35013"]);
  assert.deepEqual(codes("09001"), ["09001"]);
  assert.deepEqual(codes(""), counties.map(c => c.geoid));
});

test("outside counties use directional totals and preserve a missing workplace file", () => {
  const rows = [
    { geoid: "06001", name: null, resident_jobs_there: 36, workplace_year: 2024, local_jobs_held_by_their_residents: 8 },
    { geoid: "41001", name: "Baker County, OR", resident_jobs_there: 4, workplace_year: 2021, local_jobs_held_by_their_residents: 0 },
    { geoid: "32001", name: null, resident_jobs_there: null, workplace_year: null, local_jobs_held_by_their_residents: 12 },
  ];
  const source = { ...flows, basis: { ...flows.basis, job_type: "JT01" }, outside_counties: { gazetteer_year: 2026, rows } };
  const result = countyJobs({ commuting: source });
  assert.deepEqual(result.rows.map(r => [r.geoid, r.workplace_year, r.outShare, r.inShare]),
    [["06001", 2024, 0.9, 0.4], ["41001", 2021, 0.1, 0], ["32001", null, null, 0.6]]);
  assert.equal(result.namesYear, 2026);
  assert.equal(result.year, 2024);
  assert.equal(countyJobs({ commuting: flows }), null);
  for (const changed of [{ resident_jobs_outside: 36 }, { jobs_held_by_nonresidents: 0 },
    { basis: { ...source.basis, outbound_read: false } }, { basis: { ...source.basis, job_type: "JT00" } },
    { outside_counties: { rows: [rows[0], rows[1], { ...rows[2], geoid: rows[0].geoid }] } }]) {
    assert.equal(countyJobs({ commuting: { ...source, ...changed } }), null);
  }
  const noOut = countyJobs({ commuting: { ...source, resident_jobs_outside: 0, jobs_held_by_nonresidents: 12,
    outside_counties: { rows: [rows[2]] } } });
  assert.equal(noOut.rows[0].outShare, null);
  assert.equal(noOut.rows[0].inShare, 1);
});

test("a road with positive counts and no assigned vehicles stays distinct from missing or rounded values", () => {
  assert.equal(zeroMismatch({ modeled: 0, weekday_vehicles: 112 }), "no-flow");
  assert.equal(zeroMismatch({ modeled: 9, weekday_vehicles: 0 }), "no-counted-vehicles");
  for (const modeled of [null, 0.001, 12]) assert.equal(zeroMismatch({ modeled, weekday_vehicles: 12 }), null);
  for (const modeled of [null, 0]) assert.equal(zeroMismatch({ modeled, weekday_vehicles: 0 }), null);
});

test("exclusion notice counts roads and observations without repeating class totals", () => {
  const two = { road_class: null, unassignable_links: 1, unassignable_observations: 2 };
  const one = { road_class: null, unassignable_links: 1, unassignable_observations: 1 };
  assert.equal(assignmentExclusions([]), "");
  assert.match(assignmentExclusions([one]), /1 counted road\. .*1 observation there/);
  assert.match(assignmentExclusions([two, { ...two, road_class: "collector" }, one]),
    /2 counted roads\. .*3 observations there/);
});

test("paired review requires distinct seeds and both settings for each seed", () => {
  const a = { seed: 0 }, b = { seed: 0, constants_adjusted: true };
  const c = { seed: 7, constants_adjusted: false }, d = { seed: 7, constants_adjusted: true };
  for (const invalid of [[], [a], [a, b], [a, b, c], [a, b, c, c], [d, a, b, d],
    [a, b, c, d, {}], [a, b, c, d, { seed: 2 ** 54 }]]) assert.equal(pairSelection(invalid).ready, false);
  assert.equal(pairSelection([b, c, a, d]).ready, true);
  assert.match(pairSelection([a, b, c, d], 6).text, /2 other listed runs.*not selected/);
  assert.match(pairSelection([a, b, c, d], 5).text, /1 other listed run .*was not selected/);
  assert.doesNotMatch(pairSelection([a, b, c, d], 4).text, /not selected/);
  assert.match(pairSelection([a, b, c]).text, /7 \(adjusted\)/);
  assert.match(pairSelection([b, d, c]).text, /0 \(borrowed\)/);
});

test("paired results preserve the direction of changes smaller than the displayed precision", () => {
  assert.equal(pairNumber(.0002, true), "+0.00020");
  assert.equal(pairNumber(-.0002, true), "−0.00020");
  assert.equal(pairNumber(-0, true), "0.000");
  assert.equal(pairNumber(null, true), "n/a");
  assert.equal(pairNumber(1200.75, true), "+1,200.750");
});

test("unavailable target changes cannot support a favorable comparison", () => {
  const targets = Array.from({ length: 11 }, () => ({ paired: 0 }));
  assert.match(gapCoverage(targets, 2), /No target changes are available/);
  targets[0].paired = 1;
  assert.match(gapCoverage(targets, 2), /21 of 22/);
  assert.equal(gapCoverage(targets.map(() => ({ paired: 2 })), 2), "");
});

test("resident and workplace denominators differ and keep source gaps", () => {
  const result = boundaryExposure({ commuting: flows, stations: 20, stations_with_hpms_count: 7 });
  assert.deepEqual(result.residents, { numerator: 40, denominator: 100, fraction: .4 });
  assert.deepEqual(result.jobs, { numerator: 20, denominator: 80, fraction: .25 });
  assert.deepEqual(result.missing, ["NV"]);
  assert.deepEqual(result.older, [flows.basis.earlier_states[0]]);
  assert.deepEqual(result.counted, { counted: 7, stations: 20 });
  assert.equal(result.unrouted, 2.8);
});

test("flag zero modeled through trips only with a positive boundary volume and explicit zero", () => {
  const study = {
    stations: 3, stations_with_hpms_count: 2, station_daily_volume: 1250,
    through_vehicle_trips: 0, nonwork_crossing_vehicle_trips: 410.25, truck_trips_crossing_edge: 200,
  };
  const result = boundaryExposure(study);
  assert.equal(result.noThrough, true);
  assert.equal(result.through, 0);
  assert.equal(result.nonwork, 410.25);
  assert.equal(result.trucks, 200);
  for (const value of [undefined, null, NaN, -1, Infinity]) {
    const missing = boundaryExposure({ ...study, through_vehicle_trips: value });
    assert.equal(missing.through, null);
    assert.equal(missing.noThrough, false);
  }
  for (const change of [{ stations: 0 }, { stations: undefined }, { station_daily_volume: 0 },
    { station_daily_volume: undefined }, { through_vehicle_trips: 0.0001 }]) {
    assert.equal(boundaryExposure({ ...study, ...change }).noThrough, false);
  }
  assert.equal(boundaryExposure({}).nonwork, null);
  assert.equal(boundaryExposure({}).stationVolume, null);
});

test("missing files and empty or invalid denominators do not imply zero exposure", () => {
  for (const data of [null, {}, { commuting: {} }, { commuting: { ...flows, basis: undefined } },
    { commuting: { ...flows, resident_jobs_inside: 0, resident_jobs_outside: 0, jobs_held_by_nonresidents: 0 } },
    { commuting: { ...flows, resident_jobs_inside: NaN } }]) {
    const b = boundaryExposure(data);
    assert.equal(b.residents, null);
    assert.equal(b.jobs, null);
  }
  const b = boundaryExposure({ commuting: { ...flows, basis: { ...flows.basis, outbound_read: false } } });
  assert.equal(b.residents, null);
  assert.equal(b.jobs.fraction, .25);
  assert.equal(boundaryExposure({ commuting: { ...flows, resident_jobs_outside: 0 } }).residents.fraction, 0);
});

test("feedback losses, observed zeros and widening errors stay visible", () => {
  const first = { state: "within", difference: -.2, target: 5 };
  const last = { state: "outside", difference: -5, zero_model: true, target: 5 };
  const notes = fitNotes(last, first, first);
  assert.equal(notes.length, 3);
  assert.match(notes.join(" "), /after feedback/);
  assert.match(notes.join(" "), /Farther/);
  assert.deepEqual(fitNotes({ ...last, state: "unavailable", reason: "Missing source." }, first, first), ["Missing source."]);
  assert.equal(fitNotes({ ...first, target: 0 }, first, first).length, 1);
  assert.equal(fitNotes({ ...first, difference: .1 }, first, last).length, 0);
  assert.match(fitLine({ within: 0, outside: 0, unavailable: 11 }), /11 unavailable/);
});
