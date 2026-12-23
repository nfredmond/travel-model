// Local labels for the county picker and the results map. Drawing text
// onto a transparent canvas avoids a glyph server and works offline.
import type { Map as MapLibre } from "maplibre-gl";
import type { GeoJSON } from "./api";
import type { CountOverlay } from "./count-overlay";

type Coord = [number, number];
export type Box = [number, number, number, number];
interface Label {
  id: string;
  text: string;
  at: Coord;
  rank: number;
  kind: "state" | "county" | "route" | "street";
}

type GeoFeature = { properties: Record<string, unknown>; geometry: { type: string; coordinates: unknown } };

/** Choose a point on a wide interior span. Even-odd intersections
 * exclude holes and keep labels on one part of a multipart area. */
export function interiorPoint(parts: Coord[][][]): Coord | null {
  let best: Coord | null = null;
  let merit = 0;
  for (const part of parts) {
    if (!part[0]?.length) continue;
    const base = part[0][0][0];
    const wrap = (lng: number) => lng + 360 * Math.round((base - lng) / 360);
    let south = Infinity, north = -Infinity;
    for (const [, y] of part[0]) {
      south = Math.min(south, y);
      north = Math.max(north, y);
    }
    for (const fraction of [0.5, 0.375, 0.625, 0.25, 0.75, 0.125, 0.875]) {
      const y = south + fraction * (north - south);
      const xs: number[] = [];
      for (const ring of part) {
        for (let i = 0, j = ring.length - 1; i < ring.length; j = i++) {
          const [x1, y1] = ring[j], [x2, y2] = ring[i];
          if ((y1 > y) === (y2 > y)) continue;
          xs.push(wrap(x1) + (wrap(x2) - wrap(x1)) * (y - y1) / (y2 - y1));
        }
      }
      xs.sort((a, b) => a - b);
      for (let i = 1; i < xs.length; i += 2) {
        const score = (xs[i] - xs[i - 1]) * (north - south) * (1 - Math.abs(fraction - 0.5));
        if (score > merit) {
          best = [(xs[i] + xs[i - 1]) / 2, y];
          merit = score;
        }
      }
    }
  }
  return best;
}

/** Keep the selection ring on the feature. A bounding box can put it in
 * the next block or over a hole in the selected zone. */
export function featureAnchor(geometry: GeoFeature["geometry"]): Coord | null {
  const { type, coordinates } = geometry;
  if (!Array.isArray(coordinates)) return null;
  if (type === "Polygon") return interiorPoint([coordinates as Coord[][]]);
  if (type === "MultiPolygon") return interiorPoint(coordinates as Coord[][][]);
  if (type !== "LineString" || coordinates.length < 2) return null;
  const mid = Math.floor(coordinates.length / 2);
  const line = coordinates as Coord[];
  const [x1, y1] = line[mid - 1], [x2, y2] = line[mid];
  // Take the short arc when a segment crosses the 180th meridian.
  const near = x2 + 360 * Math.round((x1 - x2) / 360);
  const at: Coord = [(x1 + near) / 2, (y1 + y2) / 2];
  return at.every(Number.isFinite) ? at : null;
}

export function areas(data: GeoJSON | null, kind: "state" | "county", codes: Record<string, string>): Label[] {
  const labels: Label[] = [];
  for (const f of (data?.features ?? []) as GeoFeature[]) {
    const id = String(f.properties.geoid ?? "");
    if (!id) continue;
    if (f.geometry?.type !== "Polygon" && f.geometry?.type !== "MultiPolygon") continue;
    const at = featureAnchor(f.geometry);
    if (!at) continue;
    const state = codes[id.slice(0, 2)];
    const name = String(f.properties.name ?? "").trim();
    if (kind === "county" && !name) continue;
    const text = kind === "state" ? (state ?? name) : name.replace(/ County$/i, "") + (state ? ", " + state : "");
    if (text) labels.push({ id, at, text, kind, rank: 0 });
  }
  return labels;
}

/** OSM uses semicolons when several routes share the same pavement. */
export function routeLabel(raw: unknown): string {
  const routes = String(raw ?? "").split(";")
    .map((v) => v.trim().replace(/^I[ -]?(\d+[A-Z]?)$/i, "I-$1"))
    .filter(Boolean);
  return [...new Set(routes)].join(" / ");
}

