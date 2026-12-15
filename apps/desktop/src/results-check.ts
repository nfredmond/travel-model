// The Reality check view of the results screen: the model beside observed
// data, as `reality_check.json` in the run folder holds it. For each
// comparison it shows the model value, the observed value, and the
// difference in the comparison's own tables, the published guideline ranges
// where one exists, and the notes and sources. Nothing here judges a
// result: there is no pass or fail mark, color, or wording, and a guideline
// is printed as its source words it.

import { roadSearchKey } from "./map-labels";
import type { CheckCell, CheckTable, Comparison, Guideline, RealityCheck, RunSummary } from "./api";
import { count, el, fixed, headRow, plural, scrollTable } from "./dom";

/** What follows a column's heading, so each number has its unit. */
const UNIT: Record<string, string> = {
  count: "",
  percent: ", percent",
  percent_points: ", percentage points",
  percent_difference: ", percent",
  minutes: ", minutes",
  miles: ", miles",
  vehicle_miles: ", vehicle miles",
  ratio: "",
  text: "",
};

const DECIMALS: Record<string, number> = {
  count: 0,
  percent: 2,
  percent_points: 2,
  percent_difference: 2,
  minutes: 1,
  miles: 1,
  vehicle_miles: 0,
  ratio: 2,
};

/** Rows shown before the rest of a long table is asked for. */
const ROWS_SHOWN = 25;

function cellNode(cell: CheckCell, unit: string): HTMLElement {
  if (cell.number !== undefined) return el("td", { class: "num", text: fixed(cell.number, DECIMALS[unit] ?? 2) });
  if (cell.text !== undefined) return el("td", { text: cell.text });
  // A value that does not exist, with the reason the check gives.
  return el("td", { class: "missing", text: `None: ${cell.missing ?? "no reason recorded"}` });
}

type InspectRoad = (id: number, label: string, source: HTMLButtonElement) => void;

