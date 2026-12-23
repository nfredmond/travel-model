// The Reality check view of the results screen: the model beside observed
// data, as `reality_check.json` in the run folder holds it. For each
// comparison it shows the model value, the observed value, and the
// difference in the comparison's own tables, the published guideline ranges
// where one exists, and the notes and sources. Nothing here judges a
// result: there is no pass or fail mark, color, or wording, and a guideline
// is printed as its source words it.

import { boundaryExposure, countyJobs, fitLine, fitNotes, NO_THROUGH_NOTE, SOURCE_ROLE, throughShortfall } from "./evidence";
import { convergenceMessage, verifiedConvergence } from "./diagnostics";
import { filterCounties, roadSearchKey } from "./map-labels";
import type { CheckCell, CheckTable, Comparison, Guideline, RunResults, RunSummary } from "./api";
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

export type InspectRoad = (id: number, label: string, source: HTMLButtonElement) => void;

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
  section.append(el("h3", { text: c.title, attrs: { id } }));
  if (SOURCE_ROLE[c.key]) section.append(el("p", { class: "role-note" },
    el("strong", { text: c.target ? "Adjustment target. " : "How the source relates to the model. " }), SOURCE_ROLE[c.key],
  ));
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

export const SHARE_LABEL: Record<string, string> = {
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
  if (adj.fit) {
    const { before, fixed_skim: last, final_loop: final } = adj.fit;
    const format = (v: number | null) => v === null ? "n/a" : fixed(v, 2);
    const caption = "Fit before adjustment, at the last pass and after congestion feedback";
    const table = el("table", { class: "fit-table" });
    const body = el("tbody");
    const issues: string[] = [];
    for (const [i, row] of final.rows.entries()) {
      const first = before.rows[i], fixedTime = last.rows[i];
      const distance = row.group === "commute_distance";
      const title = distance ? "Internal work distance, mi" : SHARE_LABEL[row.key] ?? row.key;
      const notes = fitNotes(row, first, fixedTime);
      if (notes.length && row.state !== "unavailable") issues.push(`${title}. ${notes.join(" ")}`);
      const state = { within: "Within", outside: "Outside", unavailable: "Unavailable" }[row.state];
      const td = (text: string) => el("td", { class: "num", text });
      const gap = row.difference === null ? "n/a" : `${row.difference > 0 ? "+" : ""}${format(row.difference)}${distance ? "%" : " pp"}`;
      body.append(el("tr", { class: `fit-${row.state}` },
        el("th", { attrs: { scope: "row" }, text: title }),
        td(format(first.target)), td(format(first.model)), td(format(fixedTime.model)), td(format(row.model)), td(gap),
        el("td", {}, el("strong", { text: state }),
          row.state === "unavailable" ? el("span", { class: "block hint", text: notes[0] }) : null),
      ));
    }
    table.append(el("caption", { text: caption }), headRow(["Measure", "#Target", "#Before", "#Last pass", "#Final", "#Final gap", "Final fit"]), body);
    parts.push(
      el("div", { class: "fit-summary" },
        el("div", {}, el("strong", { text: "Final model" }), el("span", { text: fitLine(final) })),
        el("div", {}, el("strong", { text: "Last pass with fixed travel times" }), el("span", { text: fitLine(last) })),
      ),
      el("p", { text: "A target can match during adjustment and move when congestion changes. These tolerances guide the adjustment. They do not measure forecast accuracy." }),
      el("p", { class: "hint", text: "Shares are percentages. The final gap is model minus target in percentage points (pp), or relative percent for distance. The tolerances are 0.5 pp for shares and 2% for distance. Missing pairs have no usable comparison." }),
      scrollTable(table, caption),
    );
    if (issues.length) parts.push(el("div", { class: "notice" }, el("strong", { text: "Review changes by target" }), el("ul", {}, ...issues.map(text => el("li", { text })))));
    parts.push(el("p", { class: "hint", text: "Before uses the borrowed constants with fixed congested travel times. Each side’s five commute modes sum to 100% after excluding taxi, ride hail and other unmatched means. Work distance is the mean straight-line distance for jobs inside the region. Work from home has a separate adjustment." }));
  } else {
    parts.push(el("p", { class: "notice", text: "This study does not have the records needed to assess all 11 targets under the current rules. Any available final values appear below." }));
  }
  if (adj.not_adjusted?.length) parts.push(el("ul", { class: "notice" }, ...adj.not_adjusted.map(text => el("li", { text }))));
  if (adj.sources?.length) parts.push(el("p", { class: "hint", text: `Target sources include ${adj.sources.join(", ")}.` }));
  if (!adj.fit && after) {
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
      headRow(["Name in the coefficient file", "File", "Aimed at", "#Borrowed", "#Adjusted", "#Change in minutes"]),
      el(
        "tbody",
        {},
        ...constants.map((c) =>
          el("tr", {}, el("th", { attrs: { scope: "row" } }, el("code", { text: c.name })), el("td", {}, el("code", { text: c.file })), el("td", { text: c.target.replace(":", ": ").replaceAll("_", " ") }), el("td", { class: "num", text: fixed(c.borrowed, 3) }), el("td", { class: "num", text: fixed(c.adjusted, 3) }), el("td", { class: "num", text: c.change_in_minutes_of_in_vehicle_time == null ? "n/a" : fixed(c.change_in_minutes_of_in_vehicle_time, 1) })),
        ),
      ),
    );
    parts.push(el("details", {}, el("summary", { text: `Show the ${constants.length} constants and distance terms the run moved` }), el("p", { class: "hint", text: "For mode constants, minutes express the change divided by the borrowed in-vehicle time coefficient. Large shifts may compensate for missing service or costs." }), scrollTable(table, caption), adj.files ? el("p", { class: "hint", text: `The adjusted files are in ${adj.files}.` }) : null));
  }
  return parts;
}