const ratioFormat = new Intl.NumberFormat("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 });
const trafficFormat = new Intl.NumberFormat("en-US", { maximumFractionDigits: 0 });

/** Keep the side of a map break visible when formatting a fractional load. */
export function roadRatio(value: number): string {
  if (!Number.isFinite(value) || value < 0) return "Unavailable";
  if (value > 0 && value < 0.01) return "<0.01";
  const formatted = ratioFormat.format(value);
  for (const limit of [0.25, 0.5, 0.75, 1]) {
    if (value < limit && formatted === ratioFormat.format(limit)) return "<" + formatted;
  }
  return value > 1 && formatted === "1.00" ? ">1.00" : formatted;
}

export function roadVehicles(value: number): string {
  if (!Number.isFinite(value) || value < 0) return "Unavailable";
  return value > 0 && value < 1 ? "<1" : trafficFormat.format(value);
}

/** The same periods appear in the road table, maps, charts and saved images.
 * Each volume is a total. Each ratio uses the more heavily loaded direction. */
export const ROAD_PERIODS = [
  { id: "DAY", label: "All day", volume: "daily_volume", ratio: "max_voc" },
  { id: "EA", label: "Early morning (EA)", volume: "volume_EA", ratio: "voc_EA" },
  { id: "AM", label: "Morning peak (AM)", volume: "volume_AM", ratio: "voc_AM" },
  { id: "MD", label: "Midday (MD)", volume: "volume_MD", ratio: "voc_MD" },
  { id: "PM", label: "Afternoon peak (PM)", volume: "volume_PM", ratio: "voc_PM" },
  { id: "EV", label: "Evening and night (EV)", volume: "volume_EV", ratio: "voc_EV" },
] as const;
export type RoadPeriod = (typeof ROAD_PERIODS)[number];

/** Reject a partial layer before sorting it or drawing it as zero traffic.
 * Use a single set of traffic breaks for comparable morning and evening maps. */
export function roadScales(features: ReadonlyArray<{ properties: Record<string, unknown> }>) {
  const available = new Set<string>();
  let daily = 0, byPeriod = 0;
  for (const period of ROAD_PERIODS) {
    let max = 0;
    const complete = features.length > 0 && features.every(({ properties }) => {
      const volume = properties[period.volume], ratio = properties[period.ratio];
      if (typeof volume !== "number" || !Number.isFinite(volume) || volume < 0
        || typeof ratio !== "number" || !Number.isFinite(ratio) || ratio < 0) return false;
      max = Math.max(max, volume);
      return true;
    });
    if (!complete) continue;
    available.add(period.id);
    if (period.id === "DAY") daily = max;
    else byPeriod = Math.max(byPeriod, max);
  }
  return { available, daily, byPeriod };
}

/** A two-way road may have no assigned traffic in the reverse direction. */
export function linkDirection(twoWay: unknown): string {
  return twoWay === true ? "Two-way" : twoWay === false ? "One-way" : "Unknown";
}

export function linkTraffic(p: Record<string, unknown>, period: RoadPeriod): string {
  const on = p.two_way === true ? "in both directions combined" : p.two_way === false ? "on this one-way link" : "on this link";
  const when = period.id === "DAY" ? "Daily total" : period.label + " total";
  const volume = p[period.volume], ratio = p[period.ratio];
  const vehicles = typeof volume === "number" && Number.isFinite(volume) && volume >= 0
    ? `${roadVehicles(volume)} ${volume === 1 ? "vehicle" : "vehicles"} ${on}` : "unavailable";
  const peak = typeof ratio === "number" ? roadRatio(ratio).toLowerCase() : "unavailable";
  return `${when} is ${vehicles}. The highest volume-to-capacity ratio is ${peak}.`;
}

/** Search normalizes a route without changing its name on the map. */
export function roadSearchKey(text: string): string {
  return text.normalize("NFKD").toLowerCase()
    .replace(/\p{M}/gu, "")
    .replace(/\binterstate\b/g, "i")
    .replace(/[.\s\p{Dash_Punctuation}]/gu, "");
}

/** Two letters refer to the state suffix in a Gazetteer label. A retired
 * county may have only a code. Keep its leading zeros. */
export function filterCounties<T extends { name: string | null; geoid: string }>(rows: T[], query: string): T[] {
  const state = query.trim().toUpperCase();
  if (/^[A-Z]{2}$/.test(state)) return rows.filter(r => r.name?.endsWith(`, ${state}`));
  const key = (s: string) => s.normalize("NFKD").toLowerCase().replace(/[\p{M}\p{P}\s]/gu, "");
  const needle = key(query);
  if (!needle) return rows;
  return rows.filter(r => r.geoid.includes(needle) || key(r.name ?? "").includes(needle));
}

/** Thin road labels by route in geographic cells before any screen work.
 * Each label stays on a real line segment of the selected link. */
export function roads(data: GeoJSON): Label[] {
  const chosen = new Map<string, Label>();
  for (const f of data.features as GeoFeature[]) {
    const p = f.properties;
    const ref = routeLabel(p.ref);
    const text = ref || String(p.name ?? "").trim();
    if (!text || text.length > 50 || f.geometry.type !== "LineString") continue;
    const at = featureAnchor(f.geometry);
    if (!at) continue;
    const step = ref ? 40 : 100;
    const key = JSON.stringify([text, Math.floor(at[0] * step), Math.floor(at[1] * step)]);
    const volume = Number(p.daily_volume);
    const rank = Number.isFinite(volume) && volume > 0 ? volume : 0;
    const prior = chosen.get(key);
    if (!prior || rank > prior.rank) {
      chosen.set(key, { id: text, text, at, rank, kind: ref ? "route" : "street" });
    }
  }
  return [...chosen.values()].sort((a, b) => Number(b.kind === "route") - Number(a.kind === "route") || b.rank - a.rank);
}

/** A map request covers extra space around the visible rectangle, so
 * small drags and further zooming can use the same detailed geometry. */
export function detailBounds([w, s, e, n]: Box): Box | null {
  if (![w, s, e, n].every(Number.isFinite) || s < -90 || n > 90) return null;
  const dx = (e - w) / 4, dy = (n - s) / 4;
  if (!(dx > 0 && dy > 0 && dx * 6 <= 16 && dy * 6 <= 12)) return null;
  return [w - dx, Math.max(-90, s - dy), e + dx, Math.min(90, n + dy)];
}

export function covers(outer: Box, inner: Box): boolean {
  return outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3];
}

