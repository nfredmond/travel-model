import assert from "node:assert/strict";
import test from "node:test";
import { boundaryExposure, fitNotes, fitLine } from "../src/evidence.ts";

const flows = {
  resident_jobs_inside: 60, resident_jobs_outside: 40, jobs_held_by_nonresidents: 20,
  basis: { study_year: 2024, outbound_read: true, missing_states: ["NV"],
    earlier_states: [{ usps: "OR", year: 2021, jobs_from_region: 4 }, { usps: "KY", year: 2019, jobs_from_region: 0 }] },
  unrouted_vehicle_trips: 2.8,
};

test("resident and workplace denominators differ and keep source gaps", () => {
  const result = boundaryExposure({ commuting: flows, stations: 20, stations_with_hpms_count: 7 });
  assert.deepEqual(result.residents, { numerator: 40, denominator: 100, fraction: .4 });
  assert.deepEqual(result.jobs, { numerator: 20, denominator: 80, fraction: .25 });
  assert.deepEqual(result.missing, ["NV"]);
  assert.deepEqual(result.older, [flows.basis.earlier_states[0]]);
  assert.deepEqual(result.counted, { counted: 7, stations: 20 });
  assert.equal(result.unrouted, 2.8);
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