function outsideCountyTable(s: RunSummary): HTMLElement | null {
  const c = s.external_and_trucks?.commuting;
  if (!c?.basis?.outbound_read) return null;
  const data = countyJobs(s.external_and_trucks);
  if (!data) return el("p", { class: c.outside_counties ? "notice" : "hint",
    text: c.outside_counties ? "The county breakdown could not be reconciled with the job totals. Check the saved study."
      : "This study has no breakdown by outside county." });
  if (!data.rows.length) return el("p", { class: "hint", text: "The available job files record no jobs across this boundary." });
  const search = el("input", { attrs: { id: "outside-county-search", type: "search", autocomplete: "off", "aria-describedby": "outside-county-help" } });
  const status = el("p", { class: "hint", attrs: { role: "status" } });
  const results = el("div");
  const more = el("button", { attrs: { type: "button" } });
  const caption = "Primary jobs across the study boundary";
  const headline = "Where residents work and local workers live";
  const details = el("details", { class: "outside-counties" },
    el("summary", { text: headline }),
    el("p", { text: "Use these counties to test a wider study area. Check connecting roads, transit and destinations first. A job record does not tell you how often someone travels or which road they use." }),
    el("p", { class: "hint", text: `Each share uses only jobs across the boundary. Residents hold ${count(data.out)} recorded jobs elsewhere. People who live elsewhere hold ${count(data.incoming)} local jobs. The largest combined job counts appear first. Counties with a missing direction appear last.` }),
    el("p", { class: "hint", text: `Census LODES primary jobs, ${data.year} unless marked. ${data.namesYear ? "County names from the " + data.namesYear + " Census Gazetteer." : "County names unavailable."} The five digits identify the county. Historical codes may have no current name.` }),
    el("div", { class: "field" },
      el("label", { attrs: { for: search.id }, text: "Find a county by name, state or code" }),
      el("span", { class: "hint", attrs: { id: "outside-county-help" }, text: "Two letters search only the state abbreviation. Use the code for counties without names." }), search),
    status, results, more,
  );
  const cell = (n: number | null, year?: number | null) => el("td", { class: "num" },
    n === null ? "Unavailable" : count(n),
    year && year !== data.year ? el("small", { class: "block", text: `From ${year}` }) : null);
  const share = (ratio: number | null) => el("td", { class: "num", text: ratio === null ? "Unavailable"
    : ratio > 0 && ratio < 0.0005 ? "<0.1%" : `${fixed(100 * ratio, 1)}%` });
  const rows = data.rows;
  const page = 10;
  let limit = page;
  function render() {
    const matches = filterCounties(rows, search.value);
    const shown = matches.slice(0, limit);
    const table = el("table", {}, el("caption", { text: caption }),
      headRow(["Outside county", "#Our residents’ jobs there", "#Share of outbound jobs", "#Their residents’ jobs here", "#Share of inbound jobs"]),
      el("tbody", {}, ...shown.map(r => el("tr", {},
        el("th", { attrs: { scope: "row" } }, r.name ?? "Name unavailable", el("small", { class: "block", text: r.geoid })),
        cell(r.resident_jobs_there, r.workplace_year), share(r.outShare),
        cell(r.local_jobs_held_by_their_residents), share(r.inShare)))));
    status.textContent = shown.length ? `Showing ${count(shown.length)} of ${plural(matches.length, "county", "counties")}${search.value.trim() ? " matching your search" : ""}.`
      : "No matching counties. Try a shorter name or the five-digit county code.";
    results.replaceChildren(...(shown.length ? [scrollTable(table, caption)] : []));
    more.hidden = matches.length <= limit;
    more.textContent = `Show ${plural(Math.min(ROWS_SHOWN, Math.max(0, matches.length - limit)), "more county", "more counties")}`;
  }
  search.addEventListener("input", () => { limit = page; render(); });
  more.addEventListener("click", () => {
    const next = limit;
    const left = results.querySelector(".table-scroll")?.scrollLeft ?? 0;
    limit += ROWS_SHOWN;
    render();
    const row = results.querySelectorAll<HTMLTableRowElement>("tbody tr").item(next);
    if (row) {
      row.tabIndex = -1;
      row.focus({ preventScroll: true });
      row.scrollIntoView({ block: "center", inline: "nearest" });
      results.querySelector(".table-scroll")?.scrollTo({ left });
    }
  });
  render();
  return details;
}

