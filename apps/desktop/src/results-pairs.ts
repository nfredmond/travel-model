// A review of saved experiments. No runs are started, excluded or
// automatically selected for the planner beyond the study already open.
import { call, type RunEntry, type RunResults } from "./api";
import { comparisonCandidates } from "./diagnostics";
import { count, el, headRow, scrollTable, utcMinute } from "./dom";
import { gapCoverage, omittedRuns, pairNumber, pairSelection } from "./evidence";
import { SHARE_LABEL } from "./results-check";

type RecordInfo = {
  converged: boolean | null; assignment_converged: boolean | null; feedback_stable: boolean | null;
  results_sha256: string; manifest_sha256: string;
};
type Pair = { seed: string; borrowed: RecordInfo; adjusted: RecordInfo };
type Values = { seed: string; borrowed: number | null; adjusted: number | null; change: number | null };
type Spread = {
  mean_borrowed: number; mean_adjusted: number; mean_change: number; sd_change: number;
  min_change: number; max_change: number; increases: number; decreases: number;
};
type Metric = { key: string; unit: string; values: Values[]; paired: number; summary: Spread | null };
type Answer = {
  report: {
    pairs: Pair[]; all_converged: boolean; metrics: Metric[]; notes: string[];
    hpms_compared_sections: number; model_build: string; sources_sha256: string;
    traffic_tradeoffs: { closer_vmt_higher_rmse: string[]; farther_vmt_lower_rmse: string[] };
  };
  report_sha256: string;
};
type Request = { dir: string; other_dirs: string[]; expected_results_sha256: string };

const TITLES: Record<string, string> = {
  trips_per_person: "Resident person trips per person",
  average_trip_miles: "Mean resident trip length, mi",
  transit_share_pct: "Transit share of person trips, %",
  road_demand_vehicle_trips_daily: "Vehicle trips in road demand",
  vehicle_miles_daily_assigned_inside_region: "Assigned miles inside, all vehicles",
  vehicle_miles_daily_assigned_inside_region_residents: "Assigned miles inside, residents",
  hpms_percent_rmse: "Section volume error, % RMSE",
  hpms_vmt_difference_pct: "Matched vehicle miles, signed gap (%)",
  "gap.commute_distance.mean_straight": "Internal work distance (%)",
};

function measureName(key: string): string {
  if (TITLES[key]) return TITLES[key];
  return SHARE_LABEL[key.split(".").at(-1) ?? ""] ?? key;
}

function number(value: number | null, signed = false): HTMLTableCellElement {
  return el("td", { class: "num", text: pairNumber(value, signed) });
}

function summaryTable(title: string, metrics: Metric[]): HTMLElement {
  const table = el("table", { class: "pair-table" },
    el("caption", { text: title }),
    headRow(["Measure", "#Borrowed mean", "#Adjusted mean", "#Mean change", "#Change SD", "#Smallest change", "#Largest change", "#Increases / decreases"]));
  const body = el("tbody");
  for (const m of metrics) {
    const s = m.summary;
    const row = el("tr", {}, el("th", { attrs: { scope: "row" }, text: measureName(m.key) }));
    if (s) {
      row.append(number(s.mean_borrowed), number(s.mean_adjusted), number(s.mean_change, true), number(s.sd_change),
        number(s.min_change, true), number(s.max_change, true),
        el("td", { class: "num", text: `${s.increases} / ${s.decreases}` }));
    } else {
      row.append(el("td", { attrs: { colspan: "7" }, text: `Only ${m.paired} of ${m.values.length} pairs have this measure. No average shown.` }));
    }
    body.append(row);
  }
  table.append(body);
  return scrollTable(table, title);
}

