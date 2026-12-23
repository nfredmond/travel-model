// Compare local observations without uploading them or changing a model.
// Only the Rust engine matches links, classifies omissions and computes fit.
import { call, type RunResults } from "./api";
import { count, el, fill, fixed, headRow, scrollTable } from "./dom";
import { convergenceMessage, verifiedConvergence } from "./diagnostics";
import { assignmentExclusions, boundaryExposure, NO_THROUGH_NOTE, zeroMismatch } from "./evidence";
import type { InspectRoad } from "./results-check";
import type { CountLayer } from "./count-overlay";

const HEADER = "site,source,date,hours,group,screenline,role,osm_way_id,link_id,a_node,b_node,direction,weekday_vehicles";
const MAX_BYTES = 384 * 1024;
type Role = "calibration" | "holdout";
type Observation = {
  site: string; source: string; group: string; screenline: string; date: string; role: Role;
  link_id: number; osm_way_id: number; a_node: number; b_node: number;
  direction: "AB" | "BA" | "total"; weekday_vehicles: number;
};
type Planned = Omit<Observation, "weekday_vehicles"> & { weekday_vehicles: number | null };
type Plan = { rows: Planned[]; csv_sha256: string; calibration: number; holdout: number };
type Row = Observation & {
  road_name: string | null; road_ref: string | null; road_class: string | null;
  assignable: boolean | null; boundary_station: number | null; boundary_source: string | null;
  shared_boundary_ways: number[];
  modeled: number | null; difference: number | null; percent_difference: number | null;
  excluded: string | null;
};
type Coverage = { submitted: number; matched: number; role: Role };
type Summary = Coverage & {
  basis: "directional" | "two_way"; road_class: string | null;
  unassignable_links: number; unassignable_observations: number;
  mean_observed: number | null; mean_modeled: number | null;
  mean_bias: number | null; percent_bias: number | null; mae: number | null;
  rmse: number | null; percent_rmse: number | null;
};
type Line = Coverage & {
  name: string; date: string; observed: number | null; modeled: number | null;
  difference: number | null; percent_difference: number | null;
};
type RoleReview = {
  summaries: Summary[]; rows: Row[]; screenlines: Line[];
  notes: string[]; results_sha256: string; network_sha256: string;
};
type Answer = { review: RoleReview; reserved: number; report_sha256: string };
type Request = { dir: string; expected_results_sha256: string; csv: string; csv_sha256: string; review_holdout?: true };
type Actions = {
  inspect: InspectRoad;
  map: (layer: CountLayer, role: Role, opener: HTMLElement) => Promise<void>;
};

function button(text: string, primary = false): HTMLButtonElement {
  return el("button", { text, class: primary ? "primary" : undefined, attrs: { type: "button" } });
}

function message(e: unknown): string {
  return String(e).replace(/^Error: /, "");
}

function numeric(n: number | null, percent = false): HTMLTableCellElement {
  if (n === null) return el("td", { class: "num", text: "n/a" });
  const text = Math.abs(n) > 0 && Math.abs(n) < 0.05 ? n.toPrecision(2).replace(/^-/, "−") : fixed(n, 1);
  return el("td", { class: "num", text: text + (percent ? "%" : "") });
}

function label(text: string, sub = ""): HTMLTableCellElement {
  return el("th", { attrs: { scope: "row" } }, text, sub ? el("small", { class: "hint block", text: sub }) : null);
}

function cell(text: string): HTMLTableCellElement {
  return el("td", { text });
}

function coverage(row: Coverage): HTMLTableCellElement {
  return el("td", { class: "num", text: `${count(row.matched)} / ${count(row.submitted)}` });
}

function table<T>(caption: string, headers: string[], rows: T[], cells: (row: T) => HTMLElement[]): HTMLElement {
  const body = el("tbody");
  const t = el("table", { class: "count-table" }, el("caption", { text: caption }), headRow(headers), body);
  const more = button("Show more");
  const add = (initial: boolean): void => {
    const start = body.rows.length;
    for (const row of rows.slice(start, start + (initial ? 25 : 100))) body.append(el("tr", {}, ...cells(row)));
    const left = rows.length - body.rows.length;
    more.hidden = left === 0;
    more.textContent = `Show ${Math.min(100, left)} more · ${count(left)} remaining`;
    if (!initial && body.rows[start]) {
      body.rows[start].tabIndex = -1;
      body.rows[start].focus();
    }
  };
  more.addEventListener("click", () => add(false));
  add(true);
  return el("div", {}, scrollTable(t, caption), more);
}

