// The Maps view of the results screen: one map that shows road links by
// volume or zones by a measure, its legend, a way to save it as an image,
// and a table of the same numbers, so the map is never the only way to read
// a result. Everything comes from three files in the run folder:
// results/link_volumes.geojson, inputs/zones.geojson, and
// results/zone_summary.csv.

import { call, type GeoJSON, type LayerFile, type RunResults } from "./api";
import { reviewMap } from "./count-map";
import type { CountLayer } from "./count-overlay";
import { exportStatus, inputVintages } from "./diagnostics";
import { bytes, count, el, fill, fixed, headRow, plural, scrollTable, utcMinute } from "./dom";
import { bboxOf } from "./map";
import { featureAnchor, linkDirection, linkTraffic, ROAD_PERIODS, roadRatio, roadScales, roadSearchKey, roadVehicles, routeLabel, type RoadPeriod } from "./map-labels";
import { ResultMap, swatchCanvas, type LegendEntry, type MapView, type Picked } from "./resultmap";

type Props = Record<string, unknown>;
type Feature = { properties: Props; geometry: { type: string; coordinates: unknown } };

/** One zone: the row of zone_summary.csv as numbers, with the zone's land area from zones.geojson. */
interface Zone {
  id: number;
  geoid: string;
  acres: number | null;
  n: Record<string, number | null>;
}

interface Measure {
  id: string;
  group: "Roads" | "Zones";
  /** In the list of measures and as the legend's title. */
  label: string;
  /** What the number is and which file it comes from. */
  note: string;
  kind: "links" | "zones";
  property?: "daily_volume" | "max_voc";
  value?: (z: Zone) => number | null;
  format: (v: number) => string;
  /** Decimals `format` shows; class breaks are rounded to them, so a legend label is the break itself. */
  decimals: number;
  /** The words for one feature's value, for example `24,131 vehicles a day`. */
  phrase: (v: number) => string;
  /** Why a zone has no value. */
  noValue?: string;
}

const per = (a: number | null, b: number | null): number | null => (a === null || b === null || !(b > 0) ? null : a / b);
const pct = (v: number | null): number | null => (v === null ? null : 100 * v);

const MODES: [string, string][] = [
  ["drive_alone", "driving alone"],
  ["shared_ride", "shared ride"],
  ["walk", "walking"],
  ["bike", "bicycle"],
  ["transit", "transit"],
  ["ride_hail", "taxi or ride-hail"],
];