export function scaleMiles(maxMiles: number): number | null {
  if (!(maxMiles > 0 && Number.isFinite(maxMiles))) return null;
  const power = Math.pow(10, Math.floor(Math.log10(maxMiles)));
  return power * (maxMiles >= power * 5 ? 5 : maxMiles >= power * 2 ? 2 : 1);
}

export class MapLabels {
  readonly canvas: HTMLCanvasElement;
  counts?: CountOverlay;
  private readonly map: MapLibre;
  private readonly labels: () => Label[];
  private readonly selection: () => ReadonlySet<string>;
  private readonly isResult: boolean;
  private readonly theme = window.matchMedia("(prefers-color-scheme: dark)");

  constructor(map: MapLibre, labels: () => Label[], selection?: () => ReadonlySet<string>) {
    this.map = map;
    this.labels = labels;
    this.selection = selection ?? (() => new Set<string>());
    this.isResult = !selection;
    this.canvas = document.createElement("canvas");
    this.canvas.className = "local-map-labels";
    this.canvas.setAttribute("aria-hidden", "true");
    map.getCanvasContainer().append(this.canvas);
    map.on("moveend", this.repaint);
    map.on("resize", this.repaint);
    // The canvas is not part of WebGL. Never let labels float away
    // from their roads while the underlying map is moving.
    map.on("movestart", () => { this.canvas.hidden = true; });
    this.theme.addEventListener("change", this.repaint);
    map.once("remove", () => {
      this.theme.removeEventListener("change", this.repaint);
      this.canvas.remove();
    });
  }

  private repaint = (): void => this.draw();

