// Charts for the results screen, drawn as SVG with no chart package. Each
// chart is drawn at the width of its box in CSS pixels and drawn again when
// the box changes width, so its text keeps one size at any window width or
// zoom. Colors come from CSS classes (see styles.css), so both color
// schemes work and nothing depends on color alone: every bar and point
// carries its number as text, and a table beside each chart holds the same
// numbers.

const SVG = "http://www.w3.org/2000/svg";
let nextId = 0;

function svg<K extends keyof SVGElementTagNameMap>(tag: K, attrs: Record<string, string | number> = {}, text?: string): SVGElementTagNameMap[K] {
  const node = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, String(v));
  if (text !== undefined) node.textContent = text;
  return node;
}

/** Draws into `host` now and whenever its width changes. */
function responsive(host: HTMLElement, draw: (width: number) => SVGSVGElement): void {
  let last = -1;
  const redraw = (): void => {
    const width = Math.max(240, Math.floor(host.clientWidth));
    // A hidden panel has no width; it is drawn when it is shown.
    if (host.clientWidth === 0 || width === last) return;
    last = width;
    host.replaceChildren(draw(width));
  };
  new ResizeObserver(redraw).observe(host);
  redraw();
}

/** Round numbers that span 0 to at least `max`: the step and the top. */
export function niceScale(max: number, ticks = 4): { step: number; top: number } {
  if (!(max > 0)) return { step: 1, top: 1 };
  const raw = max / ticks;
  const power = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * power).find((s) => s >= raw) ?? 10 * power;
  return { step, top: Math.ceil(max / step - 1e-9) * step };
}

function frame(width: number, height: number, title: string, description: string): SVGSVGElement {
  const id = `chart-${nextId++}`;
  const root = svg("svg", { width, height, viewBox: `0 0 ${width} ${height}`, role: "img", "aria-labelledby": `${id}-t ${id}-d`, class: "chart" });
  root.append(svg("title", { id: `${id}-t` }, title), svg("desc", { id: `${id}-d` }, description));
  return root;
}

export interface Bar {
  label: string;
  value: number;
  /** The value as text, drawn at the end of the bar. */
  text: string;
}

export interface BarChartSpec {
  title: string;
  /** One sentence a screen reader hears in place of the picture. */
  description: string;
  bars: Bar[];
  /** Formats a number on the value axis. */
  tick: (v: number) => string;
  axisLabel: string;
}

/** Horizontal bars, one per row, each with its value at its end. */
export function barChart(host: HTMLElement, spec: BarChartSpec): void {
  responsive(host, (width) => {
    // In a narrow box the label sits above its bar instead of beside it.
    const stacked = width < 420;
    const labelWidth = stacked ? 0 : Math.min(170, Math.max(...spec.bars.map((b) => b.label.length)) * 7.5 + 12);
    const valueWidth = Math.max(...spec.bars.map((b) => b.text.length)) * 7.5 + 10;
    const left = labelWidth + 4;
    const right = valueWidth + 4;
    const plot = Math.max(60, width - left - right);
    const row = stacked ? 44 : 28;
    const top = 6;
    const bottom = 40;
    const height = top + row * spec.bars.length + bottom;
    const { step, top: maxTick } = niceScale(Math.max(...spec.bars.map((b) => b.value), 0), plot < 220 ? 2 : 4);
    const x = (v: number): number => left + (plot * v) / maxTick;
    const root = frame(width, height, spec.title, spec.description);
    const axisY = top + row * spec.bars.length;
    for (let v = 0; v <= maxTick + step / 2; v += step) {
      root.append(svg("line", { x1: x(v), x2: x(v), y1: top, y2: axisY, class: v === 0 ? "chart-axis" : "chart-grid" }));
      root.append(svg("text", { x: x(v), y: axisY + 16, "text-anchor": v === 0 ? "start" : "middle", class: "chart-tick" }, spec.tick(v)));
    }
    root.append(svg("text", { x: left, y: axisY + 34, class: "chart-tick" }, spec.axisLabel));
    spec.bars.forEach((b, i) => {
      const y0 = top + row * i;
      const barHeight = 16;
      const barY = stacked ? y0 + 22 : y0 + (row - barHeight) / 2;
      if (stacked) root.append(svg("text", { x: left, y: y0 + 16, class: "chart-label" }, b.label));
      else root.append(svg("text", { x: labelWidth, y: barY + 12, "text-anchor": "end", class: "chart-label" }, b.label));
      const w = Math.max(1, x(b.value) - x(0));
      root.append(svg("rect", { x: x(0), y: barY, width: w, height: barHeight, class: "chart-bar" }));
      root.append(svg("text", { x: x(0) + w + 5, y: barY + 12, class: "chart-value" }, b.text));
    });
    return root;
  });
}

export interface ConvergencePoint {
  iteration: number;
  /** Shown under the iteration number, for example `every household`. */
  note: string;
  /** The same in a few characters, for a narrow chart: `25%` or `all`. */
  shortNote: string;
  volume: number | null;
  skim: number | null;
}

export interface ConvergenceSpec {
  title: string;
  description: string;
  points: ConvergencePoint[];
  threshold: number;
}

/**
 * Change between feedback iterations, in percent: link volumes as filled
 * circles, road travel times as open diamonds, and the stop threshold as a
 * dashed line. An iteration with no measured change says so in words.
 */
