// The county map on the region screen, drawn with MapLibre GL JS from
// Census cartographic boundary outlines the app downloaded itself. No map
// tiles, glyphs, or online map service are used, so it works offline. The
// map is a second way to choose counties; the search and the county list do
// everything the map does.

import * as maplibregl from "maplibre-gl";
import "maplibre-gl/dist/maplibre-gl.css";
import workerUrl from "maplibre-gl/dist/maplibre-gl-worker.mjs?url";
import { call, type GeoJSON } from "./api";
import { areas, covers, detailBounds, MapLabels, type Box } from "./map-labels";

maplibregl.setWorkerUrl(workerUrl);

const CONTIGUOUS_US: [number, number, number, number] = [-125, 24, -66.5, 49.5];

const AREAS: Record<string, [number, number, number, number]> = {
  main: CONTIGUOUS_US,
  ak: [172, 50, 231, 72],
  hi: [-161, 18.7, -154.7, 22.5],
  pr: [-67.6, 17.7, -65.1, 18.7],
};

function cssVar(name: string): string {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim() || "#000";
}

export class CountyMap {
  private map: maplibregl.Map;
  private selected = new Set<string>();
  private ready: Promise<void>;
  private hovering?: string;
  private readonly labels: MapLabels;
  private readonly overview: GeoJSON;
  private readonly overviewLabels: ReturnType<typeof areas>;
  private currentLabels: ReturnType<typeof areas>;
  private coverage: Box | null = null;
  private request = 0;
  private removed = false;
  private readonly theme = window.matchMedia("(prefers-color-scheme: dark)");

  constructor(
    container: HTMLElement,
    counties: GeoJSON,
    states: GeoJSON | null,
    private onToggle: (geoid: string, name: string) => void,
    private onPoint: (name: string | null) => void,
    onFailure: (reason: string) => void,
    private codes: Record<string, string>,
    private onScale: (local: boolean) => void,
  ) {
    this.overview = counties;
    this.overviewLabels = [...areas(states, "state", codes), ...areas(counties, "county", codes)];
    this.currentLabels = this.overviewLabels;
    const empty: GeoJSON = { type: "FeatureCollection", features: [] };
    this.map = new maplibregl.Map({
      container,
      attributionControl: false,
      bounds: CONTIGUOUS_US,
      fitBoundsOptions: { padding: 8 },
      dragRotate: false,
      pitchWithRotate: false,
      style: {
        version: 8,
        sources: {
          counties: { type: "geojson", data: counties as never, promoteId: "geoid" },
          states: { type: "geojson", data: (states ?? empty) as never },
          mpo: { type: "geojson", data: empty as never },
        },
        layers: [
          { id: "background", type: "background", paint: { "background-color": cssVar("--map-bg") } },
          {
            id: "county-fill",
            type: "fill",
            source: "counties",
            paint: {
              "fill-color": ["case", ["boolean", ["feature-state", "selected"], false], cssVar("--map-selected"), ["boolean", ["feature-state", "hovered"], false], cssVar("--map-hover"), cssVar("--map-land")],
              "fill-opacity": 1,
            },
          },
          { id: "county-line", type: "line", source: "counties", paint: { "line-color": cssVar("--map-county-line"), "line-width": ["interpolate", ["linear"], ["zoom"], 2, 0.28, 6, 0.85] } },
          {
            id: "county-outline", type: "line", source: "counties",
            paint: {
              "line-color": cssVar("--map-outline"),
              "line-width": ["case", ["boolean", ["feature-state", "hovered"], false], 2.5, ["boolean", ["feature-state", "selected"], false], 1.5, 0],
            },
          },
          { id: "state-line", type: "line", source: "states", paint: { "line-color": cssVar("--map-state-line"), "line-width": 1.2 } },
          // A solid casing under the dashed MPO outline keeps it visible over
          // selected counties, where the outline color alone has too little contrast.
          { id: "mpo-casing", type: "line", source: "mpo", paint: { "line-color": cssVar("--map-mpo-casing"), "line-width": 5.5 } },
          { id: "mpo-line", type: "line", source: "mpo", paint: { "line-color": cssVar("--map-mpo"), "line-width": 2.5, "line-dasharray": [2, 1] } },
        ],
      },
    });
    this.labels = new MapLabels(this.map, () => this.currentLabels, () => this.selected);
    this.map.addControl(new maplibregl.NavigationControl({ showCompass: false }), "top-right");
    this.map.getCanvas().setAttribute("aria-label", "County map. Click a county to add it to the region or remove it.");
    this.ready = new Promise((resolve) => {
      const fail = (e: maplibregl.ErrorEvent) => {
        this.map.off("error", fail);
        onFailure(e.error.message);
        resolve();
      };
      this.map.on("error", fail);
      this.map.once("load", () => {
        this.map.off("error", fail);
        this.labels.draw();
        resolve();
      });
    });
    this.map.once("remove", () => { this.removed = true; });
    this.theme.addEventListener("change", this.repaint);
    this.map.on("moveend", () => void this.setDetail());
    this.map.on("click", "county-fill", (e) => {
      const f = e.features?.[0];
      const props = (f?.properties ?? {}) as { geoid?: string; name?: string };
      if (props.geoid) this.onToggle(props.geoid, props.name ?? props.geoid);
    });
    this.map.on("mouseenter", "county-fill", () => (this.map.getCanvas().style.cursor = "pointer"));
    this.map.on("mousemove", "county-fill", (e) => {
      const props = e.features?.[0]?.properties;
      if (props?.geoid) this.point(String(props.geoid), String(props.name ?? props.geoid));
    });
    this.map.on("mouseleave", "county-fill", () => {
      this.map.getCanvas().style.cursor = "";
      this.point();
    });
  }

