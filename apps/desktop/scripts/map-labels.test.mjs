import assert from "node:assert/strict";
import test from "node:test";
import { areas, covers, detailBounds, featureAnchor, interiorPoint, linkDirection, linkTraffic, ROAD_PERIODS, roadRatio, roadScales, roads, roadSearchKey, roadVehicles, routeLabel, scaleMiles } from "../src/map-labels.ts";

function ring(west, south, east, north) {
  return [[west, south], [east, south], [east, north], [west, north], [west, south]];
}
function feature(type, coordinates, properties) {
  return { type: "Feature", geometry: { type, coordinates }, properties };
}

test("labels avoid holes, stay on the larger island and handle the Aleutians", () => {
  const exterior = ring(0, 0, 10, 10);
  const hole = ring(2, 2, 8, 8);
  const [x, y] = interiorPoint([[exterior, hole], [ring(50, 50, 51, 51)]]);
  assert.ok(x > 0 && y > 0 && x < 10 && y < 10);
  assert.ok(x < 2 || x > 8 || y < 2 || y > 8);
  const [longitude, latitude] = interiorPoint([[ring(178, 50, -178, 53)]]);
  assert.equal(Math.abs(longitude), 180);
  assert.equal(latitude, 51.5);
  assert.equal(interiorPoint([[ring(5, 5, 5, 5)]]), null);
  assert.equal(interiorPoint([]), null);
});

test("a table selection marks the actual road or zone, even if its bounding box center misses", () => {
  const anchor = (type, points) => featureAnchor(feature(type, points, {}).geometry);
  // The U-shaped road encloses [4,4] on three sides. The ring belongs on the north leg.
  assert.deepEqual(anchor("LineString", [[0,0], [0,8], [8,8], [8,0]]), [4,8]);
  assert.deepEqual(anchor("LineString", [[179,52], [-179,52]]), [180,52]);
  assert.equal(anchor("LineString", [[0,0]]), null);
  assert.equal(anchor("LineString", [[0,0], [NaN,2]]), null);
  const doughnut = [ring(0, 0, 10, 10), ring(2, 2, 8, 8)];
  const [x,y] = anchor("Polygon", doughnut);
  assert.ok(x < 2 || x > 8 || y < 2 || y > 8);
  assert.deepEqual(anchor("MultiPolygon", [doughnut, [ring(20,20,21,21)]]), [x,y]);
  assert.equal(anchor("Polygon", []), null);
});

test("county identifiers retain leading zeroes and distinguish names across states", () => {
  const piece = [ring(-121, 39, -120, 40)];
  const codes = { "06": "CA", "05": "AR" };
  const data = { features: [
    feature("Polygon", piece, { geoid: "06057", name: "Nevada County" }),
    feature("MultiPolygon", [piece], { geoid: "05099", name: "Nevada County" }),
    feature("Polygon", piece, { geoid: "06" }),
    feature("Point", [0, 0], { geoid: "00000", name: "Missing" }),
    feature("Polygon", piece, { name: "Unidentified" }),
  ] };
  assert.deepEqual(areas(data, "county", codes).map((l) => [l.id, l.text]),
    [["06057", "Nevada, CA"], ["05099", "Nevada, AR"]]);
  assert.equal(areas(data, "state", codes)[0].text, "CA");
  assert.deepEqual(areas(null, "state", codes), []);
});

test("road labels use an actual segment, prefer route numbers and keep the busiest example", () => {
  const line = (xy, props) => feature("LineString", xy, props);
  const labels = roads({ features: [
    line([[1, 2], [1.001, 2]], { ref: "I 84", name: "Other", daily_volume: 500 }),
    line([[1.01, 2], [1.014, 2]], { ref: "I 84", daily_volume: 600 }),
    line([[179, 51], [-179, 51]], { name: "Island Road", daily_volume: 50000 }),
    line([[0, 0], [1, 1]], { name: " " }),
    line([[1, 1]], { ref: "Incomplete" }),
    line([[NaN, NaN], [0, 0]], { ref: "Invalid" }),
  ] });
  assert.deepEqual(labels.map((l) => [l.text, l.kind]), [["I-84", "route"], ["Island Road", "street"]]);
  assert.deepEqual(labels[0].at, [1.012, 2]);
  assert.equal(labels[0].rank, 600);
  assert.deepEqual(labels[1].at, [180, 51]);
});

test("detail requests cover small pans and reject unbounded, inverted or invalid viewports", () => {
  const box = detailBounds([-120, 36, -116, 38]);
  assert.deepEqual(box, [-121, 35.5, -115, 38.5]);
  assert.ok(covers(box, [-121, 36, -117, 38]));
  assert.ok(!covers(box, [-120, 36, -114.99, 38]));
  assert.deepEqual(detailBounds([178, 50, 182, 52]), [177, 49.5, 183, 52.5]);
  for (const bad of [[0, 0, 12, 1], [0, 0, 1, 9], [2, 1, 1, 2], [1, 0, 2, 0], [0, 1, 1, Infinity], [0, 90, 1, 91]]) {
    assert.equal(detailBounds(bad), null);
  }
});