function tableNode(t: CheckTable, comparison: string, inspect: InspectRoad): HTMLElement {
  const caption = `${comparison}: ${t.title}`;
  const routeTable = t.key === "route_differences";
  const linkIndex = routeTable ? t.columns.findIndex((c) => c.key === "example_link") : -1;
  const headings = t.columns.map((c) => c.label + (UNIT[c.unit] ?? ""));
  const build = (rows: CheckTable["rows"]): HTMLTableElement => {
    const table = el("table", { class: routeTable ? "route-table" : undefined });
    table.append(el("caption", { text: t.title }));
    const titles = headings.map((h, i) => t.columns[i].unit === "text" ? h : "#" + h);
    if (linkIndex >= 0) titles.splice(linkIndex, 1);
    table.append(headRow([routeTable ? "State, year, HPMS route and example road" : "", ...titles]));
    const body = el("tbody");
    for (const row of rows) {
      const rowName = el("th", { class: row.label.startsWith("  ") ? "indent" : undefined, attrs: { scope: "row" } }, el("span", { text: row.label.trim() }));
      const tr = el("tr", {}, rowName);
      row.cells.forEach((cell, i) => {
        if (i === linkIndex) {
          const id = Number(cell.text);
          if (Number.isSafeInteger(id) && id > 0) {
            const button = el("button", { text: `Show link ${id}`, attrs: { type: "button", "aria-label": `Show link ${id} on the map for ${row.label}` } });
            button.addEventListener("click", () => inspect(id, row.label, button));
            rowName.append(button);
          } else {
            rowName.append(el("span", { class: "hint block", text: cell.missing ?? "Road link unavailable" }));
          }
          return;
        }
        const value = cellNode(cell, t.columns[i]?.unit ?? "text");
        if (routeTable) value.prepend(el("span", { class: "route-field", text: headings[i], attrs: { "aria-hidden": "true" } }));
        tr.append(value);
      });
      body.append(tr);
    }
    table.append(body);
    return table;
  };
  const box = el("div");
  if (routeTable) {
    const search = el("input", { attrs: { type: "search", id: "route-filter", autocomplete: "off" } });
    const status = el("p", { class: "hint", attrs: { role: "status" } });
    const results = el("div");
    const more = el("button", { attrs: { type: "button" } });
    box.append(el("h4", { text: "Daily vehicle-mile differences by route" }),
      el("p", { text: "The largest gaps in daily vehicle miles appear first. Positive values mean the model assigns more traffic than the count indicates. These totals exclude sections used directly to set boundary demand." }),
      el("p", { class: "hint", text: "Select a link to inspect one location on the route. The state’s route ID can differ from the posted road number." }),
      el("div", { class: "field" }, el("label", { text: "Find a state, year, HPMS route ID or example road", attrs: { for: "route-filter" } }), search),
      status, results, more);
    const keys = t.rows.map((row) => roadSearchKey(row.label));
    let limit = ROWS_SHOWN;
    const render = (): void => {
      const needle = roadSearchKey(search.value);
      const rows = needle ? t.rows.filter((_, i) => keys[i].includes(needle)) : t.rows;
      const displayed = rows.slice(0, limit);
      status.textContent = rows.length === 0 ? "No matching routes. Try a shorter name or route number." :
        `Showing ${count(displayed.length)} of ${plural(rows.length, "route", "routes")}${needle ? " matching your search" : ""}.`;
      results.replaceChildren(...(rows.length ? [scrollTable(build(displayed), caption)] : []));
      more.hidden = rows.length <= limit;
      more.textContent = `Show ${count(Math.min(ROWS_SHOWN, Math.max(0, rows.length - limit)))} more routes`;
    };
    search.addEventListener("input", () => { limit = ROWS_SHOWN; render(); });
    more.addEventListener("click", () => {
      const previous = limit;
      limit += ROWS_SHOWN;
      render();
      const first = results.querySelectorAll<HTMLTableRowElement>("tbody tr")[previous];
      if (first) {
        first.setAttribute("tabindex", "-1");
        first.focus();
      }
    });
    render();
    return box;
  }
  const draw = (limit: number): void => {
    const parts: HTMLElement[] = [scrollTable(build(t.rows.slice(0, limit)), caption)];
    if (t.rows.length > limit) {
      const more = el("button", { text: `Show all ${count(t.rows.length)} rows`, attrs: { type: "button", "aria-label": `Show all ${count(t.rows.length)} rows of ${t.title}` } });
      more.addEventListener("click", () => draw(t.rows.length));
      parts.push(el("p", { class: "hint" }, `The first ${ROWS_SHOWN} of ${count(t.rows.length)} rows are shown. `, more));
    }
    box.replaceChildren(...parts);
  };
  draw(ROWS_SHOWN);
  return box;
}

function guidelineTable(list: Guideline[], comparison: string): HTMLElement {
  const caption = `${comparison}: published guideline ranges`;
  const table = el("table");
  table.append(el("caption", { text: "Published guideline ranges" }), headRow(["Measure", "Applies to", "Range, as printed", "Source"]));
  const body = el("tbody");
  for (const g of list) {
    const c = g.citation;
    body.append(
      el(
        "tr",
        {},
        el("th", { text: g.measure, attrs: { scope: "row" } }),
        el("td", { text: g.applies_to }),
        el("td", { text: g.range }),
        el("td", {}, `${c.publisher}, ${c.year}. ${c.document}. ${c.location}.`, el("span", { class: "url block", text: c.url })),
      ),
    );
  }
  table.append(body);
  return scrollTable(table, caption);
}

