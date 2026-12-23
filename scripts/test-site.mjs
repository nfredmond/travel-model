// Static preview checks. Run with node --test scripts/test-site.mjs.
// The map's asynchronous image requests are resolved in deliberately
// different orders. Browser checks cover layout, focus and the real assets.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

const file = name => readFileSync(new URL("../apps/site/" + name, import.meta.url));
const html = file("index.html").toString();
const js = file("site.js").toString();
const assets = [...html.matchAll(/(?:href|src)="([^"]+)"/g)].map(m => m[1]);

test("anchors, image descriptions and release-only downloads", () => {
  const ids = [...html.matchAll(/ id="([^"]+)"/g)].map(m => m[1]);
  assert.equal(new Set(ids).size, ids.length);
  for (const ref of assets) {
    if (ref.startsWith("#")) assert.ok(ids.includes(ref.slice(1)), ref);
    else if (!ref.startsWith("https://")) assert.ok(file(ref).length, ref);
  }
  for (const [tag] of html.matchAll(/<img\b[^>]*>/g)) {
    for (const key of ["width", "height", "alt"]) assert.ok(tag.includes(key + '="'), tag);
  }
  const root = "https://github.com/nfredmond/travel-model/releases/download/v0.1.0/";
  assert.deepEqual(new Set(assets.filter(url => url.includes("/releases/download/"))), new Set([
    "travel-model_0.1.0_x64-setup.exe", "travel-model_0.1.0_x64_portable.zip",
    "travel-model_0.1.0_x64_en-US.msi", "SHA256SUMS.txt",
  ].map(name => root + name)));
  assert.match(html, /unsigned prerelease/i);
  assert.match(html, /uncalibrated/i);
  assert.match(html, /openstreetmap\.org\/copyright/);
});

test("all three published 2025 HPMS comparisons use the same signed scale", () => {
  const stats = [...html.matchAll(/<div class="compare-row">([\s\S]*?)<b>([^<]*)<\/b>/g)];
  const expected = [[65, 542167, 441553], [253, 1271837, 1188302], [372, 2511730, 3002487]];
  assert.equal(stats.length, expected.length);
  expected.forEach(([sections, counted, modeled], i) => {
    const [, row, label] = stats[i];
    const pct = Math.round(1000 * (modeled / counted - 1)) / 10;
    assert.ok(row.includes(sections + " sections"));
    assert.ok(row.includes(pct < 0 ? 'class="below"' : 'class="above"'));
    assert.equal(Number(row.match(/--length:([.0-9]+)%/)[1]), 2 * Math.abs(pct));
    assert.equal(Number(label.replace("−", "-").replace("%", "")), pct);
  });
});

function mapControls() {
  const requests = [];
  class Image { constructor() { requests.push(this); } }
  const events = {};
  const listen = (k, fn) => { events[k] = fn; };
  const retry = { addEventListener: listen };
  const radio = { value: "daily_volume", focus() { document.activeElement = radio; } };
  const ticks = Array.from({ length: 4 }, () => ({}));
  const figure = { setAttribute(k, v) { this[k] = v; } };
  const nodes = {
    "#periods": { hidden: true, addEventListener: listen, querySelector: () => radio },
    "#traffic": { style: {}, closest: () => figure },
    "#key": { querySelectorAll: () => ticks },
    "#map-error": { querySelector: () => retry, contains: el => el === retry },
    "#map-status": {}, "#units": {},
  };
  const document = { querySelector: k => nodes[k] };
  runInNewContext(js, { document, Image, window: { addEventListener: listen } });
  return {
    map: nodes["#traffic"], warning: nodes["#map-error"], legend: nodes["#key"], figure, radio,
    text: () => [nodes["#units"].textContent, ...ticks.map(t => t.textContent)],
    requests, document, retry, events,
    choose(period) { radio.value = period; events.change(); return requests.at(-1); },
  };
}

test("a late load or failure cannot replace the active map, caption or breaks", () => {
  const c = mapControls();
  c.requests[0].onload();
  const daily = ["Vehicles per weekday", ">0", "1,500", "5,000", "10,000+"];
  assert.deepEqual(c.text(), daily);
  const early = c.choose("volume_AM");
  const last = c.choose("volume_PM");
  assert.deepEqual(c.text(), daily);
  last.onload();
  early.onerror();
  early.onload();
  assert.ok(c.warning.hidden);
  assert.equal(c.map.src, "volume_PM.webp");
  assert.deepEqual(c.text(), ["Vehicles per afternoon peak period", ">0", "300", "1,000", "2,000+"]);
  c.radio.value = "daily_volume";
  c.events.pageshow({ persisted: true });
  c.requests.at(-1).onload();
  assert.deepEqual(c.text(), daily);
  for (const request of c.requests) assert.equal(file(request.src).toString("ascii", 8, 12), "WEBP");
});

test("failed images hide the previous legend and retry restores keyboard focus", () => {
  const c = mapControls();
  c.requests[0].onload();
  c.choose("volume_AM").onerror();
  assert.equal(c.warning.hidden, false);
  assert.equal(c.legend.hidden, true);
  assert.equal(c.map.style.visibility, "hidden");
  c.document.activeElement = c.retry;
  c.events.click();
  c.requests.at(-1).onload();
  assert.equal(c.document.activeElement, c.radio);
  assert.equal(c.map.src, "volume_AM.webp");
  assert.equal(c.legend.hidden, false);
  assert.equal(c.warning.hidden, true);
  assert.equal(c.figure["aria-busy"], "false");
});