export function convergenceChart(host: HTMLElement, spec: ConvergenceSpec): void {
  responsive(host, (width) => {
    const left = 46;
    const right = 12;
    const n = spec.points.length;
    const plotW = width - left - right;
    // In a narrow chart the words under each column would run into each
    // other, so they are shortened and spelled out once under the axis.
    const narrow = plotW / Math.max(1, n) < 112;
    // Room above the plot for the key (two rows) and the axis title.
    const top = 70;
    const bottom = narrow ? 92 : 58;
    const plotH = 182;
    const height = top + plotH + bottom;
    const values = spec.points.flatMap((p) => [p.volume, p.skim]).filter((v): v is number => v !== null);
    const { step, top: maxTick } = niceScale(Math.max(spec.threshold * 1.25, ...values), 4);
    const y = (v: number): number => top + plotH - (plotH * v) / maxTick;
    const x = (i: number): number => left + (plotW * (i + 0.5)) / n;
    // The lines join the points where they are drawn: link volumes a little left of center, travel times a little right.
    const shift = { a: -9, b: 9 };
    const root = frame(width, height, spec.title, spec.description);

    // The key: shape and words, never color alone.
    root.append(svg("circle", { cx: left + 6, cy: 12, r: 5, class: "chart-point-a" }), svg("text", { x: left + 16, y: 16, class: "chart-label" }, "Link volumes"));
    const dx = left + 6;
    root.append(svg("path", { d: diamond(dx, 30, 6), class: "chart-point-b" }), svg("text", { x: left + 16, y: 34, class: "chart-label" }, "Road travel times"));

    for (let v = 0; v <= maxTick + step / 2; v += step) {
      root.append(svg("line", { x1: left, x2: left + plotW, y1: y(v), y2: y(v), class: v === 0 ? "chart-axis" : "chart-grid" }));
      root.append(svg("text", { x: left - 6, y: y(v) + 4, "text-anchor": "end", class: "chart-tick" }, trimNumber(v)));
    }
    root.append(svg("text", { x: 4, y: top - 12, class: "chart-tick" }, "Change between iterations, percent"));
    root.append(svg("line", { x1: left, x2: left + plotW, y1: y(spec.threshold), y2: y(spec.threshold), class: "chart-threshold" }));
    root.append(svg("text", { x: left + plotW, y: y(spec.threshold) - 5, "text-anchor": "end", class: "chart-tick" }, `Feedback target below ${trimNumber(spec.threshold)} percent`));

    const line = (pick: (p: ConvergencePoint) => number | null, cls: string, dx: number): void => {
      const pts = spec.points.map((p, i) => ({ v: pick(p), i })).filter((p) => p.v !== null);
      if (pts.length > 1) root.append(svg("polyline", { points: pts.map((p) => `${x(p.i) + dx},${y(p.v!)}`).join(" "), class: cls }));
    };
    line((p) => p.volume, "chart-line-a", shift.a);
    line((p) => p.skim, "chart-line-b", shift.b);

    spec.points.forEach((p, i) => {
      const cx = x(i);
      root.append(svg("text", { x: cx, y: top + plotH + 18, "text-anchor": "middle", class: "chart-label" }, narrow ? String(p.iteration) : `Iteration ${p.iteration}`));
      root.append(svg("text", { x: cx, y: top + plotH + 34, "text-anchor": "middle", class: "chart-tick" }, narrow ? p.shortNote : p.note));
      if (p.volume === null && p.skim === null) {
        root.append(svg("text", { x: cx, y: top + plotH - 8, "text-anchor": "middle", class: "chart-tick" }, narrow ? "n/m" : "not measured"));
        return;
      }
      // The two points sit side by side, each with its number on its own
      // side, so the numbers never cross each other. A number beside a
      // point near the axis is raised clear of the axis line.
      const textY = (v: number): number => (y(v) > top + plotH - 10 ? y(v) - 8 : y(v) + 4);
      if (p.volume !== null) {
        root.append(svg("circle", { cx: cx - 9, cy: y(p.volume), r: 5, class: "chart-point-a" }));
        root.append(svg("text", { x: cx - 18, y: textY(p.volume), "text-anchor": "end", class: "chart-value" }, trimNumber(p.volume, 2)));
      }
      if (p.skim !== null) {
        root.append(svg("path", { d: diamond(cx + 9, y(p.skim), 6), class: "chart-point-b" }));
        root.append(svg("text", { x: cx + 18, y: textY(p.skim), class: "chart-value" }, trimNumber(p.skim, 2)));
      }
    });
    if (!narrow) return root;
    root.append(svg("text", { x: 4, y: top + plotH + 54, class: "chart-tick" }, "Iteration, and under it the share"));
    root.append(svg("text", { x: 4, y: top + plotH + 69, class: "chart-tick" }, "of households simulated."));
    root.append(svg("text", { x: 4, y: top + plotH + 84, class: "chart-tick" }, "n/m: not measured."));
    return root;
  });
}

function diamond(cx: number, cy: number, r: number): string {
  return `M${cx},${cy - r} L${cx + r},${cy} L${cx},${cy + r} L${cx - r},${cy} Z`;
}

/** A number with up to `decimals` decimals and no trailing zeros. */
function trimNumber(v: number, decimals = 2): string {
  return v.toLocaleString("en-US", { maximumFractionDigits: decimals });
}