function planTable(plan: Plan): HTMLElement {
  return table("Review observation roles before seeing model volumes",
    ["Site", "Role", "Group", "Screenline", "Date", "OSM way", "Link", "A to B nodes", "Direction", "#Vehicles"], plan.rows,
    x => [label(x.site, x.source), cell(x.role), cell(x.group), cell(x.screenline || "None"), cell(x.date),
      cell(String(x.osm_way_id)), cell(String(x.link_id)), cell(`${x.a_node} to ${x.b_node}`), cell(x.direction),
      x.role === "holdout" ? cell("Reserved") : numeric(x.weekday_vehicles)]);
}

function roleReview(answer: Answer, role: Role, actions: Actions, request: Request): HTMLElement {
  const { review: report, report_sha256 } = answer;
  const title = role === "holdout" ? "Holdout" : "Calibration";
  const rows = report.rows.filter(x => x.role === role);
  const matched = rows.filter(x => x.modeled !== null);
  const lines = report.screenlines.filter(x => x.role === role);
  const summaries = report.summaries.filter(x => x.role === role);
  const parts: HTMLElement[] = [
    el("p", { class: matched.length < rows.length ? "notice" : "hint",
      text: `${count(matched.length)} of ${count(rows.length)} observations matched. ${count(rows.length - matched.length)} excluded.` }),
  ];
  const excluded = assignmentExclusions(summaries);
  if (excluded) parts.push(el("p", { class: "notice", text: excluded }));
  if (matched.some(x => x.assignable === null)) parts.push(el("p", { class: "notice",
    text: "This study predates the road eligibility flag. A zero can also mean the road could not carry assigned trips. Check the network before interpreting it." }));
  const unused = matched.filter(x => zeroMismatch(x) === "no-flow");
  if (unused.length) parts.push(el("p", { class: "notice",
    text: `The model assigned no vehicles to ${count(unused.length)} ${unused.length === 1 ? "movement" : "movements"} with positive counts. Check the road, direction, zone connections and competing routes before adjusting travel behavior. These differences remain in the statistics.` }));
  if (matched.some(x => x.boundary_station !== null)) parts.push(el("p", { class: "notice",
    text: "This set includes a boundary station. Counts there may already influence the model." }));
  const nearby = matched.filter(x => x.boundary_station === null && x.shared_boundary_ways.length);
  if (nearby.length) parts.push(el("p", { class: "notice",
    text: `Observations on roads that share an OpenStreetMap way with a boundary station · ${count(nearby.length)}. Check for prior use of these counts before interpreting them.` }));
  if (matched.length) {
    const save = button(`Save matched ${role} links as GeoJSON`);
    const view = button(`Map ${role} differences`, true);
    const status = el("p", { class: "hint url", attrs: { role: "status" } });
    view.addEventListener("click", async () => {
      view.disabled = save.disabled = true;
      status.className = "hint url";
      status.textContent = "Checking the report and reading matched roads…";
      try {
        const layer = await call<CountLayer>("run_counts", { ...request, report_sha256, map_role: role });
        status.textContent = "Loading the map…";
        await actions.map(layer, role, view);
        status.textContent = "";
      } catch (e) {
        status.className = "notice url";
        status.textContent = message(e);
      } finally {
        view.disabled = save.disabled = false;
      }
    });
    save.addEventListener("click", async () => {
      view.disabled = save.disabled = true;
      status.className = "hint url";
      status.textContent = "Rechecking the report and road geometry…";
      try {
        const result = await call<{ path: string }>("run_export_counts", { ...request, report_sha256, map_role: role });
        status.textContent = "Saved " + result.path;
      } catch (e) {
        status.className = "notice url";
        status.textContent = message(e);
      } finally {
        view.disabled = save.disabled = false;
      }
    });
    parts.push(el("div", { class: "actions" }, view, save), status,
      el("p", { class: "hint", text: "The layer contains site labels, sources and matched road segments. It does not locate the counter. AB and BA lines follow travel direction and can overlap. Filter by direction in GIS. Check reuse rights before sharing." }));
    parts.push(table(`${title} errors by road class · vehicles per weekday`,
      ["Coverage", "#Matched / listed", "#Mean observed", "#Mean model", "#Mean bias", "#Bias %", "#MAE", "#RMSE", "#RMSE %"],
      summaries, s => [
        label(s.road_class || "All classes", s.basis === "directional" ? "Individual directions" : "Two-way totals"),
        coverage(s), numeric(s.mean_observed), numeric(s.mean_modeled), numeric(s.mean_bias), numeric(s.percent_bias, true),
        numeric(s.mae), numeric(s.rmse), numeric(s.percent_rmse, true),
      ]));
  }
  if (lines.length) parts.push(
    table(`${title} screenlines · vehicles per weekday`, ["Name", "#Matched / listed", "#Observed", "#Model", "#Difference", "#Difference %"],
      lines, s => [label(s.name, s.date), coverage(s), numeric(s.observed), numeric(s.modeled), numeric(s.difference), numeric(s.percent_difference, true)]),
    el("p", { class: "hint", text: "Only complete sets of listed crossings get totals. Check that each movement crosses once and every crossing is present." }),
  );
  const sorted = [...rows].sort((a, b) => Number(!!b.excluded) - Number(!!a.excluded)
    || Math.abs(b.difference ?? 0) - Math.abs(a.difference ?? 0));
  parts.push(table(`${title} sites · exclusions first, then largest absolute differences`,
    ["Site and source", "Road and movement", "#Observed", "#Model", "#Difference", "#Difference %", "Match and map"], sorted, x => {
      const detail = cell(x.excluded ?? (x.boundary_station !== null ? `Station ${x.boundary_station}. ${x.boundary_source}` : "Matched"));
      const zero = zeroMismatch(x);
      if (zero) detail.append(el("strong", { class: "block", text: zero === "no-flow"
        ? "No vehicles assigned" : "Observed zero. Check the count and road access." }));
      if (!x.excluded && x.boundary_station === null && x.shared_boundary_ways.length) {
        detail.append(el("small", { class: "block", text: `Shared with a boundary station · OSM ${x.shared_boundary_ways.join(", ")}` }));
      }
      if (x.road_class) {
        const locate = button(`Show link ${x.link_id}`);
        locate.setAttribute("aria-label", `Show link ${x.link_id} for ${x.site}, ${x.direction}, on the map`);
        locate.addEventListener("click", () => actions.inspect(x.link_id, `${x.site} · ${x.direction}${x.excluded ? " · excluded" : ""}`, locate));
        detail.append(el("div", {}, locate));
      }
      const road = [x.road_name, x.road_ref].filter(Boolean).join(" · ") || `Link ${x.link_id}`;
      return [label(x.site, `${x.source} · ${x.date} · ${x.group}`), el("td", {}, road, el("small", { class: "block hint", text: `${x.direction} · OSM ${x.osm_way_id}` })),
        numeric(x.weekday_vehicles), numeric(x.modeled), numeric(x.difference), numeric(x.percent_difference, true), detail];
    }));
  return el("div", { class: "count-results" }, ...parts);
}

