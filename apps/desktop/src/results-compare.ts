// A comparison is read only. The run in the table on the left is the reference.
import { call, type RunEntry, type RunResults } from "./api";
import { allTrafficMiles, compareRuns, comparisonCandidates, comparisonValues, dailyRoadDemand } from "./diagnostics";
import { el, headRow, plural, scrollTable, utcMinute } from "./dom";

function comparisonTable(base: RunResults, current: RunResults): HTMLElement {
  const table = el("table", { class: "facts" });
  const title = "One weekday in the same counties";
  const body = el("tbody");
  table.append(el("caption", { text: title }),
    headRow(["Measure", "#Reference", "#Open run", "#Difference"]), body);
  const row = (label: string, values: string[]) => body.append(el("tr", {},
    el("th", { text: label, attrs: { scope: "row" } }),
    ...values.map(text => el("td", { class: "num", text }))));
  const total = (label: string, key: string, decimals = 0) => row(label,
    comparisonValues(base.summary.totals[key], current.summary.totals[key], decimals));
  total("People simulated", "persons_simulated");
  total("Resident person trips", "person_trips");
  total("Average trip length, miles", "average_trip_miles", 2);
  row("Transit share of person trips, %", comparisonValues(base.summary.mode_shares?.person_trips?.transit,
    current.summary.mode_shares?.person_trips?.transit, 2, 100));
  row("Vehicle trips in the final assignment", comparisonValues(dailyRoadDemand(base.summary), dailyRoadDemand(current.summary), 0));
  row("Vehicle miles inside the region, all traffic", comparisonValues(allTrafficMiles(base.summary), allTrafficMiles(current.summary), 0));
  total("Vehicle miles per person, all traffic", "vehicle_miles_per_person_inside_region_all_traffic", 2);
  return scrollTable(table, title);
}

function describeRun(name: string, r: RunResults): HTMLElement {
  const options = (r.options ?? []).map(o => o.label);
  if (r.summary.constant_adjustment) options.push("Adjusted constants");
  return el("p", { class: "hint url" }, el("strong", { text: name + " " }),
    [r.summary.region.name, r.finished_utc ? utcMinute(r.finished_utc) : "Finish time unavailable", "Seed " + r.run.seed, ...options].join(" · "),
    el("span", { class: "block", text: r.dir }));
}

function findings(displayed: RunResults, current: RunResults, base: RunResults) {
  const { match, changes, changedSources } = compareRuns(displayed, current, base);
  const report = el("div", { class: "comparison-report" });
  if (changes.length) report.append(el("ul", { class: "notice" }, ...changes.map(text => el("li", { text }))));
  if (changedSources.length) report.append(el("details", {},
    el("summary", { text: plural(changedSources.length, "source differs", "sources differ") }),
    el("p", { class: "hint", text: "A source appears in only one list or differs in date or file contents. These lists include observations used for the reality check." }),
    el("ul", { class: "url" }, ...changedSources.map(text => el("li", { text })))));
  report.append(comparisonTable(base, current),
    el("p", { class: "hint", text: "Difference equals the open run minus the reference, before rounding. Transit share changes are in percentage points. Totals can match even when individual choices differ. Both estimates are uncalibrated." }),
    el("p", { class: "hint", text: "The results signature covers the saved model inputs and outputs. It excludes timing, build identifiers and observations used only for the reality check." }),
    describeRun("Reference", base), describeRun("Open run", current));
  return { match, report };
}

export function comparisonPanel(displayed: RunResults): HTMLElement {
  const select = el("select", { attrs: { id: "comparison-run", required: "" } });
  const submit = el("button", { text: "Compare", attrs: { type: "submit" } });
  const form = el("form", { class: "comparison-form", attrs: { hidden: "" } }, el("label", {}, "Reference run", select), submit);
  const path = el("p", { class: "hint url" });
  const status = el("p", { class: "hint", attrs: { role: "status" } });
  const output = el("div");
  const panel = el("details", { class: "run-comparison" },
    el("summary", { text: "Compare with a saved run" }), form, path, status, output);
  let generation = 0;
  panel.addEventListener("toggle", async () => {
    const id = ++generation;
    status.className = "hint";
    form.hidden = true;
    path.textContent = "";
    output.replaceChildren();
    if (!panel.open) return;
    status.textContent = "Finding other runs for these counties…";
    try {
      const { runs } = await call<{ runs: RunEntry[] }>("runs_list");
      if (generation !== id || !panel.isConnected) return;
      const choices = comparisonCandidates(displayed, runs);
      if (!choices.length) {
        status.textContent = "No other finished run covers these counties. To add one, go to Run and open its folder.";
        return;
      }
      select.replaceChildren(...choices.map(e => {
        const folder = e.dir.split(/[\\/]/).filter(Boolean).at(-1);
        return el("option", { text: [folder, e.seed === undefined ? null : "Seed " + e.seed,
          e.constants_adjusted ? "Adjusted" : null, ...(e.options ?? []).map(o => o.label)].filter(Boolean).join(" · "),
          attrs: { value: e.dir, title: e.dir } });
      }));
      submit.disabled = select.disabled = false;
      path.textContent = select.value;
      form.hidden = false;
      status.textContent = "Choose another finished run for the same counties. The app will verify both folders.";
    } catch (error) {
      if (generation === id) {
        status.className = "notice";
        status.textContent = "Could not list saved runs. " + String(error);
      }
    }
  });
  select.addEventListener("change", () => {
    output.replaceChildren();
    path.textContent = select.value;
    status.className = "hint";
    status.textContent = "Select Compare to check the selected run.";
  });
  form.addEventListener("submit", async event => {
    event.preventDefault();
    if (submit.disabled || !select.value) return;
    const id = ++generation;
    const dir = select.value;
    submit.disabled = select.disabled = true;
    status.className = "hint";
    status.textContent = "Checking both folders against their saved files…";
    output.replaceChildren();
    try {
      // Verify in sequence to avoid two simultaneous readers on large run folders.
      const base = await call<RunResults>("run_results", { dir });
      if (generation !== id || !panel.isConnected) return;
      const current = await call<RunResults>("run_results", { dir: displayed.dir });
      if (generation !== id || !panel.isConnected) return;
      const { match, report } = findings(displayed, current, base);
      output.replaceChildren(report);
      status.replaceChildren(el("strong", { text: match ? "The results signatures match." : "The results signatures differ." }),
        " Both folders passed their file checks.");
    } catch (error) {
      if (generation === id) {
        status.className = "notice";
        status.textContent = "Could not compare these runs. " + String(error).replace(/^Error: /, "");
      }
    } finally {
      if (generation === id) submit.disabled = select.disabled = false;
    }
  });
  return panel;
}