function comparisonNode(c: Comparison, index: number, inspect: InspectRoad): HTMLElement {
  const id = `check-${index}`;
  const section = el("section", { class: "comparison", attrs: { "aria-labelledby": id } });
  section.append(el("h3", { text: c.target ? `${c.title} (a target, not a check)` : c.title, attrs: { id } }));
  if (c.target) section.append(el("p", { class: "notice", text: c.target }));
  if (c.summary.length > 0) section.append(el("ul", { class: "summary" }, ...c.summary.map((s) => el("li", { text: s }))));
  for (const t of c.tables) section.append(tableNode(t, c.title, inspect));
  if (c.guidelines.length > 0) {
    section.append(guidelineTable(c.guidelines, c.title));
  } else {
    section.append(el("p", { class: "hint", text: "No published guideline range is listed for this comparison." }));
  }
  if (c.notes.length > 0) {
    section.append(el("h4", { text: "How to read this comparison" }), el("ul", {}, ...c.notes.map((n) => el("li", { text: n }))));
  }
  if (c.sources.length > 0) {
    section.append(
      el("h4", { text: "Observed data" }),
      el("ul", {}, ...c.sources.map((s) => el("li", {}, el("strong", { text: s.dataset }), `. ${s.publisher}, ${s.vintage}. ${s.detail}`))),
    );
  }
  return section;
}

const SHARE_LABEL: Record<string, string> = {
  "0": "Households with no vehicle",
  "1": "Households with 1 vehicle",
  "2": "Households with 2 vehicles",
  "3": "Households with 3 vehicles",
  "4+": "Households with 4 or more vehicles",
  drove_alone: "Workers who drove alone",
  carpool: "Workers who carpooled",
  transit: "Workers who took transit",
  walk: "Workers who walked",
  bicycle: "Workers who bicycled",
};

/** The targets as the run measured them after its last loop, and each constant it moved, from summary.json. */
function adjustmentTables(adj: NonNullable<RunSummary["constant_adjustment"]>): HTMLElement[] {
  const parts: HTMLElement[] = [];
  const after = adj.after_final_loop;
  if (after) {
    const rows: [string, string, string, string][] = [];
    for (const x of [...(after.auto ?? []), ...(after.mode ?? [])]) rows.push([`${SHARE_LABEL[x.key] ?? x.key}, percent`, fixed(x.model, 2), fixed(x.target, 2), fixed(x.model - x.target, 2)]);
    if (after.distance) rows.push(["Mean straight-line home-to-work distance inside the region, miles", fixed(after.distance.model, 2), fixed(after.distance.target, 2), fixed(after.distance.model - after.distance.target, 2)]);
    const caption = "Targets after the final feedback loop";
    const table = el("table");
    table.append(
      el("caption", { text: caption }),
      headRow(["Target", "#Model", "#Target", "#Model minus target"]),
      el("tbody", {}, ...rows.map(([l, m, t, d]) => el("tr", {}, el("th", { text: l, attrs: { scope: "row" } }), el("td", { class: "num", text: m }), el("td", { class: "num", text: t }), el("td", { class: "num", text: d })))),
    );
    parts.push(scrollTable(table, caption));
  }
  const constants = adj.constants ?? [];
  if (constants.length > 0) {
    const caption = `${constants.length} constants and distance terms, borrowed and adjusted`;
    const table = el("table");
    table.append(
      el("caption", { text: caption }),
      headRow(["Name in the coefficient file", "File", "Aimed at", "#Borrowed", "#Adjusted"]),
      el(
        "tbody",
        {},
        ...constants.map((c) =>
          el("tr", {}, el("th", { attrs: { scope: "row" } }, el("code", { text: c.name })), el("td", {}, el("code", { text: c.file })), el("td", { text: c.target.replace(":", ": ").replaceAll("_", " ") }), el("td", { class: "num", text: fixed(c.borrowed, 3) }), el("td", { class: "num", text: fixed(c.adjusted, 3) })),
        ),
      ),
    );
    parts.push(el("details", {}, el("summary", { text: `Show the ${constants.length} constants and distance terms the run moved` }), scrollTable(table, caption), adj.files ? el("p", { class: "hint", text: `The adjusted files are in ${adj.files}.` }) : null));
  }
  return parts;
}