const MEASURES: Measure[] = [
  {
    id: "daily_volume",
    group: "Roads",
    label: "Traffic volume on each road link",
    note: "Totals combine both directions on two-way links. A divided road can have separate one-way links.",
    kind: "links",
    property: "daily_volume",
    format: count,
    decimals: 0,
    phrase: (v) => `${roadVehicles(v)} vehicles`,
  },
  {
    id: "max_voc",
    group: "Roads",
    label: "Volume-to-capacity ratio on each road link",
    note: "The model divides passenger car equivalents by the capacity for that period. A ratio of 1.00 means traffic equals modeled capacity.",
    kind: "links",
    property: "max_voc",
    format: roadRatio,
    decimals: 2,
    phrase: (v) => `highest volume-to-capacity ratio ${roadRatio(v)}`,
  },
  {
    id: "households_per_acre",
    group: "Zones",
    label: "Households per acre of land",
    note: "Households in each zone (results/zone_summary.csv) divided by the zone's land acres (inputs/zones.geojson). Each group quarters resident counts as a one-person household.",
    kind: "zones",
    value: (z) => per(z.n.households, z.acres),
    format: (v) => fixed(v, 2),
    decimals: 2,
    phrase: (v) => `${fixed(v, 2)} households per acre`,
    noValue: "No land area recorded",
  },
  {
    id: "persons_per_acre",
    group: "Zones",
    label: "Persons per acre of land",
    note: "Persons living in each zone (results/zone_summary.csv) divided by the zone's land acres (inputs/zones.geojson).",
    kind: "zones",
    value: (z) => per(z.n.persons, z.acres),
    format: (v) => fixed(v, 2),
    decimals: 2,
    phrase: (v) => `${fixed(v, 2)} persons per acre`,
    noValue: "No land area recorded",
  },
  {
    id: "jobs_per_acre",
    group: "Zones",
    label: "Jobs per acre of land",
    note: "Jobs in each zone, from LODES by way of the land-use table (jobs in results/zone_summary.csv), divided by the zone's land acres (inputs/zones.geojson).",
    kind: "zones",
    value: (z) => per(z.n.jobs, z.acres),
    format: (v) => fixed(v, 2),
    decimals: 2,
    phrase: (v) => `${fixed(v, 2)} jobs per acre`,
    noValue: "No land area recorded",
  },
  {
    id: "vehicles_per_household",
    group: "Zones",
    label: "Vehicles per household",
    note: "The mean number of vehicles the model gives the households living in each zone (vehicles_per_household in results/zone_summary.csv).",
    kind: "zones",
    value: (z) => z.n.vehicles_per_household,
    format: (v) => fixed(v, 2),
    decimals: 2,
    phrase: (v) => `${fixed(v, 2)} vehicles per household`,
    noValue: "No households",
  },
  {
    id: "trips_per_acre",
    group: "Zones",
    label: "Person trips starting in the zone, per acre of land",
    note: "Daily person trips that start in each zone, by any mode (trips_produced in results/zone_summary.csv), divided by the zone's land acres (inputs/zones.geojson).",
    kind: "zones",
    value: (z) => per(z.n.trips_produced, z.acres),
    format: (v) => fixed(v, 1),
    decimals: 1,
    phrase: (v) => `${fixed(v, 1)} person trips per acre start here`,
    noValue: "No land area recorded",
  },
  {
    id: "average_trip_miles",
    group: "Zones",
    label: "Average length of trips starting in the zone, miles",
    note: "The mean road distance of person trips that start in each zone, in miles (average_trip_miles in results/zone_summary.csv).",
    kind: "zones",
    value: (z) => z.n.average_trip_miles,
    format: (v) => fixed(v, 1),
    decimals: 1,
    phrase: (v) => `trips starting here average ${fixed(v, 1)} miles`,
    noValue: "No trips start here",
  },
  ...MODES.map(
    ([key, words]): Measure => ({
      id: `share_${key}`,
      group: "Zones",
      label: `Share of trips starting in the zone by ${words}, percent`,
      note: `Of the person trips that start in each zone, the percent made by ${words} (share_${key} in results/zone_summary.csv).`,
      kind: "zones",
      value: (z) => pct(z.n[`share_${key}`]),
      format: (v) => fixed(v, 1),
      decimals: 1,
      phrase: (v) => `${fixed(v, 1)} percent of trips starting here are by ${words}`,
      noValue: "No trips start here",
    }),
  ),
];

function roadMeasure(m: Measure, period: RoadPeriod): Measure {
  const daily = period.id === "DAY";
  if (m.property === "daily_volume") {
    const label = daily ? "Vehicles per day on each road link" : `${period.label} vehicles per link`;
    const note = daily ? "Daily traffic sums all five periods." : "Each link shows the total for the period. All five periods use the same scale.";
    return { ...m, label, note: note + " " + m.note };
  }
  const label = daily ? "Highest daily volume-to-capacity ratio" : `${period.label} volume-to-capacity ratio`;
  const note = daily ? "Each link shows its highest ratio across directions and periods." : "Each link shows its highest directional ratio for this period.";
  return { ...m, label, note: note + " " + m.note };
}

/** Columns of the zone table: the file's column, its heading, and its decimals (-1 for text). */
const ZONE_COLUMNS: [string, string, number][] = [
  ["households", "Households", 0],
  ["persons", "Persons", 0],
  ["jobs", "Jobs", 0],
  ["vehicles_per_household", "Vehicles per household", 2],
  ["resident_workers", "Workers living here", 0],
  ["workers_placed", "Workers placed here", 0],
  ["jobs_minus_workers_placed", "Jobs minus workers placed", 0],
  ["students_placed", "Students placed here", 0],
  ["trips_produced", "Person trips starting here", 0],
  ["trips_attracted", "Person trips ending here", 0],
  ["average_trip_miles", "Average trip miles", 1],
];

/** Lower bounds of classes 2 to 5 for road volumes: round numbers under the largest volume. */
export function volumeBreaks(max: number): number[] {
  if (!(max >= 20)) return [1, 2, 5, 10];
  const series = [1, 2.5, 5];
  const all: number[] = [];
  for (let e = -2; e <= 9; e++) for (const m of series) all.push(m * 10 ** e);
  // The top class starts at the largest round number at or under half the maximum.
  const top = all.filter((v) => v <= max * 0.5 + 1e-9).pop() ?? all[0];
  const i = all.indexOf(top);
  return all.slice(Math.max(0, i - 3), i + 1);
}

function round2(v: number): number {
  if (v === 0) return 0;
  const p = 10 ** (1 - Math.floor(Math.log10(Math.abs(v))));
  return Math.round(v * p) / p;
}