function review(answer: Answer, args: Request, omitted: number): HTMLElement {
  const { report: r, report_sha256 } = answer;
  const box = el("section", { class: "pair-review" },
    el("h3", { text: `Changes across ${count(r.pairs.length)} seeds`, attrs: { tabindex: "-1" } }),
    el("p", { text: "Each change is adjusted minus borrowed for the same seed. Each run uses its own final feedback results. The adjusted run refits the constants for that seed." }));
  if (omitted) box.append(el("p", { class: "notice", text: omittedRuns(omitted) + " Check the selected seeds against your study plan." }));
  const stable = (v: RecordInfo) => v.converged && v.assignment_converged && v.feedback_stable;
  if (!r.all_converged) {
    const issues = r.pairs.flatMap(pair => (["borrowed", "adjusted"] as const)
      .filter(role => !stable(pair[role])).map(role => `seed ${pair.seed} (${role})`));
    box.append(el("p", { class: "notice", text: `Convergence failed or is uncertain for ${issues.join(", ")}. All selected pairs are included. Unsettled traffic may explain changes.` }));
  }
  const targets = r.metrics.filter(m => m.key.startsWith("gap."));
  const worse = targets.filter(m => m.values.some(v => v.change !== null && v.change > 0));
  box.append(el("p", { class: "hint", text: "SD measures how much the paired changes vary across seeds. Smallest and largest are the observed range. Neither describes the full uncertainty of a forecast." }),
    summaryTable("Travel on one modeled weekday", r.metrics.filter(m => !m.key.includes(".") && !m.key.startsWith("hpms_"))),
    el("p", { class: "hint", text: "Transit shares are percentages. Their changes are in percentage points. Assigned miles exclude zone connectors and trips within one zone." }),
    el("h4", { text: "Traffic on matched roads" }));
  for (const [seeds, text] of [
    [r.traffic_tradeoffs.closer_vmt_higher_rmse, "Total vehicle miles moved closer to the count estimate, but volume error across road sections increased."],
    [r.traffic_tradeoffs.farther_vmt_lower_rmse, "Volume error across road sections decreased, but total vehicle miles moved farther from the count estimate."],
  ] as const) {
    if (seeds.length) box.append(el("p", { class: "notice", text: `${text} ${seeds.length === 1 ? "Seed" : "Seeds"} ${seeds.join(", ")}.` }));
  }
  box.append(
    summaryTable(`Traffic on ${count(r.hpms_compared_sections)} matched HPMS sections outside direct boundary inputs`, r.metrics.filter(m => m.key.startsWith("hpms_"))),
    el("p", { class: "hint", text: "The signed gap is negative when the model is below the count estimate. Closer to zero means better agreement in total miles. Lower percent root mean square error (RMSE) means better agreement across sections. Changes are in percentage points." }),
    el("p", { class: "hint", text: "The model represents a weekday. Annual average counts include weekends. Some sections can influence road-class medians. Neither traffic measure establishes independent accuracy." }),
    el("h4", { text: "Did any target move farther away?" }));
  const missing = gapCoverage(targets, r.pairs.length);
  if (missing) box.append(el("p", { class: "notice", text: missing }));
  if (worse.length) {
    box.append(el("p", { class: "notice", text: `Larger absolute gaps in at least one pair occurred for ${worse.map(m => measureName(m.key).toLowerCase()).join(", ")}. Review each seed below.` }));
  } else if (!missing) {
    box.append(el("p", { text: "No target gap increased in the selected pairs." }));
  }
  box.append(el("p", { class: "hint", text: "Positive changes mean a larger absolute error. Share gaps are in percentage points and distance gaps are in relative percent. Agreement with a fitted target does not establish independent accuracy." }),
    summaryTable("Absolute gaps from adjustment targets", targets));
  for (const pair of r.pairs) {
    const title = `Seed ${pair.seed} · individual changes`;
    const table = el("table", { class: "pair-table" }, el("caption", { text: title }), headRow(["Measure", "#Borrowed", "#Adjusted", "#Change"]));
    const body = el("tbody");
    for (const m of r.metrics) {
      const row = m.values.find(v => v.seed === pair.seed);
      if (!row) continue;
      const prefix = m.key.startsWith("gap.") ? "Absolute gap · " : "";
      body.append(el("tr", {}, el("th", { text: prefix + measureName(m.key), attrs: { scope: "row" } }),
        number(row.borrowed), number(row.adjusted), number(row.change, true)));
    }
    table.append(body);
    box.append(el("details", {}, el("summary", { text: title }), scrollTable(table, title),
      ...(["borrowed", "adjusted"] as const).map(role => el("p", { class: "hint url", text: `${role} · ${pair[role].results_sha256}` }))));
  }
  const save = el("button", { text: "Save paired report as JSON", attrs: { type: "button" } });
  const status = el("p", { class: "hint", attrs: { role: "status" } });
  save.addEventListener("click", async () => {
    save.disabled = true;
    status.className = "hint";
    status.textContent = "Rechecking the selected folders…";
    try {
      const result = await call<{ path: string }>("run_export_pairs", { ...args, report_sha256 });
      status.textContent = "Saved " + result.path;
    } catch (e) {
      status.className = "notice";
      status.textContent = String(e).replace(/^Error: /, "");
    } finally {
      save.disabled = false;
    }
  });
  box.append(el("details", {}, el("summary", { text: "How to read this report" }),
    el("ul", {}, ...r.notes.map(text => el("li", { text }))),
    el("p", { class: "hint url", text: `Engine build · ${r.model_build}` }),
    el("p", { class: "hint url", text: `Source inventory SHA-256 · ${r.sources_sha256}` }),
    el("p", { class: "hint url", text: `Report SHA-256 · ${report_sha256}` })),
    el("div", { class: "actions" }, save), status);
  return box;
}

