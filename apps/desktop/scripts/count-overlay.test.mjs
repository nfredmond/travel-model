import test from "node:test";
import assert from "node:assert/strict";
import { byMovement, lineMarker, signedError, siteWarnings } from "../src/count-overlay.ts";

// A bend with an extra vertex and a repeated start. A midpoint between
// endpoints would land off road. BA arrives in reverse order from Rust.
test("the count arrow lies on the segment and follows the supplied travel direction", () => {
  const points = [{ x: 0, y: 0 }, { x: 0, y: 0 }, { x: 5, y: 0 }, { x: 5, y: 15 }];
  assert.deepEqual(lineMarker(points), { x: 5, y: 5, angle: Math.PI / 2 });
  assert.deepEqual(lineMarker(points.reverse()), { x: 5, y: 5, angle: -Math.PI / 2 });
  assert.equal(lineMarker(points.slice(-2)), null);
});

test("opposite directions on the same road stay separate and a role mismatch fails closed", () => {
  const link = (link_id, direction, difference) => ({
    properties: { role: "calibration", link_id, direction, difference, modeled: 0 },
  });
  const features = [link(1, "AB", 1), link(1, "BA", -3), link(2, "total", 0), link(3, "AB", -2)];
  const layer = { role: "calibration", matched: 4, features };
  const groups = byMovement(layer, "calibration");
  assert.deepEqual(groups.get("AB").map(f => f.properties.link_id), [3, 1]);
  assert.deepEqual(groups.get("BA"), [features[1]]);
  assert.deepEqual(groups.get("total"), [features[2]]);
  assert.throws(() => byMovement(layer, "holdout"), /disagree/);
  features[0].properties.role = "holdout";
  assert.throws(() => byMovement(layer, "calibration"), /wrong role/);
});

test("tiny nonzero differences keep their sign and never show as exact matches", () => {
  assert.equal(signedError(0), "0");
  assert.equal(signedError(-0.00002), "−0.000020");
  assert.equal(signedError(0.000001), "+0.0000010");
  assert.equal(signedError(-1280.52), "−1,280.5");
});

test("site warnings keep zero demand, unknown access and possible count reuse distinct", () => {
  const p = { weekday_vehicles: 15, modeled: 0, boundary_station: 0, shares_boundary_way: true, assignable: null };
  const flags = siteWarnings(p);
  assert.equal(flags.length, 3);
  assert.match(flags[0], /No vehicles assigned/);
  assert.match(flags[1], /older study/);
  assert.match(flags[2], /Boundary station 0/);
  assert.deepEqual(siteWarnings({ ...p, modeled: 2, assignable: true, boundary_station: null }),
    ["This road shares an OpenStreetMap way with a boundary station. Check for prior use of the count."]);
  assert.equal(siteWarnings({ ...p, weekday_vehicles: 0, modeled: 0, assignable: true, boundary_station: null, shares_boundary_way: false }).length, 0);
});