function stationTable(pairing: RunResults["through_pairing"]): HTMLElement {
  if (!pairing) return el("p", { class: "notice",
    text: "The model’s targets for through traffic could not be checked. Review the study inventory and results/external_stations.csv." });
  const caption = "Daily crossings by boundary station";
  const number = (v: number) => el("td", { class: "num", text: fixed(v, 1) });
  const table = el("table", {},
    el("caption", { text: caption }),
    headRow(["Station", "Road class", "#All traffic input", "#Through target", "#Paired", "#Unpaired"]),
    el("tbody", {}, ...pairing.stations.map(r => el("tr", {},
      el("th", { attrs: { scope: "row" } }, r.road || "Unnamed road",
        el("small", { class: "block", text: [r.side, `Station ${r.id}`].filter(Boolean).join(" · ") })),
      el("td", { text: r.class }), number(r.daily_volume), number(r.target), number(r.paired),
      number(Math.max(0, r.target - r.paired))))));
  const gap = throughShortfall(pairing);
  return el("div", {},
    gap === null ? null : el("p", { class: "notice",
      text: `The model paired ${fixed(pairing.paired_ends, 1)} of ${fixed(pairing.target_ends, 1)} assumed daily through crossings. The remaining ${fixed(gap, 1)} stayed available for other traffic. Check the station pairs before interpreting local travel.` }),
    el("details", { class: "through-stations" },
      el("summary", { text: "How the model paired through traffic" }),
      el("p", { text: "A through trip needs an entry and an exit. The model sets a target at each station using assumptions about the road and region. A high target at one gate can exceed what eligible partners can accommodate. The model excludes lower road classes from through pairs. Check for short routes it may have missed, the direction of each crossing and competing roads." }),
      el("p", { class: "hint", text: "Each paired trip appears twice, once at each station. The first column of numbers includes all traffic used to estimate demand. The other columns describe through traffic only. These targets are model assumptions. Actual vehicle paths require separate evidence." }),
      scrollTable(table, caption),
      el("p", { class: "hint", text: "Source · results/external_stations.csv. The largest unpaired totals appear first. See volume_source in the file for individual counts and estimates." })));
}

function boundaryReview(s: RunSummary, pairing: RunResults["through_pairing"]): HTMLElement {
  const b = boundaryExposure(s.external_and_trucks);
  const trips = (value: number | null) => value === null ? "unavailable"
    : value > 0 && value < 0.05 ? "under 0.1" : fixed(value, 1);
  const share = (label: string, value: typeof b.residents) => el("div", {},
    el("span", { text: label }),
    el("strong", { text: value ? `${fixed(value.fraction * 100, 1)}%` : "Unavailable" }),
    el("small", { text: value ? `${count(value.numerator)} of ${count(value.denominator)} recorded jobs` : "Coverage or denominator missing" }),
  );
  const limits: string[] = [];
  if (!b.loadedOutbound) limits.push("Out-of-state job coverage is missing. The outbound share is unavailable.");
  if (b.missing.length) limits.push(`Workplace files are missing for ${b.missing.join(", ")}. Local employers’ jobs still count when their workers live in those places.`);
  if (b.older.length) limits.push(`Earlier outbound files contribute jobs from ${b.older.map(x => `${x.usps} (${x.year})`).join(", ")}.`);
  if (b.unzoned) limits.push(`${count(b.unzoned)} jobs could not be placed in a zone.`);
  if (b.unrouted) limits.push(`An estimated ${fixed(b.unrouted, 1)} daily vehicle trips could not be routed through boundary stations.`);
  return el("section", { class: "boundary-review", attrs: { "aria-labelledby": "boundary-heading" } },
    el("h3", { text: "Travel across the study boundary", attrs: { id: "boundary-heading" } }),
    el("div", { class: "evidence-strip" },
      share("Residents’ jobs outside", b.residents),
      share("Local jobs held by nonresidents", b.jobs),
      el("div", {}, el("span", { text: "Boundary stations with HPMS counts" }),
        el("strong", { text: b.counted ? `${count(b.counted.counted)} of ${count(b.counted.stations)}` : "Unavailable" }),
        el("small", { text: "Direct inputs to boundary volumes" })),
    ),
    el("p", { class: "hint", text: `The two shares use different totals from ${b.year ?? "available"} Census LODES primary jobs with modeled zones. The first counts residents’ jobs. The second counts jobs located here. Both include people who live and work here.` }),
    limits.length ? el("p", { class: "notice", text: limits.join(" ") }) : null,
    el("p", { text: "The model first assigns residents to workplaces inside the region. It replaces a share of that travel when loading the network. A countywide commute share can match even if individual routes, neighborhood destinations or boundary flows differ." }),
    b.noThrough ? el("p", { class: "notice", text: NO_THROUGH_NOTE }) : null,
    outsideCountyTable(s),
    s.external_and_trucks?.stations ? stationTable(pairing) : null,
    s.external_and_trucks ? el("details", {},
      el("summary", { text: "Boundary trip estimates and count inputs" }),
      el("p", { text: (b.stationVolume === null ? "The total input volume at boundary stations is unavailable." : `Counts and estimates used to size boundary demand total ${trips(b.stationVolume)} daily crossings.`) + " A through trip uses a station at each end. The totals below count each modeled trip once." }),
      el("ul", {},
        el("li", { text: `Trips with both ends outside, including through trucks · ${trips(b.through)}` }),
        el("li", { text: `Nonwork car trips with one end inside · ${trips(b.nonwork)}` }),
        el("li", { text: `Truck trips with one end inside · ${trips(b.trucks)}` })),
      el("p", { class: "hint", text: "Selected vehicle trips per day in the last traffic iteration. Commuters are separate. Nonwork demand uses the remaining car volume after through trips and commuting. Annual average counts include weekends. Inspect station estimates before changing travel preferences." }),
    ) : null,
  );
}