  private repaint = (): void => {
    if (this.removed) return;
    const m = this.map;
    m.setPaintProperty("background", "background-color", cssVar("--map-bg"));
    m.setPaintProperty("county-fill", "fill-color", ["case", ["boolean", ["feature-state", "selected"], false], cssVar("--map-selected"), ["boolean", ["feature-state", "hovered"], false], cssVar("--map-hover"), cssVar("--map-land")]);
    m.setPaintProperty("county-line", "line-color", cssVar("--map-county-line"));
    m.setPaintProperty("county-outline", "line-color", cssVar("--map-outline"));
    m.setPaintProperty("state-line", "line-color", cssVar("--map-state-line"));
    m.setPaintProperty("mpo-casing", "line-color", cssVar("--map-mpo-casing"));
    m.setPaintProperty("mpo-line", "line-color", cssVar("--map-mpo"));
  };

  private useOutlines(data: GeoJSON, coverage: Box | null): void {
    this.coverage = coverage;
    this.currentLabels = coverage ? areas(data, "county", this.codes) : this.overviewLabels;
    this.point();
    const source = this.map.getSource("counties") as maplibregl.GeoJSONSource;
    source.setData(data as never);
    // The generalized state edge need not coincide with a local county line.
    this.map.setLayoutProperty("state-line", "visibility", coverage ? "none" : "visible");
    for (const id of this.selected) this.map.setFeatureState({ source: "counties", id }, { selected: true });
    this.labels.draw();
    this.onScale(coverage !== null);
  }

  /** Retry at the existing viewport once the detailed boundaries arrive. */
  async setDetail(): Promise<void> {
    const revision = ++this.request;
    await this.ready;
    if (this.removed || revision !== this.request) return;
    const b = this.map.getBounds();
    const view: Box = [b.getWest(), b.getSouth(), b.getEast(), b.getNorth()];
    const bounds = this.map.getZoom() >= 6.2 ? detailBounds(view) : null;
    if (bounds && this.coverage && covers(this.coverage, view)) return;
    if (this.coverage) this.useOutlines(this.overview, null);
    if (!bounds) return;
    try {
      const data = await call<GeoJSON | null>("picker_map_detail", { bounds });
      if (!this.removed && revision === this.request && data?.features.length) this.useOutlines(data, bounds);
    } catch {
      // The national layer stays usable even when local files were unavailable.
    }
  }

  private point(id?: string, name?: string): void {
    if (id === this.hovering) return;
    if (this.hovering) this.map.setFeatureState({ source: "counties", id: this.hovering }, { hovered: false });
    this.hovering = id;
    if (id) this.map.setFeatureState({ source: "counties", id }, { hovered: true });
    this.onPoint(id ? `${name} · ${id}` : null);
  }

  async showArea(area: string): Promise<void> {
    await this.ready;
    if (this.removed) return;
    this.point();
    this.map.fitBounds(AREAS[area] ?? CONTIGUOUS_US, { padding: 12, duration: 0 });
  }

  destroy(): void {
    this.removed = true;
    this.theme.removeEventListener("change", this.repaint);
    this.map.remove();
  }

  async setSelected(geoids: Iterable<string>): Promise<void> {
    await this.ready;
    if (this.removed) return;
    const next = new Set(geoids);
    for (const g of this.selected) if (!next.has(g)) this.map.setFeatureState({ source: "counties", id: g }, { selected: false });
    for (const g of next) this.map.setFeatureState({ source: "counties", id: g }, { selected: true });
    this.selected = next;
    this.labels.draw();
  }

  async showOutline(outline: GeoJSON | null): Promise<void> {
    await this.ready;
    if (this.removed) return;
    const src = this.map.getSource("mpo") as maplibregl.GeoJSONSource | undefined;
    src?.setData((outline ?? { type: "FeatureCollection", features: [] }) as never);
  }

  /** Zooms to a bounding box `[west, south, east, north]`. */
  async fitTo(bounds: [number, number, number, number] | null): Promise<void> {
    await this.ready;
    if (!bounds || this.removed) return;
    this.map.fitBounds(bounds, { padding: 36, maxZoom: 9, duration: 0 });
  }

  resize(): void {
    this.map.resize();
  }
}

/** The bounding box of features in a GeoJSON collection, or null. */
export function bboxOf(gj: GeoJSON, keep?: (props: Record<string, unknown>) => boolean): [number, number, number, number] | null {
  // Two boxes are kept: one in plain longitudes, and one with western
  // longitudes moved past 180. An area that crosses the 180th meridian (the
  // western Aleutians) spans nearly 360 degrees in the first and a few
  // degrees in the second; the narrower box is the right one to zoom to.
  let b: [number, number, number, number] = [Infinity, Infinity, -Infinity, -Infinity];
  let east: [number, number] = [Infinity, -Infinity];
  const visit = (c: unknown): void => {
    if (Array.isArray(c) && typeof c[0] === "number") {
      const [x, y] = c as [number, number];
      b = [Math.min(b[0], x), Math.min(b[1], y), Math.max(b[2], x), Math.max(b[3], y)];
      const shifted = x < 0 ? x + 360 : x;
      east = [Math.min(east[0], shifted), Math.max(east[1], shifted)];
    } else if (Array.isArray(c)) {
      c.forEach(visit);
    }
  };
  for (const f of gj.features as { properties: Record<string, unknown>; geometry: { coordinates: unknown } }[]) {
    if (keep && !keep(f.properties)) continue;
    visit(f.geometry.coordinates);
  }
  if (!Number.isFinite(b[0])) return null;
  return east[1] - east[0] < b[2] - b[0] ? [east[0], b[1], east[1], b[3]] : b;
}