test("the scale never promises more distance than the available pixels", () => {
  for (const [available, expected] of [[0.021, 0.02], [1.98, 1], [2, 2], [5, 5], [9.99, 5], [10, 10], [500, 500]]) {
    assert.equal(scaleMiles(available), expected);
  }
  for (const bad of [0, -1, Infinity, NaN]) assert.equal(scaleMiles(bad), null);
});

test("common route spellings and diacritics match local road labels", () => {
  for (const spelling of ["I-84", "I84", "Interstate 84", " i 84 "]) {
    assert.equal(roadSearchKey(spelling), roadSearchKey("I 84"));
  }
  assert.equal(roadSearchKey("U.S. 6"), roadSearchKey("US-6"));
  assert.equal(roadSearchKey("San José Road"), roadSearchKey("San Jose Road"));
  assert.notEqual(roadSearchKey("I-84"), roadSearchKey("CA 84"));
});

test("route labels preserve concurrent routes without repeated interstate names", () => {
  assert.equal(routeLabel("CT 169;CT 171"), "CT 169 / CT 171");
  assert.equal(routeLabel("I 84; I-84; I84;US 6;"), "I-84 / US 6");
  assert.equal(routeLabel("Indian Hill Road"), "Indian Hill Road");
  assert.equal(routeLabel(null), "");
});

test("period breaks use the busiest complete period, independent of the daily scale", () => {
  const rows = [10, 0].map((n) => {
    const properties = { daily_volume: n * 15, max_voc: 1.5 };
    for (const [i, id] of ["EA", "AM", "MD", "PM", "EV"].entries()) {
      properties["volume_" + id] = (i + 1) * n;
      properties["voc_" + id] = i / 2;
    }
    return { properties };
  });
  const all = roadScales(rows);
  assert.deepEqual([...all.available], ["DAY", "EA", "AM", "MD", "PM", "EV"]);
  assert.equal(all.daily, 150);
  assert.equal(all.byPeriod, 50);
  for (const bad of [undefined, null, "", -1, Infinity, NaN, "0", true]) {
    const damaged = structuredClone(rows);
    damaged[1].properties.voc_EV = bad;
    damaged[0].properties.volume_AM = bad;
    const scales = roadScales(damaged);
    assert.deepEqual([...scales.available], ["DAY", "EA", "MD", "PM"]);
    assert.equal(scales.byPeriod, 40);
  }
  assert.deepEqual([...roadScales([{ properties: { daily_volume: 0, max_voc: 0 } }]).available], ["DAY"]);
  assert.equal(roadScales([]).available.size, 0);
});

test("link detail uses the chosen period, keeps the direction from the file and never infers it from flow", () => {
  const [day, , am] = ROAD_PERIODS;
  const p = { daily_volume: 23215, daily_ba: 0, max_voc: 1.1, volume_AM: 5916, voc_AM: 0.7099 };
  assert.match(linkTraffic({ ...p, two_way: true }, day), /23,215 vehicles in both directions combined.*1[.]10/);
  assert.match(linkTraffic({ ...p, two_way: false }, am), /Morning peak [(]AM[)] total is 5,916 vehicles on this one-way link.*0[.]71/);
  assert.equal(linkDirection(false), "One-way");
  assert.equal(linkDirection(true), "Two-way");
  for (const value of [undefined, 0, "true", null]) {
    assert.equal(linkDirection(value), "Unknown");
    assert.match(linkTraffic({ ...p, two_way: value }, am), /5,916 vehicles on this link/);
  }
  assert.match(linkTraffic({ volume_AM: null }, am), /total is unavailable.*ratio is unavailable/);
});

test("road values stay on the correct side of zero and capacity after rounding", () => {
  for (const [value, expected] of [
    [0, "0.00"], [0.000003, "<0.01"], [0.009, "<0.01"], [0.01, "0.01"],
    [0.2499, "<0.25"], [0.25, "0.25"], [0.4999, "<0.50"], [0.74999, "<0.75"],
    [0.999999, "<1.00"], [1, "1.00"], [1.000003, ">1.00"], [1.006, "1.01"],
    [Infinity, "Unavailable"], [-1, "Unavailable"],
  ]) assert.equal(roadRatio(value), expected);
  for (const [value, expected] of [[0, "0"], [0.001, "<1"], [0.99, "<1"], [1, "1"], [1999.9, "2,000"], [NaN, "Unavailable"]]) {
    assert.equal(roadVehicles(value), expected);
  }
});
