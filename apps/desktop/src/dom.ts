// Small DOM helpers. All text goes in with textContent, never as HTML.

import type { Download, ReportView, ZonePreview } from "./api";

type Child = Node | string | null | undefined | false;

export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props: { class?: string; text?: string; attrs?: Record<string, string> } = {},
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (props.class) node.className = props.class;
  if (props.text !== undefined) node.textContent = props.text;
  for (const [k, v] of Object.entries(props.attrs ?? {})) node.setAttribute(k, v);
  for (const c of children) {
    if (c === null || c === undefined || c === false) continue;
    node.append(typeof c === "string" ? document.createTextNode(c) : c);
  }
  return node;
}

/** Replaces a node's children, leaving out any that are null or false. */
export function fill(parent: HTMLElement, ...children: Child[]): void {
  parent.replaceChildren(...children.filter((c): c is Node | string => c !== null && c !== undefined && c !== false));
}

export function byId<T extends HTMLElement = HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (!node) throw new Error(`missing element #${id}`);
  return node as T;
}

export function bytes(n: number): string {
  if (n >= 1e9) return `${(n / 1e9).toFixed(2)} GB`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(1)} MB`;
  if (n >= 1e3) return `${Math.round(n / 1e3)} KB`;
  return `${n} bytes`;
}

export function downloadSize(r: ReportView): string {
  const n = r.known_bytes;
  if (n <= 0) return "size unknown";
  const minimum = !r.complete || r.unknown_sizes > 0 || r.size_probe_failures > 0
    || r.not_sized_steps.length > 0 || r.range_read_files > 0 || r.to_download.some(f => f.is_listing);
  if (!minimum) return bytes(n);
  // Round a lower bound down to the unit shown by bytes().
  const unit = n >= 1e9 ? 1e7 : n >= 1e6 ? 1e5 : n >= 1e3 ? 1e3 : 1;
  return `at least ${bytes(n - n % unit)}`;
}

/** Give the same lower bound before downloading inputs and before starting a run. */
export function modelSize({ zones, year, base_bytes }: ZonePreview): HTMLParagraphElement {
  if (zones === 0) {
    return el("p", { class: "notice", text: `The ${year} Census boundaries contain no block groups with land. Check the selected counties and data before running.` });
  }
  const large = base_bytes === null || base_bytes >= 1_000_000_000;
  const summary = `${plural(zones, "zone", "zones")} and ${plural(zones * zones, "zone pair", "zone pairs")} from ${year} Census block groups with land.`;
  const estimate = base_bytes === null ? "The base travel tables exceed the size this app can estimate."
    : `The base travel tables alone use about ${bytes(base_bytes)} of memory. Household choices, transit and assignment need more.`;
  const caution = large ? " For a large region, try one worker in Model settings or start with fewer counties." : "";
  return el("p", { class: large ? "notice" : "hint" }, el("strong", { text: summary }), " ", estimate, caution);
}

/** One line per active file. Leave progress indeterminate when a server omits the size. */
export function downloadLine(d: Download): HTMLParagraphElement {
  const bar = el("progress", { attrs: { "aria-label": `Downloading ${d.label}` } });
  if (d.bytes_total) {
    bar.max = d.bytes_total;
    bar.value = d.bytes_done;
  }
  const total = d.bytes_total ? ` of ${bytes(d.bytes_total)}` : "";
  return el("p", { class: "progress-line" }, bar, ` ${d.label} (${bytes(d.bytes_done)}${total})`);
}

export function count(n: number): string {
  // `Math.round(-0.2)` is -0, which would print as "-0".
  return (n === 0 ? 0 : n).toLocaleString("en-US");
}

/** Square meters to square miles, one decimal. */
export function sqmi(m2: number): string {
  return (m2 / 2_589_988.110336).toLocaleString("en-US", { maximumFractionDigits: 1, minimumFractionDigits: 1 });
}

/** A vintage as a planner reads it: `2020-2024` becomes `2020 to 2024`. */
export function vintage(v: string): string {
  const span = /^(\d{4})-(\d{4})$/.exec(v);
  if (span) return `${span[1]} to ${span[2]}`;
  const stamp = /^(\d{4}-\d{2}-\d{2})T/.exec(v);
  if (stamp) return `data as of ${stamp[1]}`;
  return v;
}

export function day(utc: string): string {
  return utc.slice(0, 10);
}

/** The first clause of a license text, for a table cell. */
export function termsSummary(t: string): string {
  // End at a colon, a semicolon, or a period that ends a sentence (so
  // "17 U.S.C. 105" stays whole).
  const cut = t.search(/[:;]\s|\.\s+(?=[A-Z])|\.$/);
  const head = cut > 0 ? t.slice(0, cut) : t;
  return head.length > 80 ? `${head.slice(0, 77)}...` : head;
}

type SourceTerms = { title: string; license: string };

/** An attribution identifies a publisher. It cannot establish reuse rights. */
export function missingTerms(records: SourceTerms[]): string[] {
  return records.filter(r => {
    // Earlier releases kept blank fields with their provenance labels.
    const terms = (r.license ?? "").split(";").map(part => part.trim().toLowerCase());
    if (terms[0]?.startsWith("no terms stated:")) return true;
    return terms.every(t => !t || t === "not stated" || t === "feed_license in the feed's feed_info.txt:"
      || t === "license named in the mobility database catalog:");
  }).map(r => r.title);
}

export function sharingNotice(records: SourceTerms[]): HTMLElement[] {
  const missing = missingTerms(records);
  if (!missing.length) return [];
  return [el("aside", { class: "notice", attrs: { "aria-label": "Missing reuse terms" } },
    el("strong", { text: `No terms recorded for ${plural(missing.length, "file", "files")}.` }),
    " Check the publisher’s terms before sharing these files or data derived from them. A citation alone does not grant permission.",
    el("details", {}, el("summary", { text: "Files to check" }),
      el("ul", {}, ...missing.map(title => el("li", { text: title })))))];
}

export function plural(n: number, one: string, many: string): string {
  return `${count(n)} ${n === 1 ? one : many}`;
}

/** A number with a fixed count of decimals and thousands separators. */
export function fixed(n: number, decimals: number): string {
  const text = n.toLocaleString("en-US", { minimumFractionDigits: decimals, maximumFractionDigits: decimals });
  // A small negative number that rounds to zero is shown as zero, not "-0.00".
  return /^-0(\.0*)?$/.test(text) ? text.slice(1) : text;
}

/** A share from 0 to 1 as a percentage with one decimal: `0.4772` becomes `47.7`. */
export function percent(share: number): string {
  return fixed(100 * share, 1);
}

/** A span of time as a planner reads it: `20 minutes 37 seconds`. */
export function duration(seconds: number): string {
  if (seconds < 0.95) return "under 1 second";
  const s = Math.round(seconds);
  const unit = (n: number, one: string): string => `${n} ${one}${n === 1 ? "" : "s"}`;
  const [h, m, sec] = [Math.floor(s / 3600), Math.floor(s / 60) % 60, s % 60];
  if (h > 0) return `${unit(h, "hour")} ${unit(m, "minute")}`;
  if (m > 0) return `${unit(m, "minute")} ${unit(sec, "second")}`;
  return unit(sec, "second");
}

/** `2026-11-15T21:30:45Z` as `2026-11-15 21:30 UTC`. */
export function utcMinute(utc: string | null | undefined): string {
  if (!utc) return "not recorded";
  const m = /^(\d{4}-\d{2}-\d{2})T(\d{2}:\d{2})/.exec(utc);
  return m ? `${m[1]} ${m[2]} UTC` : utc;
}

/** A table inside a focusable, labelled region, so a wide table scrolls by keyboard and the page does not. */
export function scrollTable(table: HTMLTableElement, label: string): HTMLElement {
  return el("div", { class: "table-scroll", attrs: { tabindex: "0", role: "region", "aria-label": label } }, table);
}

/**
 * A header row. A column whose name starts with `#` is right-aligned
 * (numbers). An empty name makes an empty corner cell, for a table whose
 * rows have their own headers.
 */
export function headRow(columns: string[]): HTMLElement {
  const tr = el("tr");
  for (const c of columns) {
    if (c === "") {
      tr.append(el("td"));
      continue;
    }
    const numeric = c.startsWith("#");
    tr.append(el("th", { class: numeric ? "num" : undefined, text: numeric ? c.slice(1) : c, attrs: { scope: "col" } }));
  }
  return el("thead", {}, tr);
}