function fullReport(request: Request, report_sha256: string): HTMLElement {
  const status = el("p", { class: "hint", attrs: { role: "status" } });
  const save = button("Save full report as JSON");
  save.addEventListener("click", async () => {
    save.disabled = true;
    status.textContent = "Rechecking the study and report…";
    try {
      const saved = await call<{ path: string }>("run_export_counts", { ...request, report_sha256 });
      status.textContent = `Saved ${saved.path}`;
      status.className = "hint";
    } catch (e) {
      status.textContent = message(e);
      status.className = "notice";
    } finally {
      save.disabled = false;
    }
  });
  return el("div", {}, el("div", { class: "actions" }, save),
    el("p", { class: "hint", text: "The report includes all observations, locations, exclusions and source labels, including any holdout results. Save it only in a suitable study folder. The original model files stay unchanged." }), status);
}

function review(answer: Answer, request: Request, actions: Actions): HTMLElement {
  const { review: report, report_sha256 } = answer;
  const title = el("h3", { text: "Weekday comparison", attrs: { tabindex: "-1" } });
  const box = el("section", { class: "count-review" }, title,
    el("p", { text: "Differences are modeled minus observed vehicles. Directional and two-way records are summarized separately. A blank denominator or a zero mean count makes the percentage unavailable." }),
    el("details", {}, el("summary", { text: "Methods, limitations and study identity" }),
      el("p", { text: "MAE is mean absolute error. RMSE is the square root of mean squared error. Percent RMSE divides RMSE by the mean observed volume and multiplies by 100. Bias is the mean signed error." }),
      el("ul", {}, ...report.notes.map(text => el("li", { text }))),
      el("p", { class: "url", text: `Results SHA-256 · ${report.results_sha256}` }),
      el("p", { class: "url", text: `Network SHA-256 · ${report.network_sha256}` }),
      el("p", { class: "url", text: `Full report SHA-256 · ${report_sha256}` }),
    ));
  if (report.rows.some(x => x.role === "calibration")) {
    box.append(el("h4", { text: "Calibration observations" }), roleReview(answer, "calibration", actions, request));
  }
  if (answer.reserved > 0) {
    const content = el("div");
    const progress = el("p", { class: "hint", attrs: { role: "status" } });
    const reveal = el("details", { class: "holdout" },
      el("summary", { text: "Review holdout observations" }),
      el("p", { text: "The file declares these roles. The software cannot establish that the sites were independently withheld. If you change the model after inspecting these differences, reserve new observations for validation." }),
      progress, content);
    let serial = 0;
    reveal.addEventListener("toggle", async () => {
      const id = ++serial;
      content.replaceChildren();
      if (!reveal.open) return;
      progress.className = "hint";
      progress.textContent = "Checking the study and the full report again…";
      const reserved = { ...request, report_sha256, review_holdout: true as const };
      try {
        const opened = await call<Answer>("run_counts", reserved);
        if (id !== serial || !reveal.open || !reveal.isConnected) return;
        content.append(roleReview(opened, "holdout", actions, reserved), fullReport(reserved, report_sha256));
        progress.textContent = "";
      } catch (e) {
        if (id !== serial) return;
        progress.className = "notice";
        progress.textContent = message(e);
      }
    });
    box.append(el("p", { class: "notice", text: "Finish calibration and freeze the model before opening the holdout. Opening it shows the reserved counts and differences and lets you save the full report." }), reveal);
  } else {
    box.append(fullReport(request, report_sha256));
  }
  return box;
}