  draw(dark = this.theme.matches): void {
    const map = this.map;
    const width = map.getCanvas().clientWidth, height = map.getCanvas().clientHeight;
    if (!width || !height || map.isMoving()) {
      this.canvas.hidden = true;
      return;
    }
    const scale = map.getCanvas().width / width;
    this.canvas.width = Math.round(width * scale);
    this.canvas.height = Math.round(height * scale);
    const g = this.canvas.getContext("2d");
    if (!g) return;
    this.canvas.hidden = false;
    g.scale(scale, scale);
    const zoom = map.getZoom();
    const selected = this.selection();
    const ink = dark ? "#eef4fc" : "#263d4b";
    const paper = dark ? "#19242e" : "#ffffff";
    const boxes: Box[] = [[width - 58, 0, width, 93], [0, height - 44, 138, height]];
    this.counts?.draw(map, g, dark, boxes);
    const drawn = new Set<string>();
    const center = map.getCenter().lng;
    const isPicked = (l: Label) => l.kind === "county" && selected.has(l.id);
    const items = this.labels();
    const ordered = selected.size ? [...items.filter(isPicked), ...items.filter((l) => !isPicked(l))] : items;
    const limit = this.isResult ? Math.max(4, Math.floor(width * height / 24000)) : 90;
    g.textBaseline = "middle";
    g.textAlign = "center";
    g.lineJoin = "round";
    for (const item of ordered) {
      if (drawn.size >= limit) break;
      const { kind, text, at } = item;
      const picked = isPicked(item);
      if ((kind === "street" && zoom < 11.3) || (kind === "county" && zoom < 6.2 && !picked) || (kind === "state" && zoom >= 6.2)) continue;
      if (drawn.has(text)) continue;
      const ll: Coord = [at[0] + 360 * Math.round((center - at[0]) / 360), at[1]];
      const { x, y } = map.project(ll);
      if (x < 7 || y < 16 || x > width - 7 || y > height - 16) continue;
      const road = kind === "route" || kind === "street";
      const size = picked ? 14 : kind === "state" ? 12 : kind === "county" ? 13 : 11;
      g.font = (picked || kind === "route" ? "700 " : "600 ") + size + 'px "Segoe UI", system-ui, sans-serif';
      const half = Math.ceil(g.measureText(text).width / 2) + 6;
      const gap = road ? 17 : 6;
      const labelY = road ? y - 10 : y;
      const b: Box = [x - half, labelY - 11, x + half, labelY + 11];
      if (b[0] < 4 || b[2] > width - 4 || b[1] < 4 || b[3] > height - 4) continue;
      if (boxes.some((v) => v[0] < b[2] + gap && v[2] + gap > b[0] && v[1] < b[3] + gap && v[3] + gap > b[1])) continue;
      if (picked || kind === "route") {
        g.beginPath();
        g.roundRect(b[0], b[1]+1, 2 * half, 20, 4);
        g.fillStyle = picked ? "#004f4b" : paper;
        g.fill();
        g.lineWidth = 1;
        g.strokeStyle = picked ? "#a6f4e6" : (dark ? "#a8bac7" : "#758b98");
        g.stroke();
      } else {
        g.strokeStyle = paper;
        g.lineWidth = 3.5;
        g.strokeText(text, x, labelY);
      }
      g.fillStyle = picked ? "#ffffff" : ink;
      g.fillText(text, x, labelY);
      drawn.add(text);
      boxes.push(b);
    }
    // An approximate distance at the center latitude of a north-up map.
    const w = Math.min(100, Math.floor(width * 0.28));
    const y = height - 14;
    const a = map.unproject([width / 2, height / 2]);
    const max = a.distanceTo(map.unproject([width / 2 + w, height / 2])) / 1609.344;
    const miles = scaleMiles(max);
    if (miles && width > 130 && height > 80) {
      const span = Math.round(w * miles / max);
      const label = miles < 0.1 ? Math.round(miles * 5280) + " ft" : Number(miles.toPrecision(3)) + " mi";
      g.font = '600 11px "Segoe UI", system-ui, sans-serif';
      g.fillStyle = paper;
      g.fillRect(9, y - 21, Math.max(span + 12, g.measureText(label).width + 12), 27);
      g.fillStyle = ink;
      g.textAlign = "left";
      g.fillText(label, 15, y - 13);
      g.strokeStyle = ink;
      g.lineWidth = 1.5;
      g.beginPath();
      g.moveTo(15, y-4); g.lineTo(15, y); g.lineTo(15 + span, y); g.lineTo(15 + span, y-4); g.stroke();
    }
  }
}
