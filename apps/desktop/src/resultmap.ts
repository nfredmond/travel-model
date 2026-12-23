// The results map, drawn with MapLibre GL JS from the run folder's own
// GeoJSON: zone outlines (inputs/zones.geojson) and the road network with
// its assigned volumes (results/link_volumes.geojson). There are no map
// tiles, online glyphs or map services. MapLabels draws the local route
// numbers, road names and scale on a second canvas.
//
// Color. Five classes, lowest to highest. The class colors lie along the
// viridis colormap by Stéfan van der Walt and Nathaniel Smith, released
// under CC0 (https://bids.github.io/colormap/, read 2026-11-15). The two
// ends of the dark-scheme road ramp (#2c8fa0, #fff59d) are this app's own,
// lightened so every line class stands clear of the dark land color. The
// colors were chosen because lightness changes steadily from one class to
// the next, so the classes can be told apart by lightness alone, without
// telling hues apart. Measured WCAG relative luminance, lowest class to
// highest, with each class's contrast against the land color and against
// the class before it:
//   road lines, light   0.225 0.159 0.109 0.070 0.019   land 3.6 to 14.3:1   steps 1.32 to 1.74:1
//   road lines, dark    0.227 0.360 0.549 0.704 0.890   land 4.1 to 14.0:1   steps 1.25 to 1.48:1
//   zone fills, light   0.782 0.450 0.225 0.088 0.019                        steps 1.66 to 2.01:1
//   zone fills, dark    0.046 0.088 0.225 0.450 0.782                        steps 1.43 to 1.99:1
// In both schemes a higher class stands out more from the background. Road
// lines also grow wider with each class, and zones with no value are
// hatched, so neither reading depends on color. The mark around a selected
// road or zone is 6.2:1 (light) and 8.2:1 (dark) against the land color.

import * as maplibregl from "maplibre-gl";
import "maplibre-gl/dist/maplibre-gl.css";
import workerUrl from "maplibre-gl/dist/maplibre-gl-worker.mjs?url";
import type { GeoJSON } from "./api";
import type { CountOverlay } from "./count-overlay";
import { bboxOf } from "./map";
import { MapLabels, roads } from "./map-labels";

maplibregl.setWorkerUrl(workerUrl);

export interface Palette {
  background: string;
  land: string;
  zoneLine: string;
  /** Roads with no value to show, by class: local, collector, arterial and above. */
  roads: [string, string, string];
  lines: string[];
  fills: string[];
  noData: string;
  hatch: string;
  picked: string;
  text: string;
  muted: string;
  paper: string;
  labelBg: string;
  labelBorder: string;
}

export const PALETTES: Record<"light" | "dark", Palette> = {
  light: {
    background: "#dbe4ec",
    land: "#f7f8fa",
    zoneLine: "#6b7280",
    roads: ["#c4c9d0", "#aab2bd", "#8a94a3"],
    lines: ["#21918c", "#2a788e", "#355f8d", "#414487", "#440154"],
    fills: ["#fde725", "#5ec962", "#21918c", "#3b528b", "#440154"],
    noData: "#e3e6ea",
    hatch: "#4b5563",
    picked: "#b42318",
    text: "#1b1f24",
    muted: "#4b5563",
    paper: "#ffffff",
    labelBg: "#fff7e0",
    labelBorder: "#8a5a00",
  },
  dark: {
    background: "#0b1016",
    land: "#1f242b",
    zoneLine: "#8b95a3",
    roads: ["#3a414b", "#4b5563", "#6b7280"],
    lines: ["#2c8fa0", "#35b779", "#8fd744", "#dde318", "#fff59d"],
    fills: ["#472d7b", "#3b528b", "#21918c", "#5ec962", "#fde725"],
    noData: "#2a3038",
    hatch: "#b4bcc8",
    picked: "#fca5a5",
    text: "#e6e9ee",
    muted: "#b4bcc8",
    paper: "#121418",
    labelBg: "#2a2110",
    labelBorder: "#e0b04a",
  },
};

/** Space left around the region. The top is wider, so the status label drawn across a saved image covers no zone. */
const FIT_PADDING = { top: 56, bottom: 24, left: 24, right: 24 };

/** Road line widths in CSS pixels at zoom 11, lowest class to highest. */
export const LINE_WIDTHS = [1, 1.8, 2.8, 4.2, 6];