export function renderCountsPanel(panel: HTMLElement, r: RunResults, actions: Actions): void {
  const heading = el("h2", { text: "Local weekday counts" });
  if (!r.integrity.verified) {
    panel.replaceChildren(heading, el("p", { class: "notice", text: "The saved files could not be verified. Restore a complete copy of the original run before comparing counts. See Overview for the file check." }));
    return;
  }
  const signature = r.integrity.results_sha256;
  const file = el("input", { attrs: { type: "file", id: "count-file", accept: ".csv,text/csv", "aria-describedby": "count-limits" } });
  const paste = el("textarea", { attrs: { id: "count-text", rows: "5", wrap: "off", spellcheck: "false", "aria-describedby": "count-limits" } });
  const start = button("Insert header");
  const editor = el("div", { attrs: { id: "count-paste" } },
    el("div", { class: "paste-heading" }, el("label", { text: "Or paste CSV text", attrs: { for: "count-text" } }), start), paste);
  const showText = button("");
  showText.setAttribute("aria-controls", editor.id);
  function showEditor(open: boolean): void {
    editor.hidden = !open;
    showText.setAttribute("aria-expanded", String(open));
    showText.textContent = open ? "Hide pasted CSV" : "Show pasted CSV with holdout values";
  }
  showText.addEventListener("click", () => showEditor(editor.hidden === true));
  const clear = button("Clear");
  const prepare = button("Review observations", true);
  const progress = el("p", { class: "hint", attrs: { role: "status" } });
  const output = el("div");
  let serial = 0;
  function invalidate(): void {
    serial++;
    showText.hidden = true;
    showEditor(true);
    output.replaceChildren();
    progress.textContent = "";
    progress.className = "hint";
    prepare.disabled = !file.files?.length && !paste.value.trim();
    start.disabled = !!paste.value || !!file.files?.length;
  }
  start.addEventListener("click", () => {
    paste.value = HEADER + "\n";
    invalidate();
    paste.focus();
  });
  file.addEventListener("change", () => {
    if (file.files?.length) paste.value = "";
    invalidate();
  });
  paste.addEventListener("input", () => {
    file.value = "";
    invalidate();
  });
  clear.addEventListener("click", () => {
    file.value = paste.value = "";
    invalidate();
    file.focus();
  });
  prepare.addEventListener("click", async () => {
    const requestId = ++serial;
    const selected = file.files?.[0];
    prepare.disabled = true;
    output.replaceChildren();
    progress.className = "hint";
    progress.textContent = "Checking the observations and role assignments…";
    try {
      if (selected && selected.size > MAX_BYTES) throw new Error("The count file exceeds 384 KiB.");
      // Preserve file bytes, including a UTF-8 signature and CRLF, for CLI interoperability.
      let csv = paste.value;
      if (selected) {
        const bytes = await selected.arrayBuffer();
        try {
          csv = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
        } catch {
          throw new Error("Could not read this file. Use a UTF-8 CSV.");
        }
      }
      if (requestId !== serial) return;
      if (new TextEncoder().encode(csv).length > MAX_BYTES) throw new Error("The count file exceeds 384 KiB.");
      const plan = await call<Plan>("counts_prepare", { csv });
      if (requestId !== serial) return;
      if (plan.holdout && !selected) {
        showText.hidden = false;
        showEditor(false);
      }
      const request = { csv, dir: r.dir, expected_results_sha256: signature, csv_sha256: plan.csv_sha256 };
      const compare = button("Compare with this study", true);
      const results = el("div");
      const actionStatus = el("p", { class: "hint", attrs: { role: "status" } });
      const title = el("h3", { text: "Confirm sites and roles", attrs: { tabindex: "-1" } });
      progress.textContent = `${count(plan.rows.length)} observations · ${count(plan.calibration)} calibration · ${count(plan.holdout)} holdout`;
      const reservation = plan.holdout ? [el("p", { class: "hint",
        text: "Reserved counts stay hidden during calibration. The source CSV still contains them. For a blind evaluation, have someone else keep those records until the model is fixed." })] : [];
      output.replaceChildren(title, ...reservation, planTable(plan),
        el("p", { class: "hint url", text: `CSV SHA-256 · ${plan.csv_sha256}` }),
        el("p", { text: "Confirm the date, movement and sampling group before comparing. Record the file hash in your study protocol. A changed file needs a new review." }),
        compare, actionStatus, results);
      if (!panel.hidden) title.focus();
      compare.addEventListener("click", async () => {
        compare.disabled = true;
        actionStatus.textContent = "Checking the study and matching links…";
        try {
          const answer = await call<Answer>("run_counts", request);
          if (requestId !== serial) return;
          results.replaceChildren(review(answer, request, actions));
          actionStatus.textContent = "Comparison complete. No model file was changed.";
          actionStatus.className = "hint";
          if (!panel.closest("[hidden]")) {
            const heading = results.querySelector("h3");
            heading?.focus({ preventScroll: true });
            heading?.scrollIntoView({ block: "start" });
          }
        } catch (e) {
          if (requestId !== serial) return;
          actionStatus.className = "notice";
          actionStatus.textContent = message(e);
          compare.disabled = false;
        }
      });
    } catch (e) {
      if (requestId !== serial) return;
      progress.className = "notice";
      progress.textContent = message(e);
    } finally {
      if (requestId === serial) prepare.disabled = false;
    }
  });
  invalidate();
  const c = r.summary.convergence;
  fill(panel, heading, el("p", { class: "lead", text: "Compare 24-hour road counts with one modeled weekday. This review does not adjust the model." }),
    !verifiedConvergence(c) ? el("p", { class: "notice", text: convergenceMessage(c) }) : null,
    boundaryExposure(r.summary.external_and_trucks).noThrough
      ? el("p", { class: "notice", text: NO_THROUGH_NOTE }) : null,
    el("div", { class: "count-input" },
      el("div", { class: "count-fields" },
        el("label", { text: "Choose a local CSV file", attrs: { for: "count-file" } }), file,
        showText, editor,
        el("p", { class: "hint", attrs: { id: "count-limits" }, text: "UTF-8, up to 384 KiB and 2,000 observations. Choose a file to avoid displaying pasted holdout values. Pasting normalizes line endings, which can change the hash." }),
        el("div", { class: "actions" }, prepare, clear), progress,
      ),
      el("section", { class: "count-guide" },
        el("h3", { text: "Prepare the file" }),
        el("ol", {},
          el("li", {}, "Record a representative weekday as YYYY-MM-DD, 24 hours and whole vehicles. Use one year per file. Exclude holidays, closures and annual averages."),
          el("li", {}, "Use ", el("code", { text: "inputs/network_links.csv" }), " or the map to confirm the link, ordered node IDs and the OSM way at the station. Use AB, BA or total for a two-way count. Use AB only for a one-way link."),
          el("li", {}, "Assign related sites to one group and one role, ", el("code", { text: "calibration" }), " or ", el("code", { text: "holdout" }), ". Reserve whole corridors before inspecting volumes. A screenline name is optional."),
        ),
        el("details", {}, el("summary", { text: "CSV columns and example" }),
          el("p", { class: "hint", text: "Fictional records for one site. Replace all identifiers and values with confirmed observations." }),
          el("pre", { attrs: { tabindex: "0" } }, el("code", { text: HEADER + "\nS1,Example,2025-04-15,24,West,,holdout,77,1,2,3,AB,1250\nS1,Example,2025-04-15,24,West,,holdout,77,1,2,3,BA,908" })),
        ),
      ),
    ), output);
}