export function pairsPanel(current: RunResults): HTMLElement {
  const form = el("form", { attrs: { hidden: "" } });
  const status = el("p", { class: "hint", attrs: { role: "status" } });
  const output = el("div");
  const body = el("div");
  const panel = el("details", { class: "run-comparison" },
    el("summary", { text: "Compare adjustment across random seeds" }),
    el("p", { text: "Select at least two seeds. Each needs the original borrowed settings and a run with local constant adjustment. Include every pair in your study plan. The model, source files and other settings must match." }),
    body, form, status, output);
  if (!current.integrity.verified) return panel;
  const expected = current.integrity.results_sha256;
  const pinned = { seed: current.run.seed, constants_adjusted: !!current.run.constant_adjustment };
  const submit = el("button", { class: "primary", text: "Compare pairs", attrs: { type: "submit" } });
  let generation = 0;
  let entries: { entry: RunEntry; box: HTMLInputElement }[] = [];
  function selected() {
    return entries.filter(x => x.box.checked).map(x => x.entry);
  }
  function update() {
    generation++;
    output.replaceChildren();
    const next = pairSelection([pinned, ...selected()], 1 + entries.length);
    submit.disabled = !next.ready;
    status.className = "hint";
    status.textContent = next.text;
  }
  panel.addEventListener("toggle", async () => {
    const id = ++generation;
    form.hidden = true;
    body.replaceChildren();
    output.replaceChildren();
    status.textContent = "";
    if (!panel.open) return;
    status.className = "hint";
    status.textContent = "Finding other runs in the same counties…";
    try {
      const { runs } = await call<{ runs: RunEntry[] }>("runs_list");
      if (!panel.isConnected || id !== generation) return;
      const choices = comparisonCandidates(current, runs).sort((a, b) => (a.seed ?? Infinity) - (b.seed ?? Infinity));
      if (choices.length < 3) {
        status.textContent = "This review needs four or more finished studies. Open matching study folders on the Run screen or use the two-run comparison above.";
        return;
      }
      const formRows = el("fieldset", { class: "pair-choices" }, el("legend", { text: "Finished runs in these counties" }),
        el("p", { text: `Always included · seed ${pinned.seed} · ${pinned.constants_adjusted ? "adjusted" : "borrowed"} · open run` }));
      entries = choices.map(entry => {
        const box = el("input", { attrs: { type: "checkbox" } });
        const time = entry.ended_utc ? " · " + utcMinute(entry.ended_utc) : "";
        const description = `Seed ${entry.seed ?? "unknown"} · ${entry.constants_adjusted ? "adjusted" : "borrowed"}${time}`;
        formRows.append(el("label", {}, box, el("span", {}, description,
          el("span", { class: "hint url block", text: entry.dir }))));
        box.addEventListener("change", update);
        return { entry, box };
      });
      form.replaceChildren(formRows, el("div", { class: "actions" }, submit));
      form.hidden = false;
      update();
    } catch (e) {
      if (id !== generation) return;
      status.className = "notice";
      status.textContent = "Could not list saved runs. " + String(e);
    }
  });
  form.addEventListener("submit", async event => {
    event.preventDefault();
    if (submit.disabled) return;
    const request = { dir: current.dir, other_dirs: selected().map(e => e.dir), expected_results_sha256: expected };
    const id = ++generation;
    output.replaceChildren();
    submit.disabled = true;
    for (const entry of entries) entry.box.disabled = true;
    status.textContent = "Verifying one folder at a time and matching the seeds…";
    status.className = "hint";
    try {
      const answer = await call<Answer>("run_pairs", request);
      if (generation !== id || !panel.isConnected) return;
      output.replaceChildren(review(answer, request, entries.length - request.other_dirs.length));
      status.textContent = "All selected folders passed their file and pairing checks.";
      if (!panel.closest("[hidden]")) output.querySelector("h3")?.focus();
    } catch (e) {
      if (generation !== id) return;
      status.className = "notice";
      status.textContent = "Could not compare these runs. " + String(e).replace(/^Error: /, "");
    } finally {
      if (generation === id) {
        submit.disabled = false;
        for (const entry of entries) entry.box.disabled = false;
      }
    }
  });
  return panel;
}