/**
 * Up to four breaks at the 20th, 40th, 60th, and 80th percentiles, rounded
 * to two digits and to the decimals the legend shows, without repeats.
 */
export function quantileBreaks(values: number[], decimals: number): number[] {
  const sorted = [...values].sort((a, b) => a - b);
  if (sorted.length === 0) return [];
  const out: number[] = [];
  for (const q of [0.2, 0.4, 0.6, 0.8]) {
    const b = Number(round2(sorted[Math.min(sorted.length - 1, Math.floor(q * sorted.length))]).toFixed(decimals));
    if (b > sorted[0] && (out.length === 0 || b > out[out.length - 1])) out.push(b);
  }
  return out;
}

function classOf(v: number, breaks: number[]): number {
  let c = 0;
  for (const b of breaks) if (v >= b) c++;
  return c;
}

function classLabels(breaks: number[], format: (v: number) => string): string[] {
  if (breaks.length === 0) return ["Every value"];
  const labels = [`Under ${format(breaks[0])}`];
  for (let i = 1; i < breaks.length; i++) labels.push(`${format(breaks[i - 1])} to under ${format(breaks[i])}`);
  labels.push(`${format(breaks[breaks.length - 1])} or more`);
  return labels;
}

function num(text: string | undefined): number | null {
  if (text === undefined || text.trim() === "") return null;
  const v = Number(text);
  return Number.isFinite(v) ? v : null;
}

function zonesOf(r: RunResults, zones: GeoJSON): Zone[] {
  const acres = new Map<number, number>();
  for (const f of zones.features as Feature[]) {
    const a = Number(f.properties.land_acres);
    if (Number.isFinite(a)) acres.set(Number(f.properties.zone_id), a);
  }
  const col = (name: string): number => r.zones.columns.indexOf(name);
  const idCol = col("zone_id");
  const geoCol = col("geoid");
  return r.zones.rows.map((row) => {
    const id = Number(row[idCol]);
    const n: Record<string, number | null> = {};
    r.zones.columns.forEach((c, i) => {
      if (c !== "geoid" && c !== "model_status") n[c] = num(row[i]);
    });
    return { id, geoid: row[geoCol] ?? "", acres: acres.get(id) ?? null, n };
  });
}

const PAGE = 25;
/** The map of the run on screen. A browser allows only a few maps at once, so the last run's map is freed first. */
let liveMap: ResultMap | null = null;
/** Ends the listeners of the map panel drawn for the run shown before. */
let livePanel: AbortController | null = null;
type ShowExample = (id: number, label: string, back: () => void, local: boolean) => Promise<void>;
let locate: ShowExample | null = null;

export async function showCountMap(layer: CountLayer, role: CountLayer["role"], opener: HTMLElement, converged: boolean): Promise<void> {
  if (!liveMap) throw Error("The map could not be loaded. See Maps for details or use the tables and GeoJSON.");
  await reviewMap(liveMap, layer, role, opener, converged);
}

export async function showRouteExample(id: number, label: string, back: () => void, local = false): Promise<void> {
  if (locate) await locate(id, label, back, local);
}

export function releaseMapsPanel(): void {
  locate = null;
  livePanel?.abort();
  livePanel = null;
  liveMap?.remove();
  liveMap = null;
}

