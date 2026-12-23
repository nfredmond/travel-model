// The engine supplies one role at a time. Its GeoJSON already follows
// travel direction, including the reversal of BA. No second reversal here.
import type { Map as MapLibre } from "maplibre-gl";
import type { Box } from "./map-labels";

export type Movement = "AB" | "BA" | "total";
type Point = { x: number; y: number };
export type CountFeature = {
  geometry: { type: "LineString"; coordinates: [number, number][] };
  properties: {
    site: string; link_id: number; a_node: number; b_node: number;
    role: "calibration" | "holdout"; direction: Movement;
    weekday_vehicles: number; modeled: number; difference: number;
    road_name: string | null; road_ref: string | null; source: string; date: string;
    assignable: boolean | null; boundary_station: number | null; shares_boundary_way: boolean;
    seed: string; adjusted: boolean;
  };
};
export type CountLayer = {
  type: "FeatureCollection"; role: "calibration" | "holdout"; submitted: number;
  matched: number; features: CountFeature[]; attribution: string; region: { name: string };
};

export const COLORS = {
  light: { under: "#005092", over: "#a93808", equal: "#404852", halo: "#ffffff" },
  dark: { under: "#7dcdff", over: "#ffb477", equal: "#dae0e8", halo: "#0b1016" },
};

export function signedError(n: number): string {
  if (n === 0) return "0";
  const sign = n < 0 ? "−" : "+";
  const size = Math.abs(n);
  return sign + (size < 0.05 ? size.toPrecision(2) : size.toLocaleString("en-US", { maximumFractionDigits: 1 }));
}

export function siteWarnings(p: CountFeature["properties"]): string[] {
  const notes: string[] = [];
  if (p.modeled === 0 && p.weekday_vehicles > 0) notes.push("No vehicles assigned. Check road access, direction and competing routes.");
  if (p.weekday_vehicles === 0 && p.modeled > 0) notes.push("No vehicles counted. Check the count and the road.");
  if (p.assignable === null) notes.push("This older study did not record whether trips could use this road.");
  if (p.boundary_station !== null) notes.push("Boundary station " + p.boundary_station + ". Counts here may already influence the model.");
  else if (p.shares_boundary_way) notes.push("This road shares an OpenStreetMap way with a boundary station. Check for prior use of the count.");
  return notes;
}

/** Use distance along the projected polyline so a bend or a repeated
 * vertex cannot put a marker between roads or reverse its arrow. */
export function lineMarker(points: Point[]): (Point & { angle: number }) | null {
  const lengths = points.slice(1).map((p, i) => Math.hypot(p.x - points[i].x, p.y - points[i].y));
  let left = lengths.reduce((total, length) => total + length, 0) / 2;
  if (!Number.isFinite(left) || left <= 0) return null;
  for (let i = 0; i < lengths.length; i++) {
    if (left <= lengths[i] && lengths[i] > 0) {
      const a = points[i], b = points[i + 1], t = left / lengths[i];
      return { x: a.x + t * (b.x - a.x), y: a.y + t * (b.y - a.y), angle: Math.atan2(b.y - a.y, b.x - a.x) };
    }
    left -= lengths[i];
  }
  return null;
}

export function byMovement(layer: CountLayer, role: CountLayer["role"]): Map<Movement, CountFeature[]> {
  if (layer.role !== role || !layer.matched || layer.matched !== layer.features.length) {
    throw Error("The map and the selected observation group disagree. Review the file again.");
  }
  const groups = new Map<Movement, CountFeature[]>();
  for (const f of layer.features) {
    const p = f.properties;
    if (p.role !== role || !["AB", "BA", "total"].includes(p.direction) ||
        !Number.isFinite(p.difference) || !Number.isFinite(p.modeled)) {
      throw Error("A mapped road has the wrong role, movement or volume. Review the file again.");
    }
    if (!groups.has(p.direction)) groups.set(p.direction, []);
    groups.get(p.direction)!.push(f);
  }
  for (const rows of groups.values()) {
    rows.sort((a, b) => Math.abs(b.properties.difference) - Math.abs(a.properties.difference));
  }
  return groups;
}

/** Draw the measured movements before the road labels. Both use the
 * same map projection, pixel ratio, collision boxes and move events. */