export function scheme(): "light" | "dark" {
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

/**
 * What the map shows: road links by a property, or zones by a value given
 * for each zone. `breaks` holds the lower bound of every class after the
 * first. For zones, `ramp` gives each class its place among the five fill
 * colors, so three classes use the first, middle, and last.
 */
export type MapView =
  | { kind: "links"; property: string; breaks: number[] }
  | { kind: "zones"; breaks: number[]; values: Map<number, number | null>; ramp: number[] };

export interface LegendEntry {
  kind: "line" | "fill" | "hatch" | "base";
  /** Index into the palette's five classes; unused for `hatch` and `base`. */
  index: number;
  label: string;
}

export interface Picked {
  kind: "link" | "zone";
  id: number;
  properties: Record<string, unknown>;
}

export interface ExportText {
  title: string;
  subtitle: string;
  /** The model status label, drawn across the top of the map itself. */
  label: string;
  legendTitle: string;
  legend: LegendEntry[];
  footer: string[];
}

type Feature = { id?: number; properties: Record<string, unknown>; geometry: unknown };

const EMPTY: GeoJSON = { type: "FeatureCollection", features: [] };

/** A step expression over five classes: `breaks` holds the lower bound of classes 2 to 5. */
function steps(input: unknown, breaks: number[], out: (string | number)[]): unknown {
  const e: unknown[] = ["step", input, out[0]];
  breaks.forEach((b, i) => e.push(b, out[i + 1]));
  return e;
}

/** A 16 by 16 diagonal hatch, for zones with no value. */
function hatchImage(line: string, fill: string): { width: number; height: number; data: Uint8ClampedArray } {
  const size = 16;
  const c = document.createElement("canvas");
  c.width = c.height = size;
  const g = c.getContext("2d")!;
  g.fillStyle = fill;
  g.fillRect(0, 0, size, size);
  g.strokeStyle = line;
  g.lineWidth = 1.5;
  for (const o of [-size, 0, size]) {
    g.beginPath();
    g.moveTo(o, size);
    g.lineTo(o + size, 0);
    g.stroke();
  }
  return { width: size, height: size, data: g.getImageData(0, 0, size, size).data };
}

export class ResultMap {
  private map: maplibregl.Map;
  private ready: Promise<void>;
  private removed = false;
  private printing = false;
  private loadError: string | null = null;
  private view: MapView | null = null;
  private palette: Palette = PALETTES[scheme()];
  private bounds: [number, number, number, number] | null;
  private zones: GeoJSON;
  private readonly labels: MapLabels;

  constructor(
    container: HTMLElement,
    zones: GeoJSON,
    links: GeoJSON,
    private onPick: (p: Picked | null) => void,
  ) {
    this.zones = zones;
    this.bounds = bboxOf(zones) ?? bboxOf(links);
    const p = this.palette;
    this.map = new maplibregl.Map({
      container,
      attributionControl: false,
      bounds: this.bounds ?? [-125, 24, -66.5, 49.5],
      fitBoundsOptions: { padding: FIT_PADDING },
      dragRotate: false,
      pitchWithRotate: false,
      // The picture is read back to save the map as an image.
      canvasContextAttributes: { preserveDrawingBuffer: true },
      style: {
        version: 8,
        // Colors change at once, so a saved image never catches a fade.
        transition: { duration: 0, delay: 0 },
        sources: {
          zones: { type: "geojson", data: EMPTY as never, promoteId: "zone_id" },
          links: { type: "geojson", data: links as never, promoteId: "link_id" },
          picked: { type: "geojson", data: EMPTY as never },
        },
        layers: [
          { id: "background", type: "background", paint: { "background-color": p.background } },
          { id: "zone-fill", type: "fill", source: "zones", paint: { "fill-color": p.land } },
          { id: "zone-hatch", type: "fill", source: "zones", filter: ["==", ["get", "no_value"], true], layout: { visibility: "none" }, paint: { "fill-color": p.noData } },
          { id: "road-casing", type: "line", source: "links", filter: ["!=", ["get", "class"], "local"], layout: { "line-cap": "round", "line-join": "round", visibility: "none" }, paint: { "line-color": p.paper, "line-width": 2.2, "line-opacity": 0.55 } },
          { id: "road-base", type: "line", source: "links", layout: { "line-cap": "round", "line-join": "round" }, paint: { "line-color": p.roads[0], "line-width": 0.5 } },
          { id: "zone-line", type: "line", source: "zones", paint: { "line-color": p.zoneLine, "line-width": 0.6 } },
          { id: "road-value", type: "line", source: "links", layout: { "line-cap": "round", "line-join": "round", visibility: "none" }, paint: { "line-color": p.lines[0], "line-width": 1 } },
          { id: "zone-picked", type: "line", source: "zones", filter: ["==", ["get", "zone_id"], -1], paint: { "line-color": p.picked, "line-width": 3 } },
          { id: "road-picked", type: "line", source: "links", filter: ["==", ["get", "link_id"], -1], layout: { "line-cap": "round" }, paint: { "line-color": p.picked, "line-width": 8, "line-opacity": 0.75 } },
          // A ring around the selected road or zone, so a link a few yards long can still be found.
          { id: "picked-ring", type: "circle", source: "picked", paint: { "circle-radius": 16, "circle-opacity": 0, "circle-stroke-width": 3, "circle-stroke-color": p.picked } },
        ],
      },
    });
    const roadLabels = roads(links);
    this.labels = new MapLabels(this.map, () => roadLabels);
    this.map.addControl(new maplibregl.NavigationControl({ showCompass: false }), "top-right");
    this.map.getCanvas().setAttribute("aria-label", "Results map. Arrow keys move it. Plus and minus zoom. The legend and the table below hold the same numbers.");
    this.ready = new Promise((resolve) => {
      const fail = (e: maplibregl.ErrorEvent) => {
        this.loadError = e.error.message;
        this.map.off("error", fail);
        resolve();
      };
      this.map.on("error", fail);
      this.map.once("load", () => {
        this.map.off("error", fail);
        this.labels.draw();
        resolve();
      });
      this.map.once("remove", () => resolve());
    });
    this.map.on("click", (e) => this.pick(e.point, [e.lngLat.lng, e.lngLat.lat]));
    for (const layer of ["road-value", "zone-fill"]) {
      this.map.on("mouseenter", layer, () => (this.map.getCanvas().style.cursor = "pointer"));
      this.map.on("mouseleave", layer, () => (this.map.getCanvas().style.cursor = ""));
    }
    this.darkQuery.addEventListener("change", this.onScheme);
  }

  /** Kept, because a listener can only be removed from the same MediaQueryList it was added to. */
  private darkQuery = window.matchMedia("(prefers-color-scheme: dark)");

  /** Repaints in the other palette when Windows switches between light and dark. */
  private onScheme = (): void => {
    this.palette = PALETTES[scheme()];
    if (!this.printing) void this.paint();
  };

  /** The feature under a click: a road with a value near the point first, then the zone. */
  private pick(point: maplibregl.Point, at: [number, number]): void {
    if (this.labels.counts) {
      if (!this.labels.canvas.hidden) this.labels.counts.pick(point);
      return;
    }
    if (!this.view) return;
    let found: Picked | null = null;
    if (this.view.kind === "links") {
      const box: [maplibregl.PointLike, maplibregl.PointLike] = [
        [point.x - 5, point.y - 5],
        [point.x + 5, point.y + 5],
      ];
      const hits = this.map.queryRenderedFeatures(box, { layers: ["road-value"] }) as unknown as Feature[];
      // The value layer omits zeros. Let a user inspect an empty link too.
      if (!hits.length) hits.push(...this.map.queryRenderedFeatures(box, { layers: ["road-base"] }) as unknown as Feature[]);
      const property = this.view.property;
      const best = hits.sort((a, b) => Number(b.properties[property] ?? 0) - Number(a.properties[property] ?? 0))[0];
      if (best) found = { kind: "link", id: Number(best.properties.link_id), properties: best.properties };
    } else {
      const hit = (this.map.queryRenderedFeatures(point, { layers: ["zone-fill"] }) as unknown as Feature[])[0];
      if (hit) found = { kind: "zone", id: Number(hit.properties.zone_id), properties: hit.properties };
    }
    this.highlight(found, at);
    this.onPick(found);
  }

  /** Marks one road link or zone on the map, with a ring at `at` (longitude, latitude), or clears the mark. */
  highlight(p: { kind: "link" | "zone"; id: number } | null, at?: [number, number]): void {
    void this.ready.then(() => {
      if (this.removed || this.loadError) return;
      this.map.setFilter("road-picked", ["==", ["get", "link_id"], p?.kind === "link" ? p.id : -1]);
      this.map.setFilter("zone-picked", ["==", ["get", "zone_id"], p?.kind === "zone" ? p.id : -1]);
      const ring = p && at ? [{ type: "Feature", properties: {}, geometry: { type: "Point", coordinates: at } }] : [];
      (this.map.getSource("picked") as maplibregl.GeoJSONSource).setData({ type: "FeatureCollection", features: ring } as never);
    });
  }

  async setView(view: MapView): Promise<void> {
    await this.ready;
    if (this.removed) return;
    if (this.loadError) throw Error(this.loadError);
    const keepRoad = this.view?.kind === "links" && view.kind === "links";
    this.view = view;
    if (keepRoad) {
      // Changing periods or measures leaves the road, ring and viewport in place.
      await this.paint();
      return;
    }
    this.highlight(null);
    // Each zone carries its value, so one step expression colors them all.
    const values = view.kind === "zones" ? view.values : null;
    const features = (this.zones.features as Feature[]).map((f) => {
      const v = values?.get(Number(f.properties.zone_id)) ?? null;
      return { ...f, properties: { ...f.properties, value: v ?? 0, no_value: values !== null && v === null } };
    });
    (this.map.getSource("zones") as maplibregl.GeoJSONSource).setData({ type: "FeatureCollection", features } as never);
    await this.paint();
  }

  /** Sets every color and width for the current view and palette. */
  private async paint(target: Palette = this.palette): Promise<void> {
    await this.ready;
    if (this.removed || this.loadError) return;
    const m = this.map;
    const p = target;
    const view = this.view;
    if (m.hasImage("hatch")) m.removeImage("hatch");
    m.addImage("hatch", hatchImage(p.hatch, p.noData));
    m.setPaintProperty("background", "background-color", p.background);
    m.setPaintProperty("zone-line", "line-color", p.zoneLine);
    m.setPaintProperty("zone-picked", "line-color", p.picked);
    m.setPaintProperty("road-picked", "line-color", p.picked);
    m.setPaintProperty("picked-ring", "circle-stroke-color", p.picked);
    const roadClass = ["match", ["get", "class"], "local", 0, "collector", 1, 2];
    m.setPaintProperty("road-base", "line-color", ["match", roadClass, 0, p.roads[0], 1, p.roads[1], p.roads[2]] as never);
    if (view?.kind === "zones" && !this.labels.counts) {
      m.setPaintProperty(
        "zone-fill",
        "fill-color",
        steps(
          ["get", "value"],
          view.breaks,
          view.ramp.map((i) => p.fills[i]),
        ) as never,
      );
      m.setPaintProperty("zone-hatch", "fill-pattern", "hatch");
      m.setLayoutProperty("zone-hatch", "visibility", "visible");
      m.setLayoutProperty("road-value", "visibility", "none");
      // Over colored zones only the larger roads are drawn, thin, to place
      // the zones. A pale casing under each dark line keeps the road
      // visible on the lightest fill and on the darkest.
      m.setFilter("road-base", ["!=", ["get", "class"], "local"] as never);
      m.setPaintProperty("road-base", "line-color", p.text);
      m.setPaintProperty("road-base", "line-opacity", 0.7);
      m.setPaintProperty("road-base", "line-width", ["match", roadClass, 1, 0.5, 1] as never);
      m.setPaintProperty("road-casing", "line-color", p.paper);
      m.setPaintProperty("road-casing", "line-width", ["match", roadClass, 1, 1.7, 2.6] as never);
      m.setLayoutProperty("road-casing", "visibility", "visible");
      m.setPaintProperty("zone-line", "line-width", 0.8);
    } else {
      m.setPaintProperty("zone-fill", "fill-color", p.land);
      m.setLayoutProperty("zone-hatch", "visibility", "none");
      m.setLayoutProperty("road-casing", "visibility", "none");
      m.setFilter("road-base", null);
      m.setPaintProperty("road-base", "line-opacity", 1);
      m.setPaintProperty("road-base", "line-width", ["match", roadClass, 0, 0.5, 1, 0.8, 1.1] as never);
      m.setPaintProperty("zone-line", "line-width", 0.5);
      if (this.labels.counts) {
        m.setLayoutProperty("road-value", "visibility", "none");
      } else if (view?.kind === "links") {
        const value = ["to-number", ["get", view.property], 0];
        m.setFilter("road-value", [">", value, 0] as never);
        m.setLayoutProperty("road-value", "line-sort-key", value as never);
        m.setPaintProperty("road-value", "line-color", steps(value, view.breaks, p.lines) as never);
        // Lines are thinner when the whole region is in view, so a dense
        // street grid does not close up, and wider when zoomed in.
        const width = (factor: number): unknown =>
          steps(
            value,
            view.breaks,
            LINE_WIDTHS.map((w) => w * factor),
          );
        m.setPaintProperty("road-value", "line-width", ["interpolate", ["linear"], ["zoom"], 8, width(0.5), 11, width(1), 15, width(1.8)] as never);
        m.setLayoutProperty("road-value", "visibility", "visible");
      }
    }
  }

  fit(): void {
    if (this.bounds) this.map.fitBounds(this.bounds, { padding: FIT_PADDING, duration: 0 });
  }

  /** Zooms to a link or a zone by its coordinates' bounding box. */
  zoomTo(box: [number, number, number, number]): void {
    this.map.fitBounds(box, { padding: 80, maxZoom: 14, duration: 0 });
  }

  resize(): void {
    this.map.resize();
  }

  /** Lend the existing context to the modal review. Avoid a second copy
   * of the network. Restore the previous camera, layer and selected road. */
  async reviewCounts(host: HTMLElement, overlay: CountOverlay): Promise<() => void> {
    await this.ready;
    if (this.loadError || this.removed || !this.view || this.printing || this.labels.counts) {
      throw Error("The map is unavailable or busy. Check Maps and try again.");
    }
    const m = this.map;
    const node = m.getContainer();
    const parent = node.parentElement!;
    const next = node.nextSibling;
    const canvas = m.getCanvas();
    const label = canvas.getAttribute("aria-label")!;
    const camera = { center: m.getCenter(), zoom: m.getZoom(), bearing: m.getBearing(), pitch: m.getPitch() };
    const marks = ["road-picked", "zone-picked", "picked-ring"];
    const restore = () => {
      if (this.removed || this.labels.counts !== overlay) return;
      this.labels.counts = undefined;
      canvas.setAttribute("aria-label", label);
      parent.insertBefore(node, next);
      for (const id of marks) m.setLayoutProperty(id, "visibility", "visible");
      m.jumpTo(camera);
      void this.paint();
      this.labels.draw();
    };
    this.labels.counts = overlay;
    try {
      for (const id of marks) m.setLayoutProperty(id, "visibility", "none");
      canvas.setAttribute("aria-label", "Weekday count differences. Arrow keys move the map. Plus and minus zoom. Choose a movement and site above to read the numbers.");
      host.append(node);
      m.resize();
      await this.paint();
      this.labels.draw();
      return restore;
    } catch (error) {
      restore();
      throw error;
    }
  }

  refreshCounts(): void {
    if (!this.removed && this.labels.counts) this.labels.draw();
  }

  /** Frees the map and its drawing context, when another run is opened. */
  remove(): void {
    if (this.removed) return;
    this.removed = true;
    // A removed map has no style left to paint, so it must stop listening.
    this.darkQuery.removeEventListener("change", this.onScheme);
    this.map.remove();
  }

  private idle(): Promise<void> {
    return new Promise((resolve, reject) => {
      const finish = (problem?: string) => {
        window.clearTimeout(timeout);
        this.map.off("idle", onIdle);
        this.map.off("remove", onRemove);
        if (problem) reject(Error(problem));
        else resolve();
      };
      const onIdle = () => finish();
      const onRemove = () => finish("The map was closed before the export finished.");
      const timeout = window.setTimeout(() => finish("The map is still drawing. Keep it open and try again."), 30000);
      this.map.on("idle", onIdle);
      this.map.on("remove", onRemove);
      this.map.triggerRepaint();
    });
  }

  /**
   * The map as a PNG, with its title, legend, sources, and the model status
   * label drawn into the picture. The image always uses the light colors,
   * which print; the map on screen goes back to its own scheme afterward.
   */
  async exportPng(text: ExportText): Promise<string> {
    await this.ready;
    if (this.removed || this.loadError || this.labels.counts) throw Error(this.loadError ?? "Return to the regular map to export.");
    const light = PALETTES.light;
    // Re-render the actual vectors and label canvas for a legible print.
    // No live map transformation or camera change enters the saved view.
    const before = this.map.getPixelRatio();
    const ratio = 2;
    this.printing = true;
    // The mark around a selected road or zone belongs to the screen, where
    // a sentence says what it is; the picture is saved without it.
    const marks = ["road-picked", "zone-picked", "picked-ring"];
    for (const id of marks) this.map.setLayoutProperty(id, "visibility", "none");
    try {
      if (before !== ratio) this.map.setPixelRatio(ratio);
      if (this.palette !== light) await this.paint(light);
      await this.idle();
      this.labels.draw(false);
      return compose(this.map.getCanvas(), this.labels.canvas, text, light);
    } finally {
      this.printing = false;
      if (!this.removed) {
        for (const id of marks) this.map.setLayoutProperty(id, "visibility", "visible");
        if (before !== ratio) this.map.setPixelRatio(before);
        if (this.palette !== light) await this.paint(this.palette);
        if (!this.removed) this.labels.draw();
      }
    }
  }
}

/** Breaks text into lines no wider than `width`. */
function wrap(g: CanvasRenderingContext2D, text: string, width: number): string[] {
  const lines: string[] = [];
  let line = "";
  for (const word of text.split(/\s+/)) {
    const next = line ? `${line} ${word}` : word;
    if (g.measureText(next).width <= width) {
      line = next;
      continue;
    }
    if (line) lines.push(line);
    line = "";
    // Long file names and credits can have no natural break on a narrow map.
    for (const letter of word) {
      if (line && g.measureText(line + letter).width > width) {
        lines.push(line);
        line = "";
      }
      line += letter;
    }
  }
  if (line) lines.push(line);
  return lines;
}

const FONT = '"Segoe UI", system-ui, sans-serif';

/** Lays out the picture: title, the map with the status label across its top, the legend, and the sources. */
function compose(mapCanvas: HTMLCanvasElement, labels: HTMLCanvasElement, t: ExportText, p: Palette): string {
  // Everything is sized in CSS pixels and scaled to the map's own pixels.
  const mapW = mapCanvas.clientWidth;
  const mapH = mapCanvas.clientHeight;
  if (mapW < 100 || !mapH) throw Error("Keep the map in view while saving the image.");
  const pad = 16;
  const width = mapW + 2 * pad;
  const measure = document.createElement("canvas").getContext("2d")!;
  const font = (px: number, weight = 400): string => `${weight} ${px}px ${FONT}`;

  measure.font = font(20, 600);
  const titleLines = wrap(measure, t.title, mapW);
  measure.font = font(14);
  const subtitleLines = wrap(measure, t.subtitle, mapW);
  measure.font = font(14, 600);
  const labelLines = wrap(measure, t.label, mapW - 20);
  const bandH = labelLines.length * 19 + 12;
  measure.font = font(13, 600);
  const legendTitle = wrap(measure, t.legendTitle, mapW);
  measure.font = font(13);
  const minWidth = Math.max(...t.legend.map((e) => measure.measureText(e.label).width)) + 56;
  const cols = Math.max(1, Math.min(t.legend.length, Math.floor(mapW / minWidth)));
  const colWidth = mapW / cols;
  const entries = t.legend.map((entry) => wrap(measure, entry.label, colWidth - 52));
  const rowHeights = Array.from({ length: Math.ceil(t.legend.length / cols) }, (_, i) =>
    6 + 18 * Math.max(...entries.slice(i * cols, (i + 1) * cols).map((lines) => lines.length)));
  measure.font = font(12);
  const footerLines = t.footer.flatMap((f) => wrap(measure, f, mapW));

  const titleH = titleLines.length * 26 + subtitleLines.length * 20 + 8;
  const legendH = 12 + 18 * legendTitle.length + rowHeights.reduce((a, b) => a + b, 0) + 8;
  const footerH = footerLines.length * 17 + 4;
  const height = pad + titleH + bandH + mapH + legendH + footerH + pad;
  // The desktop accepts 24 MiB per PNG. Limit the uncompressed area even
  // for a large screen and a long list of data sources.
  const scale = Math.min(mapCanvas.width / mapW, Math.sqrt(5_500_000 / (width * height)), 8192 / width, 8192 / height);

  const out = document.createElement("canvas");
  out.width = Math.round(width * scale);
  out.height = Math.round(height * scale);
  const g = out.getContext("2d")!;
  g.scale(scale, scale);
  g.fillStyle = p.paper;
  g.fillRect(0, 0, width, height);
  g.textBaseline = "alphabetic";

  let y = pad;
  g.fillStyle = p.text;
  g.font = font(20, 600);
  for (const line of titleLines) {
    y += 22;
    g.fillText(line, pad, y);
    y += 4;
  }
  g.font = font(14);
  g.fillStyle = p.muted;
  for (const line of subtitleLines) {
    y += 16;
    g.fillText(line, pad, y);
    y += 4;
  }
  y = pad + titleH;

  // Include the status in the map frame, leaving all geography visible.
  g.drawImage(mapCanvas, pad, y + bandH, mapW, mapH);
  g.drawImage(labels, pad, y + bandH, mapW, mapH);
  g.strokeStyle = p.zoneLine;
  g.lineWidth = 1;
  g.strokeRect(pad + 0.5, y + 0.5, mapW - 1, mapH + bandH - 1);
  g.fillStyle = p.labelBg;
  g.fillRect(pad + 1, y + 1, mapW - 2, bandH);
  g.fillStyle = p.labelBorder;
  g.fillRect(pad + 1, y + 1, 5, bandH);
  g.fillStyle = p.text;
  g.font = font(14, 600);
  labelLines.forEach((line, i) => g.fillText(line, pad + 14, y + 20 + i * 19));
  y += bandH + mapH + 8;
  g.font = font(13, 600);
  g.fillStyle = p.text;
  for (const line of legendTitle) {
    g.fillText(line, pad, y + 14);
    y += 18;
  }
  y += 4;
  g.font = font(13);
  t.legend.forEach((e, i) => {
    const cx = pad + (i % cols) * colWidth;
    drawSwatch(g, e, cx, y, p);
    g.fillStyle = p.text;
    entries[i].forEach((line, k) => g.fillText(line, cx + 46, y + 15 + k * 18));
    if (i % cols === cols - 1 || i === t.legend.length - 1) y += rowHeights[Math.floor(i / cols)];
  });
  y += 8;

  g.font = font(12);
  g.fillStyle = p.muted;
  for (const line of footerLines) {
    y += 15;
    g.fillText(line, pad, y);
    y += 2;
  }
  return out.toDataURL("image/png");
}

function drawSwatch(g: CanvasRenderingContext2D, e: LegendEntry, x: number, y: number, p: Palette): void {
  if (e.kind === "line" || e.kind === "base") {
    g.strokeStyle = e.kind === "base" ? p.roads[1] : p.lines[e.index];
    g.lineWidth = e.kind === "base" ? 1 : LINE_WIDTHS[e.index];
    g.lineCap = "round";
    g.beginPath();
    g.moveTo(x + 4, y + 10);
    g.lineTo(x + 36, y + 10);
    g.stroke();
    return;
  }
  g.fillStyle = e.kind === "hatch" ? p.noData : p.fills[e.index];
  g.fillRect(x, y + 1, 38, 18);
  if (e.kind === "hatch") {
    g.save();
    g.beginPath();
    g.rect(x, y + 1, 38, 18);
    g.clip();
    g.strokeStyle = p.hatch;
    g.lineWidth = 1.5;
    for (let o = -18; o < 40; o += 8) {
      g.beginPath();
      g.moveTo(x + o, y + 19);
      g.lineTo(x + o + 18, y + 1);
      g.stroke();
    }
    g.restore();
  }
  g.strokeStyle = p.zoneLine;
  g.lineWidth = 1;
  g.strokeRect(x + 0.5, y + 1.5, 37, 17);
}

/** Draws a legend swatch on the page, with the same shapes and colors as the map and the saved image. */
export function swatchCanvas(e: LegendEntry): HTMLCanvasElement {
  const c = document.createElement("canvas");
  const dpr = window.devicePixelRatio || 1;
  c.width = Math.round(40 * dpr);
  c.height = Math.round(20 * dpr);
  c.className = "swatch";
  c.setAttribute("aria-hidden", "true");
  const g = c.getContext("2d")!;
  g.scale(dpr, dpr);
  drawSwatch(g, e, 1, 0, PALETTES[scheme()]);
  return c;
}