export async function renderMapsPanel(panel: HTMLElement, r: RunResults, appVersion: string): Promise<void> {
  releaseMapsPanel();
  livePanel = new AbortController();
  const panelSignal = livePanel.signal;
  panel.replaceChildren(el("h2", { text: "Maps", attrs: { tabindex: "-1" } }), el("p", { text: "Reading the road network and the zones from the run folder." }));
  let links: LayerFile;
  let zoneFile: LayerFile;
  try {
    [links, zoneFile] = await Promise.all([call<LayerFile>("run_geojson", { dir: r.dir, layer: "links" }), call<LayerFile>("run_geojson", { dir: r.dir, layer: "zones" })]);
  } catch (e) {
    if (panelSignal.aborted) return;
    panel.replaceChildren(el("h2", { text: "Maps", attrs: { tabindex: "-1" } }), el("p", { class: "error", text: `The map layers could not be read: ${String(e).replace(/^Error: /, "")}` }));
    return;
  }
  if (panelSignal.aborted) return;
  const linkFeatures = links.geojson.features as Feature[];
  const zoneFeatures = zoneFile.geojson.features as Feature[];
  const zones = zonesOf(r, zoneFile.geojson);
  const region = r.summary.region.name;
  // What the model leaves out that bears on road volumes, in the run's own words.
  const roadCaveats = r.summary.not_modeled.filter((t) => /road volumes/i.test(t));
  if (!roadCaveats.length && r.summary.external_and_trucks) {
    roadCaveats.push("Boundary counts help set the volumes. Comparisons with those same counts test how traffic is assigned. They cannot establish forecast accuracy.");
  }
  const sources = inputVintages(r).map(([name, vintage]) => `${name} ${vintage}`).join(" · ");
  if (!links.geojson.unrounded_traffic) {
    roadCaveats.push("This map uses an older file with rounded traffic values. For small volumes and ratios near a class boundary, check results/link_volumes.csv.");
  }
  const version = r.run.version || r.summary.program?.version || "version unavailable";
  const lines = [
    sources ? sources.replace(/\.?$/, ".") : "",
    `Roads © ${String(links.geojson.attribution ?? "OpenStreetMap contributors").replace(/^©\s*/, "")}. Open Database License (openstreetmap.org/copyright). Zones from ${String((zoneFile.geojson as unknown as Props).attribution ?? "U.S. Census Bureau TIGER/Line block groups")}.`,
  ].filter(Boolean);

  const scales = roadScales(linkFeatures);
  const periodSelect = el("select", { attrs: { id: "map-period", "aria-describedby": "map-measure-note" } });
  for (const period of ROAD_PERIODS) {
    const option = el("option", { text: period.label, attrs: { value: period.id } });
    option.disabled = !scales.available.has(period.id);
    periodSelect.append(option);
  }
  const periodField = el("div", { class: "map-field" }, el("label", { text: "Period", attrs: { for: "map-period" } }), periodSelect);
  const select = el("select", { attrs: { id: "map-measure", "aria-describedby": "map-measure-note" } });
  for (const group of ["Roads", "Zones"] as const) {
    const og = el("optgroup", { attrs: { label: group } });
    og.disabled = group === "Roads" && !scales.available.has("DAY");
    for (const m of MEASURES.filter((x) => x.group === group)) og.append(el("option", { text: m.label, attrs: { value: m.id } }));
    select.append(og);
  }
  const note = el("p", { class: "hint", attrs: { id: "map-measure-note" } });
  const roadWarning = el("p", { class: "notice" });
  if (!scales.available.has("DAY")) {
    select.value = "households_per_acre";
    roadWarning.textContent = "This map lacks complete daily road totals or ratios. Check results/link_volumes.csv before using road values.";
  } else if (scales.available.size < ROAD_PERIODS.length) {
    roadWarning.textContent = "Some periods lack complete road volumes or ratios. Choose an available period or check results/link_volumes.csv.";
  }
  const mapBox = el("div", { class: "map results-map", attrs: { role: "region", "aria-label": "Results map" } });
  const legendBox = el("div", { class: "legend", attrs: { role: "group", "aria-labelledby": "legend-title" } });
  const profile = el("div", { class: "link-profile" });
  const status = el("p", { class: "hint", attrs: { role: "status", "aria-live": "polite" } });
  const picked = el("p", { class: "picked", attrs: { role: "status", "aria-live": "polite" } });
  const tableBox = el("div");
  const save = el("button", { text: "Save PNG", attrs: { type: "button" } });
  const fit = el("button", { text: "Fit region", attrs: { type: "button" } });
  const caveats = el("div");
  const example = el("div", { class: "route-example" });

  panel.replaceChildren(
    el("h2", { class: "visually-hidden", text: "Maps", attrs: { tabindex: "-1" } }),
    el("div", { class: "map-options" },
      el("div", { class: "map-field" }, el("label", { text: "Map layer", attrs: { for: "map-measure" } }), select),
      periodField, el("div", { class: "map-actions" }, fit, save)),
    note, roadWarning,
    example,
    el("div", { class: "map-layout" }, mapBox, legendBox),
    picked,
    status,
    caveats,
    el("p", { class: "hint map-sources", text: lines.join(" ") }),
    el("h3", { text: "Values by road or zone" }),
    tableBox,
  );

  let legend: LegendEntry[] = [];
  let measure = MEASURES[0];
  let period: RoadPeriod = ROAD_PERIODS[0];
  let selectedLink: Picked | null = null;
  let shownRows = PAGE;
  let filter = "";

  const describe = (p: Picked | null): void => {
    selectedLink = null;
    profile.replaceChildren();
    if (!p) {
      picked.textContent = "";
      return;
    }
    if (p.kind === "link") {
      // Use the saved values, even if the drawing library reduced a number's precision.
      const values = linkFeatures.find((f) => f.properties.link_id === p.id)?.properties ?? p.properties;
      selectedLink = { ...p, properties: values };
      const route = routeLabel(values.ref);
      const name = String(values.name || route || "Unnamed road");
      const ref = route && roadSearchKey(name) !== roadSearchKey(route) ? ` (${route})` : "";
      picked.textContent = `${name}${ref}, ${String(values.class)}, link ${p.id}. ${linkTraffic(values, period)}`;
      if (values.assignable === false) profile.append(el("p", { class: "notice", text: "This road is outside the connected assignment network. A zero here cannot establish that the road carries no traffic." }));
      if (values.inside_region === false) profile.append(el("p", { class: "hint", text: "This road is in the routing buffer outside the study area." }));
      if (typeof values.a_node === "number" && typeof values.b_node === "number") {
        const a = values.a_node, b = values.b_node;
        const day = typeof values.daily_ab === "number" ? `A to B (${a} to ${b}) · ${roadVehicles(values.daily_ab)}` : "";
        const reverse = values.two_way && typeof values.daily_ba === "number" ? `B to A (${b} to ${a}) · ${roadVehicles(values.daily_ba)}` : "One-way link";
        profile.append(el("div", { class: "link-identity" },
          el("strong", { text: "Daily vehicles by direction" }),
          el("span", { text: day }), el("span", { text: reverse }),
          Array.isArray(values.osm_way_ids) ? el("span", { class: "hint", text: `OSM way IDs · ${values.osm_way_ids.join(", ")}` }) : null,
        ));
      }
      if (scales.available.size > 1) {
        const table = el("table");
        const body = el("tbody");
        for (const row of ROAD_PERIODS) {
          if (!scales.available.has(row.id)) continue;
          const active = row.id === period.id;
          const tr = el("tr", {}, el("th", { text: row.id === "DAY" ? "All day" : row.id, attrs: { scope: "row", title: row.label } }),
            el("td", { class: "num", text: roadVehicles(values[row.volume] as number) }),
            el("td", { class: "num", text: roadRatio(values[row.ratio] as number) }));
          if (active) tr.setAttribute("aria-current", "true");
          body.append(tr);
        }
        table.append(el("caption", { text: `${name}, link ${p.id}` }), headRow(["Period", "#Vehicles", "#V/C"]), body);
        profile.append(table, el("p", { class: "hint", text: "V/C is the highest volume-to-capacity ratio." }));
      }
    } else {
      const z = zones.find((x) => x.id === p.id);
      const v = z && measure.value ? measure.value(z) : null;
      picked.textContent = `Selected: zone ${p.id}, census block group ${z?.geoid ?? "unknown"}: ${v === null ? (measure.noValue ?? "no value").toLowerCase() : measure.phrase(v)}.`;
    }
  };
  let map: ResultMap | null = null;
  const unavailable = (reason: unknown): void => {
    if (panelSignal.aborted) return;
    map?.remove();
    map = liveMap = null;
    fit.disabled = save.disabled = true;
    mapBox.replaceChildren(el("p", { class: "notice", text: "The map could not be drawn. Use the table below to read values for each road and zone." }), el("p", { class: "hint", text: String(reason) }));
    for (const button of tableBox.querySelectorAll<HTMLButtonElement>("button[data-show]")) button.disabled = true;
  };
  try {
    map = new ResultMap(mapBox, zoneFile.geojson, links.geojson, describe);
    if (panel.hidden) mapBox.dataset.fitOnShow = "true";
    liveMap = map;
  } catch (error) {
    unavailable(error);
  }

  const showOnMap = (kind: "link" | "zone", id: number, features: Feature[], key: string): void => {
    if (!map) return;
    const f = features.find((x) => Number(x.properties[key]) === id);
    if (!f) return;
    const box = bboxOf({ type: "FeatureCollection", features: [f] });
    if (box) map.zoomTo(box);
    map.highlight({ kind, id }, featureAnchor(f.geometry) ?? undefined);
    describe({ kind, id, properties: f.properties });
    mapBox.scrollIntoView({ block: "nearest" });
  };

  const drawLegend = (): void => {
    const list = el("ul", { class: "legend-list" });
    for (const e of legend) list.append(el("li", {}, swatchCanvas(e), el("span", { text: e.label })));
    legendBox.replaceChildren(el("h3", { text: measure.label, attrs: { id: "legend-title" } }), list, profile);
  };

  const linkTable = (property: RoadPeriod["volume" | "ratio"]): void => {
    // Sorting and normalizing every road per keystroke stalls large maps.
    // Keep the input mounted so editing mid-query preserves the caret.
    const sorted = [...linkFeatures].sort((a, b) => Number(b.properties[property]) - Number(a.properties[property]));
    const keys = sorted.map(({ properties: p }) =>
      roadSearchKey(String(p.name ?? "")) + "|" + roadSearchKey(String(p.ref ?? "")));
    const search = el("input", { attrs: { id: "link-filter", type: "search", autocomplete: "off", spellcheck: "false", "aria-controls": "link-matches" } });
    search.value = filter;
    const results = el("div", { attrs: { id: "link-matches" } });
    const matches = el("p", { class: "hint", attrs: { role: "status" } });
    const more = el("button", { attrs: { type: "button" } });
    const render = (): void => {
      const needle = roadSearchKey(search.value);
      const rows = needle ? sorted.filter((f, i) => keys[i].includes(needle) || String(f.properties.link_id) === needle) : sorted;
      const shown = rows.slice(0, shownRows);
      const vehicles = period.id === "DAY" ? "Vehicles per day" : `Vehicles in ${period.id}`;
      const caption = `${period.label} road links by ${property === period.volume ? "traffic volume" : "volume-to-capacity ratio"}, highest first`;
      matches.textContent = rows.length
        ? `Showing ${count(shown.length)} of ${plural(rows.length, "road link", "road links")}${needle ? " matching this search" : ""}.`
        : "No matching roads. Try a shorter name or a route number.";
      more.hidden = rows.length <= shown.length;
      more.textContent = `Show ${Math.min(PAGE, rows.length - shown.length)} more`;
      if (rows.length === 0) {
        results.replaceChildren();
        return;
      }
      const table = el("table");
      table.append(el("caption", { text: caption }), headRow(["Road", "Route", "Class", "Direction", "#Lanes", `#${vehicles}`, "#Highest volume-to-capacity ratio", "#Link", "Map"]));
      const body = el("tbody");
      for (const f of shown) {
        const p = f.properties;
        const id = Number(p.link_id);
        const route = routeLabel(p.ref);
        const name = String(p.name || route || "Unnamed road");
        const show = el("button", { text: "Show", attrs: { type: "button", "aria-label": `Show ${name}${route && roadSearchKey(name) !== roadSearchKey(route) ? " (" + route + ")" : ""}, link ${id}, on the map` } });
        show.disabled = !map;
        show.dataset.show = "";
        show.addEventListener("click", () => showOnMap("link", id, linkFeatures, "link_id"));
        body.append(
          el(
            "tr",
            {},
            el("th", { text: name, attrs: { scope: "row" } }),
            el("td", { text: route }),
            el("td", { text: String(p.class ?? "") }),
            el("td", { text: linkDirection(p.two_way) }),
            el("td", { class: "num", text: p.lanes === undefined ? "" : String(p.lanes) }),
            el("td", { class: "num", text: roadVehicles(p[period.volume] as number) }),
            el("td", { class: "num", text: roadRatio(p[period.ratio] as number) }),
            el("td", { class: "num", text: String(id) }),
            el("td", {}, show),
          ),
        );
      }
      table.append(body);
      results.replaceChildren(scrollTable(table, caption));
    };
    search.addEventListener("input", () => {
      filter = search.value;
      shownRows = PAGE;
      render();
    });
    more.addEventListener("click", () => {
      shownRows += PAGE;
      render();
      if (more.hidden) results.querySelector<HTMLButtonElement>("tr:last-child button")?.focus();
    });
    fill(
      tableBox,
      el("div", { class: "field" }, el("label", { text: "Find a road name, route number or exact link ID", attrs: { for: "link-filter" } }), search),
      matches, results, el("div", { class: "actions" }, more),
      el("p", {
        class: "hint",
        text: `The network has ${count(linkFeatures.length)} links. The run folder lists volumes by period and direction in results/link_volumes.csv. Model status is ${r.model_status}.`,
      }),
    );
    render();
  };

  const zoneTable = (m: Measure): void => {
    const caption = `${plural(zones.length, "zone", "zones")}: ${m.label}, with the zone summary`;
    const shareColumns = MODES.map(([key, words]): [string, string] => [`share_${key}`, `Trips by ${words}, percent`]);
    const table = el("table");
    table.append(
      el("caption", { text: caption }),
      headRow(["#Zone", "Census block group", `#${m.label}`, ...ZONE_COLUMNS.map((c) => `#${c[1]}`), ...shareColumns.map((c) => `#${c[1]}`), "#Land acres", "Map"]),
    );
    const body = el("tbody");
    for (const z of zones.slice(0, shownRows)) {
      const v = m.value!(z);
      const show = el("button", { text: "Show", attrs: { type: "button", "aria-label": `Show zone ${z.id} on the map` } });
      show.disabled = !map;
      show.dataset.show = "";
      show.addEventListener("click", () => showOnMap("zone", z.id, zoneFeatures, "zone_id"));
      const cell = (value: number | null, decimals: number): HTMLElement => el("td", { class: "num", text: value === null ? "none" : fixed(value, decimals) });
      body.append(
        el(
          "tr",
          {},
          el("th", { class: "num", text: String(z.id), attrs: { scope: "row" } }),
          el("td", { text: z.geoid }),
          el("td", { class: "num", text: v === null ? "none" : m.format(v) }),
          ...ZONE_COLUMNS.map(([key, , decimals]) => cell(z.n[key] ?? null, decimals)),
          ...shareColumns.map(([key]) => cell(pct(z.n[key] ?? null), 1)),
          cell(z.acres, 1),
          el("td", {}, show),
        ),
      );
    }
    table.append(body);
    const left = zones.length - Math.min(shownRows, zones.length);
    const more = el("button", { text: `Show ${Math.min(100, left)} more`, attrs: { type: "button" } });
    more.addEventListener("click", () => {
      shownRows += 100;
      zoneTable(m);
    });
    fill(
      tableBox,
      scrollTable(table, caption),
      left > 0 ? el("div", { class: "actions" }, more) : null,
      el("p", {
        class: "hint",
        text: `From ${r.zones.file} and inputs/zones.geojson in the run folder. "None" marks a zone with nothing to average, for example no household or no trip. Model status: ${r.model_status}.`,
      }),
    );
  };

  const apply = async (): Promise<void> => {
    const next = MEASURES.find((m) => m.id === select.value) ?? MEASURES[0];
    const keepRoad = measure.kind === "links" && next.kind === "links";
    period = ROAD_PERIODS.find((p) => p.id === periodSelect.value && scales.available.has(p.id)) ?? ROAD_PERIODS[0];
    periodField.hidden = next.kind !== "links";
    roadWarning.hidden = !roadWarning.textContent || (periodField.hidden && scales.available.has("DAY"));
    measure = next.kind === "links" ? roadMeasure(next, period) : next;
    note.textContent = measure.note;
    if (!keepRoad) filter = "";
    describe(keepRoad ? selectedLink : null);
    let view: MapView;
    if (measure.kind === "links") {
      shownRows = PAGE;
      const ratio = measure.property === "max_voc";
      const property = ratio ? period.ratio : period.volume;
      const values = linkFeatures.map((f) => f.properties[property] as number);
      const breaks = ratio ? [0.25, 0.5, 0.75, 1] : volumeBreaks(period.id === "DAY" ? scales.daily : scales.byPeriod);
      const labels = classLabels(breaks, measure.format);
      const counts = new Array<number>(labels.length).fill(0);
      let none = 0;
      for (const v of values) {
        if (v > 0) counts[classOf(v, breaks)]++;
        else none++;
      }
      legend = labels.map((label, i) => ({ kind: "line" as const, index: i, label: `${i === 0 ? label.replace("Under", "Above 0, under") : label} (${plural(counts[i], "link", "links")})` }));
      legend.unshift({ kind: "base", index: 0, label: `${ratio ? "Zero reported ratio" : "Zero reported vehicles"} (${plural(none, "link", "links")})` });
      view = { kind: "links", property, breaks };
      caveats.replaceChildren(...(roadCaveats.length > 0 ? [el("p", { class: "notice" }, el("strong", { text: "Read road volumes with this in mind. " }), roadCaveats.join(" "))] : []));
      linkTable(property);
    } else {
      shownRows = 100;
      const values = new Map<number, number | null>(zones.map((z) => [z.id, measure.value!(z)]));
      const present = [...values.values()].filter((v): v is number => v !== null);
      const breaks = quantileBreaks(present, measure.decimals);
      const labels = classLabels(breaks, measure.format);
      const counts = new Array<number>(labels.length).fill(0);
      for (const v of present) counts[classOf(v, breaks)]++;
      // With fewer than five classes, the colors used are spread across the ramp.
      const spread = (i: number): number => (labels.length <= 1 ? 2 : Math.round((i * 4) / (labels.length - 1)));
      legend = labels.map((label, i) => ({ kind: "fill" as const, index: spread(i), label: `${label} (${plural(counts[i], "zone", "zones")})` }));
      const missing = values.size - present.length;
      if (missing > 0) legend.push({ kind: "hatch", index: 0, label: `${measure.noValue ?? "No value"} (${plural(missing, "zone", "zones")})` });
      view = { kind: "zones", breaks, values, ramp: labels.map((_, i) => spread(i)) };
      caveats.replaceChildren();
      zoneTable(measure);
    }
    drawLegend();
    if (!map || panelSignal.aborted) return;
    try {
      await map.setView(view);
      status.textContent = "Select a road or zone on the map to inspect it. The same values appear in the table.";
    } catch (error) {
      unavailable(error);
    }
  };

  for (const field of [select, periodSelect]) {
    field.addEventListener("change", () => {
      example.replaceChildren();
      void apply();
    });
  }
  fit.addEventListener("click", () => map?.fit());
  window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", drawLegend, { signal: panelSignal });
  save.addEventListener("click", () => {
    if (!map || panelSignal.aborted) return;
    save.disabled = select.disabled = periodSelect.disabled = fit.disabled = true;
    status.className = "hint";
    status.textContent = r.integrity.verified ? "Drawing the image and checking the saved run again…" : "Drawing the image with a file warning…";
    const footer = [
      `Travel Model ${version}. Seed ${r.run.seed}. Model finish time ${utcMinute(r.finished_utc)}.${appVersion && appVersion !== version ? " Map exported with " + appVersion + "." : ""}`,
      ...(measure.kind === "links" ? [`${period.label}. Volumes count vehicles per link. Two-way totals include both directions.`] : []),
      ...lines,
      ...(measure.kind === "links" ? roadCaveats : []),
    ];
    const fileName = measure.kind === "links" && period.id !== "DAY"
      ? `map-${measure.property === "max_voc" ? "voc" : "volume"}-${period.id.toLowerCase()}`
      : `map-${measure.id.replaceAll("_", "-")}`;
    void map
      .exportPng({ title: `${measure.label} in ${region}`, subtitle: measure.note, label: exportStatus(r), legendTitle: measure.label, legend, footer })
      .then((png) => call<{ path: string; bytes: number }>("run_export_image", {
        dir: r.dir, name: fileName, png_base64: png,
        expected_results_sha256: r.integrity.verified ? r.integrity.results_sha256 : null,
      }))
      .then((saved) => {
        status.textContent = `Saved the map as ${saved.path} (${bytes(saved.bytes)}). The model status label is drawn into the image. Open the run folder to find it in the exports folder.`;
      })
      .catch((e) => {
        status.className = "notice";
        status.textContent = `The image could not be saved. ${String(e).replace(/^Error: /, "")}`;
      })
      .finally(() => { if (!panelSignal.aborted) save.disabled = select.disabled = periodSelect.disabled = fit.disabled = false; });
  });
  await apply();
  if (panelSignal.aborted) return;
  locate = async (id, label, back, local) => {
    if (scales.available.has("DAY") && (measure.id !== "daily_volume" || period.id !== "DAY" || filter)) {
      select.value = "daily_volume";
      periodSelect.value = "DAY";
      filter = "";
      await apply();
    }
    if (panelSignal.aborted || panel.hidden) return;
    const feature = scales.available.has("DAY") && linkFeatures.find((f) => Number(f.properties.link_id) === id);
    const button = el("button", { text: local ? "Back to local counts" : "Back to route comparison", attrs: { type: "button" } });
    button.addEventListener("click", back);
    const text = feature
      ? local ? `${label} · Link ${id}. This traffic layer combines directions. The ring marks the link, not the counter.` : `Example link ${id} for ${label}. The table reports the combined difference across qualifying sections.`
      : `Daily traffic for link ${id} for ${label} is unavailable on this map.`;
    example.replaceChildren(el("p", {}, el("strong", { text: local ? "Local count. " : "HPMS comparison. " }), text), button);
    button.focus({ preventScroll: true });
    if (feature && map) {
      map.resize();
      showOnMap("link", id, linkFeatures, "link_id");
    } else if (feature) {
      describe({ kind: "link", id, properties: feature.properties });
    } else {
      describe(null);
      map?.highlight(null);
    }
    example.scrollIntoView({ block: "start" });
  };
}

/** Called when the Maps view is shown again, since a hidden map has no size. */
export function mapsPanelShown(panel: HTMLElement): void {
  const box = panel.querySelector<HTMLElement>(".results-map");
  if (!box || !liveMap) return;
  liveMap.resize();
  if (box.dataset.fitOnShow) {
    delete box.dataset.fitOnShow;
    liveMap.fit();
  }
}