export class CountOverlay {
  features: CountFeature[] = [];
  selected: CountFeature | null = null;
  private hits: { box: Box; feature: CountFeature }[] = [];
  onPick?: (feature: CountFeature) => void;

  pick({ x, y }: Point): void {
    const hit = this.hits.find(({ box: [l, t, r, b] }) => l <= x && x <= r && t <= y && y <= b);
    if (hit) this.onPick?.(hit.feature);
  }

  draw(map: MapLibre, g: CanvasRenderingContext2D, dark: boolean, boxes: Box[]): void {
    this.hits = [];
    const { clientWidth: w, clientHeight: h } = map.getCanvas();
    const palette = dark ? COLORS.dark : COLORS.light;
    const base = map.getCenter().lng;
    const ordered = this.selected ? [this.selected, ...this.features.filter(f => f !== this.selected)] : this.features;
    const paths = ordered.map(feature => {
      const points = feature.geometry.coordinates.map(([lon, lat]) =>
        map.project([lon + 360 * Math.round((base - lon) / 360), lat]));
      const delta = feature.properties.difference;
      return { feature, points, color: delta < 0 ? palette.under : delta > 0 ? palette.over : palette.equal };
    });
    g.save();
    g.lineCap = "round";
    g.lineJoin = "round";
    // The selected road and larger errors have priority at a crossing.
    for (let i = paths.length - 1; i >= 0; i--) {
      const { feature, points, color } = paths[i];
      const size = feature === this.selected ? 7 : 4;
      g.beginPath();
      for (const p of points) g.lineTo(p.x, p.y);
      g.strokeStyle = palette.halo;
      g.lineWidth = size + 3;
      g.stroke();
      g.strokeStyle = color;
      g.lineWidth = size;
      g.stroke();
    }
    const available = (b: Box) => b[0] > 1 && b[1] > 1 && b[2] < w - 1 && b[3] < h - 1 &&
      !boxes.some(a => a[0] < b[2] + 3 && a[2] + 3 > b[0] && a[1] < b[3] + 3 && a[3] + 3 > b[1]);
    g.font = 'bold 12px "Segoe UI", system-ui, sans-serif';
    g.textBaseline = "middle";
    g.textAlign = "center";
    for (const { feature, points, color } of paths) {
      const mark = lineMarker(points);
      if (!mark) continue;
      const { x, y, angle } = mark;
      const box: Box = [x - 11, y - 11, x + 11, y + 11];
      if (!available(box)) continue;
      boxes.push(box);
      this.hits.push({ box, feature });
      g.save();
      g.translate(x, y);
      g.rotate(angle);
      g.beginPath();
      g.arc(0, 0, 10, 0, 2 * Math.PI);
      g.fillStyle = color;
      g.fill();
      g.strokeStyle = palette.halo;
      g.lineWidth = 2;
      g.stroke();
      g.beginPath();
      g.moveTo(-6, 0); g.lineTo(6, 0);
      for (const end of feature.properties.direction === "total" ? [-1, 1] : [1]) {
        g.moveTo(2 * end, -4); g.lineTo(6 * end, 0); g.lineTo(2 * end, 4);
      }
      g.stroke();
      g.restore();
      const label = signedError(feature.properties.difference);
      const half = Math.ceil(g.measureText(label).width / 2) + 6;
      for (const [cx, cy] of [[x + half + 15, y], [x - half - 15, y], [x, y - 26], [x, y + 26]]) {
        const chip: Box = [cx - half, cy - 11, cx + half, cy + 11];
        if (!available(chip)) continue;
        boxes.push(chip);
        this.hits.push({ box: chip, feature });
        g.beginPath();
        g.roundRect(chip[0], chip[1], half * 2, 22, 4);
        g.fillStyle = palette.halo;
        g.fill();
        g.strokeStyle = color;
        g.lineWidth = 1.5;
        g.stroke();
        g.fillStyle = color;
        g.fillText(label, cx, cy);
        break;
      }
    }
    // A street label with a light halo can obscure the highlighted road.
    // Reserve the selected path only after its arrow and number have drawn.
    if (this.selected && paths.length) {
      const points = paths[0].points;
      for (let i = 1; i < points.length; i++) {
        const a = points[i - 1], b = points[i];
        boxes.push([Math.min(a.x, b.x), Math.min(a.y, b.y), Math.max(a.x, b.x), Math.max(a.y, b.y)]);
      }
    }
    g.restore();
  }
}