export function renderCheckPanel(panel: HTMLElement, check: RealityCheck, inspect: InspectRoad, adjusted?: RunSummary["constant_adjustment"]): void {
  const parts: HTMLElement[] = [el("h2", { text: "Reality check", attrs: { tabindex: "-1" } })];
  if (!check.computed) {
    parts.push(
      el("p", {
        class: "notice",
        text: check.problem
          ? `The reality check for this run could not be read, so it is not shown. ${check.problem}`
          : "The reality check has not been computed for this run: the run folder has no reality_check.json. Nothing on this page compares the model with observed data.",
      }),
      el("p", {
        text: "When a run has one, this view sets the model beside the American Community Survey, LODES home-to-work flows, HPMS traffic counts, and National Transit Database boardings, with the published guideline range for each measure that has one.",
      }),
    );
    panel.replaceChildren(...parts);
    return;
  }
  const comparisons = check.comparisons ?? [];
  const notRun = check.not_run ?? [];
  const unobserved = check.unobserved ?? [];
  parts.push(
    el("p", { class: "lead", text: check.model_label ?? "" }),
    el("p", {
      text: `Each comparison sets the model beside a public dataset that observes the same thing: the model value, the observed value, and the difference. Where a published guideline gives a range for the measure, it is printed as its source words it. The guidelines were written for models calibrated to local counts and surveys, which this model is not; each comparison's notes say how to read it. ${plural(comparisons.length, "comparison was", "comparisons were")} made and ${notRun.length === 0 ? "none was left out" : `${plural(notRun.length, "was", "were")} not`}.`,
    }),
  );
  if (comparisons.length > 0) {
    parts.push(el("nav", { attrs: { "aria-label": "Comparisons" } }, el("ul", { class: "inline-list" }, ...comparisons.map((c, i) => el("li", {}, el("a", { text: c.title, attrs: { href: `#check-${i}`, "data-jump": `check-${i}` } }))))));
  }
  if (check.adjustment) {
    const title = (key: string) => comparisons.find((c) => c.key === key)?.title ?? key;
    parts.push(
      el("h3", { text: "Constants adjusted to local data" }),
      el("ul", {}, ...check.adjustment.summary.map((s) => el("li", { text: s }))),
      el("p", {}, el("strong", { text: "Used as targets: " }), `${check.adjustment.targets.map(title).join(", ")}.`),
      el("p", {}, el("strong", { text: "Not targets, so they say something about the adjusted model: " }), `${check.adjustment.checks.map(title).join(", ")}.`),
      ...(adjusted ? adjustmentTables(adjusted) : []),
    );
  }
  comparisons.forEach((c, i) => parts.push(comparisonNode(c, i, inspect)));

  parts.push(el("h3", { text: "Comparisons not made" }));
  if (notRun.length === 0) parts.push(el("p", { text: "None. Every comparison the app knows was made for this run." }));
  else parts.push(el("ul", {}, ...notRun.map((n) => el("li", {}, el("strong", { text: `${n.title}: ` }), n.reason))));

  parts.push(el("h3", { text: "What no public source observes" }));
  if (unobserved.length === 0) {
    parts.push(el("p", { text: "The run lists nothing here." }));
  } else {
    parts.push(el("p", { text: "These parts of the model cannot be checked against any public data this app reads. They rest on the borrowed coefficients alone." }));
    for (const u of unobserved) {
      parts.push(
        el(
          "div",
          { class: "unobserved" },
          el("h4", { text: u.topic }),
          el("dl", {}, el("dt", { text: "What is not observed" }), el("dd", { text: u.gap }), el("dt", { text: "What the model does instead" }), el("dd", { text: u.model_does }), el("dt", { text: "What you can do" }), el("dd", { text: u.planner_can })),
        ),
      );
    }
  }
  panel.replaceChildren(...parts);
  // The screen's address is the screen name, so links inside the view move
  // focus themselves instead of changing the address.
  for (const a of panel.querySelectorAll<HTMLAnchorElement>("[data-jump]")) {
    a.addEventListener("click", (e) => {
      e.preventDefault();
      const target = document.getElementById(a.dataset.jump ?? "");
      if (!target) return;
      target.setAttribute("tabindex", "-1");
      target.focus();
      target.scrollIntoView({ block: "start" });
    });
  }
}