export function renderCheckPanel(panel: HTMLElement, r: RunResults, inspect: InspectRoad, openCounts: () => void): void {
  const check = r.reality_check;
  const { constant_adjustment: adjusted, convergence } = r.summary;
  const local = el("button", { text: "Compare local counts", attrs: { type: "button" } });
  local.addEventListener("click", openCounts);
  const parts: HTMLElement[] = [
    el("div", { class: "evidence-heading" }, el("h2", { text: "Reality check", attrs: { tabindex: "-1" } }), local),
    el("p", { class: "lead", text: "Read target fit, model convergence and observed travel separately." }),
    el("p", { class: verifiedConvergence(convergence) ? "hint" : "notice", text: convergenceMessage(convergence) }),
  ];
  if (adjusted) parts.push(el("h3", { text: "Adjustment to local data" }), ...adjustmentTables(adjusted));
  parts.push(boundaryReview(r.summary, r.through_pairing));
  if (!check.computed) {
    parts.push(
      el("p", {
        class: "notice",
        text: check.problem
          ? `The reality check for this run could not be read, so it is not shown. ${check.problem}`
          : "This folder does not include the original comparison with public observations.",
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
    el("h3", { text: "Public observations" }),
    el("p", { text: `${comparisons.length} comparisons available. ${notRun.length} missing. Some sources also inform the model. Check the population, year and units before drawing conclusions.` }),
    el("p", { class: "hint", text: "Published guidelines reflect specific studies and settings. They are not universal acceptance thresholds." }),
  );
  if (comparisons.length > 0) {
    parts.push(el("nav", { attrs: { "aria-label": "Comparisons" } }, el("ul", { class: "inline-list" }, ...comparisons.map((c, i) => el("li", {}, el("a", { text: c.title, attrs: { href: `#check-${i}`, "data-jump": `check-${i}` } }))))));
  }
  if (check.adjustment && !adjusted) {
    parts.push(el("p", { class: "notice", text: "This model used local adjustment targets. The summary lacks the measurements needed to assess final fit." }));
  }
  const uncertain = check.adjustment?.unconfirmed_targets ?? [];
  if (uncertain.length) {
    const titles = uncertain.map(key => comparisons.find(c => c.key === key)?.title ?? key.replaceAll("_", " "));
    parts.push(el("p", { class: "notice", text: `The original source, year or target values could not be confirmed for ${titles.join(", ")}. These observations may overlap the adjustment data. Do not use them as independent validation.` }));
  }
  comparisons.forEach((c, i) => parts.push(comparisonNode(c, i, inspect)));

  parts.push(el("h3", { text: "Comparisons not made" }));
  if (notRun.length === 0) parts.push(el("p", { text: "None. Every comparison the app knows was made for this run." }));
  else parts.push(el("ul", {}, ...notRun.map((n) => el("li", {}, el("strong", { text: `${n.title}: ` }), n.reason))));

  parts.push(el("h3", { text: "What the available sources do not measure" }));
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
