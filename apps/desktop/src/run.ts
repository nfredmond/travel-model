// Screen 3: run the model. Starts a run of the saved region, shows its nine
// stages as they go, stops and resumes it, and lists earlier runs. The run
// itself is the Rust side's `tm_run::run`; this file only asks for its
// status once a second and draws what comes back.

import { call, pausePicker, type JobView, type RunEntry, type RunFailure, type RunOptionText, type RunProgress, type RunStatus, type StageInfo, type StageProgress } from "./api";
import { byId, count, downloadLine, duration, el, headRow, modelSize, plural, scrollTable, utcMinute } from "./dom";
import { assignmentLabel, feedbackChange, samplePercent } from "./diagnostics";
import { openResults } from "./results";

const STAGE_STATE: Record<StageProgress["state"], string> = {
  waiting: "not started",
  running: "running now",
  done: "done",
  kept: "kept from the earlier attempt",
  failed: "failed",
  stopped: "stopped",
};

const RUN_STATE: Record<RunEntry["state"], string> = {
  running: "Running now",
  finished: "Finished",
  cancelled: "Stopped by you",
  failed: "Failed",
  interrupted: "Cut off: the app closed while it ran",
  missing: "Folder not found",
};

let polling = false;
let starting = false;
/** True from the moment Stop is pressed until the run has stopped. */
let stopping = false;
const STOPPING = "Stopping the run. It stops at the end of the step it is in, which can take a minute or two.";
/** Text the planner typed in the seed field, kept across redraws. */
let seedTouched = false;
/** The run to resume from the buttons near the top (the session's run or the newest unfinished one). */
let resumeId: string | null = null;
let stageInfo: StageInfo[] = [];

function sleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

/** Replaces a box's content only when the text changed, so a screen reader is not interrupted by redraws. */
function setText(box: HTMLElement, text: string, make: () => HTMLElement[]): void {
  if (box.dataset.shown === text) return;
  box.dataset.shown = text;
  box.replaceChildren(...make());
}

function renderRegion(s: RunStatus): void {
  const box = byId("run-region");
  const size = byId("run-size");
  const preview = s.region && s.zone_preview;
  size.hidden = !preview;
  if (preview) {
    const { zones, year, base_bytes } = preview;
    const text = [zones, year, base_bytes].join("|");
    setText(size, text, () => [modelSize(preview)]);
  }
  if (!s.region) {
    delete box.dataset.shown;
    box.replaceChildren(el("p", {}, "No region is chosen yet. ", el("a", { text: "Pick a region", attrs: { href: "#region" } }), " first."));
    return;
  }
  const text = `${s.region.name}|${s.region.counties.join(",")}`;
  setText(box, text, () => [
    el(
      "p",
      { class: "lead" },
      "A new run models ",
      el("strong", { text: s.region!.name }),
      ` (${plural(s.region!.counties.length, "county", "counties")}: ${s.region!.counties.join(", ")}). `,
      el("a", { text: "Change the region", attrs: { href: "#region" } }),
      " or ",
      el("a", { text: "review its data", attrs: { href: "#data" } }),
      ".",
    ),
  ]);
}

/** The control of each run option, by the key `run_start` takes. */
const OPTION_INPUT: Record<RunOptionText["id"], string> = {
  telecommute: "telecommute",
  mtc_volume_delay: "mtc-volume-delay",
  explicit_error_terms: "explicit-error-terms",
  vehicles: "vehicles",
  school_escorting: "school-escorting",
};

function describeSettings(): void {
  const settings = byId("run-settings");
  const labels = Array.from(settings.querySelectorAll<HTMLInputElement>("input:checked"))
    .filter((input) => input.id !== "standard-households")
    .map((input) => input.labels?.[0]?.textContent?.trim() || input.id);
  if (seedTouched) labels.push(`Seed ${byId<HTMLInputElement>("seed").value.trim()}`);
  byId("settings-summary").textContent = labels.join(" · ") || "Standard run";
}

function renderSetup(s: RunStatus): void {
  const running = s.job?.state === "running";
  const runRunning = running && s.job?.kind === "run";
  const setup = byId("run-setup");
  setup.hidden = runRunning;
  // Before any run the form leads the screen. Once a run has started, that
  // run's status and stages come first and the form for another run follows.
  const home = byId(s.run ? "run-setup-bottom" : "run-setup-top");
  if (setup.parentElement !== home) home.append(setup);
  const seed = byId<HTMLInputElement>("seed");
  if (!seedTouched && seed.value === "") seed.value = String(s.default_seed);
  // Each option's sentences come from the run program, so the screen says
  // what the run notices say.
  const available = new Map((s.run_options ?? []).map((o) => [o.id, o]));
  for (const key of Object.keys(OPTION_INPUT) as RunOptionText["id"][]) {
    const input = byId<HTMLInputElement>(OPTION_INPUT[key]);
    const hint = byId(`${input.id}-hint`);
    const option = available.get(key);
    input.disabled = !option;
    if (!option && input.checked) {
      input.checked = false;
      if (input.type === "radio") byId<HTMLInputElement>("standard-households").checked = true;
    }
    const text = option?.text ?? "This option requires an updated copy of the app.";
    if (hint.textContent !== text) hint.textContent = text;
  }
  describeSettings();
  const start = byId<HTMLButtonElement>("run-start");
  const notes: string[] = [];
  let blocked = starting || running;
  if (!s.pack_found) {
    notes.push("The model pack was not found beside the app, so a run cannot start. Install the app again.");
    blocked = true;
  }
  if (!s.region) blocked = true;
  if (running && !runRunning) notes.push(`Waiting for the current task to finish. ${s.job!.message}`);
  notes.push(
    s.offline
      ? "Offline mode uses only downloaded files. The app identifies any missing inputs."
      : "The first stage downloads any public data the region still needs.",
  );
  notes.push(
    s.include_private_schools
      ? "Private schools are included, because you accepted the NCES agreement on the data screen."
      : "Private schools are left out. To include them, accept the NCES agreement on the data screen first.",
  );
  start.disabled = blocked;
  byId("run-setup-note").textContent = notes.join(" ");
}

function stageLine(st: StageProgress): string {
  let text = STAGE_STATE[st.state];
  if (st.seconds !== null && (st.state === "done" || st.state === "kept")) {
    text += st.state === "done" ? ` in ${duration(st.seconds)}` : "";
  }
  return text;
}

/** The nine stages: what each does, how long it has taken in test runs, and its state in this run. */
function renderStages(s: RunStatus): void {
  stageInfo = s.stages;
  const list = byId("run-stages");
  const run = s.run;
  s.stages.forEach((info, i) => {
    const st = run?.stages[i];
    // A stage is drawn again only when something about it changed, so a
    // screen reader reading the list is not sent back to its start.
    const files = st?.state === "running" ? Object.values(run?.downloads ?? {}) : [];
    const key = JSON.stringify([info, st ?? null, files]);
    const old = list.children[i] as HTMLElement | undefined;
    if (old?.dataset.key === key) return;
    const li = el("li", { class: st ? `stage-${st.state}` : undefined });
    li.dataset.key = key;
    const head = el("p", { class: "stage-head" }, el("strong", { text: info.title }));
    if (st) head.append(": ", el("span", { class: "stage-state", text: stageLine(st) }));
    li.append(head, el("p", { class: "hint", text: info.does }), el("p", { class: "hint", text: `Typical time: ${info.typical}` }));
    if (st?.state === "running") {
      if (st.message) li.append(el("p", { class: "stage-now", text: st.message }));
      else if (!files.length) li.append(el("p", { class: "hint", text: "Working. No step of this stage has reported yet." }));
      if (st.total > 1) {
        // Inside the feedback loop the run counts the model steps of the current iteration.
        const what = `${st.done} of ${st.total} steps${info.id === "feedback-loop" ? " of this iteration" : ""}`;
        const bar = el("progress", { attrs: { "aria-label": `Finished: ${what}` } });
        bar.max = st.total;
        bar.value = st.done;
        li.append(el("p", { class: "progress-line" }, bar, ` ${what}`));
      }
      li.append(...files.map(downloadLine));
    }
    if (old) old.replaceWith(li);
    else list.append(li);
  });
  byId("run-times-source").textContent = s.times_source;
}

function renderIterations(run: RunProgress | null): void {
  const box = byId("run-iterations");
  if (!run || run.iterations.length === 0) {
    box.replaceChildren();
    return;
  }
  const key = JSON.stringify(run.iterations);
  setText(box, key, () => {
    const adjusting = run.adjust_constants;
    const caption = adjusting
      ? `Feedback iterations finished: ${run.iterations.length}, at most ${run.max_iterations} with the borrowed constants and 3 more with adjusted ones`
      : `Feedback iterations finished: ${run.iterations.length} of at most ${run.max_iterations}`;
    const table = el("table");
    const heads = ["#Iteration", "#Households simulated", "Share of households", "#Change in link volumes, percent", "#Change in road travel times, percent", "Periods meeting target", "Converged"];
    if (adjusting) heads.splice(1, 0, "Constants");
    table.append(el("caption", { text: caption }), headRow(heads));
    const body = el("tbody");
    for (const it of run.iterations) {
      body.append(
        el(
          "tr",
          {},
          el("td", { class: "num", text: String(it.iteration) }),
          adjusting ? el("td", { text: it.phase === "adjusted constants" ? "adjusted" : "borrowed" }) : null,
          el("td", { class: "num", text: count(it.households_simulated) }),
          el("td", { text: it.sample_share < 1 ? `${samplePercent(it.sample_share)} percent (warm-up)` : "every household" }),
          el("td", { class: "num", text: it.volume_change_from_zero ? "From zero" : feedbackChange(it.volume_change_percent, run.converge_percent) }),
          el("td", { class: "num", text: feedbackChange(it.skim_change_percent, run.converge_percent) }),
          el("td", { text: assignmentLabel(it) }),
          el("td", { text: it.volume_change_percent === null || it.skim_change_percent === null ? "Not tested" : it.converged ? "Yes" : "No" }),
        ),
      );
    }
    table.append(body);
    return [
      el("h2", { text: "Feedback loop so far" }),
      el("p", {
        class: "hint",
        text: `After the warm-up, the model compares two successive runs on every household. It stops when changes in road traffic and travel times both fall below ${run.converge_percent}% and all five time periods meet their road assignment targets. Each phase has an iteration limit.`,
      }),
      scrollTable(table, caption),
    ];
  });
}

function renderWarnings(run: RunProgress | null): void {
  const box = byId("run-warnings");
  if (!run || run.warning_count === 0) {
    box.replaceChildren();
    return;
  }
  const key = `${run.id}|${run.warning_count}`;
  if (box.dataset.shown === key) return;
  box.dataset.shown = key;
  const old = box.querySelector("details");
  const titles = new Map(stageInfo.map((i) => [i.id, i.title]));
  const list = el("ul", { class: "notices" });
  for (const w of run.warnings) list.append(el("li", {}, w.message, el("span", { class: "hint block", text: `Stage: ${titles.get(w.stage) ?? w.stage}` })));
  const more = run.warning_count - run.warnings.length;
  const d = el(
    "details",
    {},
    el("summary", { text: `${plural(run.warning_count, "warning", "warnings")} so far, of ${plural(run.notices, "notice", "notices")}` }),
    el("p", { class: "hint", text: "A warning is a gap, a default, or an estimate that can move results. The run folder keeps every notice in notices.json, and the results screen lists them." }),
    list,
    more > 0 ? el("p", { class: "hint", text: `${count(more)} more are in the run folder.` }) : null,
  );
  d.open = old?.open ?? false;
  box.replaceChildren(d);
}

function failureBox(f: RunFailure, canResume: boolean): HTMLElement[] {
  const cancelled = f.kind === "cancelled";
  const stage = stageInfo.find((i) => i.id === f.stage);
  const parts: HTMLElement[] = [el("h2", { text: cancelled ? "The run is stopped" : "The run stopped before it finished" })];
  if (!cancelled && stage) parts.push(el("p", {}, "It stopped in the stage ", el("strong", { text: stage.title }), ". The message from the run:"));
  else if (!cancelled) parts.push(el("p", { text: "The message from the run:" }));
  // The run's own words, kept whole so they can be copied into a report.
  // A stop the planner asked for is already said in the status line.
  if (!cancelled) parts.push(el("pre", { class: "run-message error-text", text: f.message, attrs: { tabindex: "0", role: "region", "aria-label": "Message from the run" } }));
  if (f.missing.length > 0) {
    const list = el("ul", {}, ...f.missing.map((m) => el("li", {}, el("span", { class: "url", text: m }))));
    const more = f.missing_count - f.missing.length;
    parts.push(el("details", {}, el("summary", { text: `${plural(f.missing_count, "file is", "files are")} missing` }), list, more > 0 ? el("p", { class: "hint", text: `and ${count(more)} more.` }) : null));
  }
  parts.push(el("p", {}, el("strong", { text: "What to do: " }), f.advice));
  if (f.see_data_screen) parts.push(el("p", {}, el("a", { text: "Go to the data screen", attrs: { href: "#data" } }), "."));
  if (!canResume && !cancelled && f.kind !== "usage") parts.push(el("p", { class: "hint", text: "This run cannot be resumed; start a new run below." }));
  return parts;
}

/** The run started or resumed in this session: its one-line status, buttons, and failure. */
function renderRun(s: RunStatus, entries: RunEntry[]): void {
  const run = s.run;
  const job: JobView | null = s.job?.kind === "run" ? s.job : null;
  const running = job?.state === "running";
  const status = byId("run-job");
  const progress = byId("run-progress");
  const failure = byId("run-failure");
  const cancel = byId<HTMLButtonElement>("run-cancel");
  const resume = byId<HTMLButtonElement>("run-resume");
  const see = byId<HTMLAnchorElement>("run-see-results");
  cancel.hidden = !running;
  if (!running) stopping = false;
  cancel.disabled = stopping;
  see.hidden = !(run && run.state === "done");
  if (run && run.state === "done") see.dataset.dir = run.dir;

  if (!run) {
    status.replaceChildren();
    progress.replaceChildren();
    failure.replaceChildren();
    delete failure.dataset.shown;
  } else {
    // The app writes each status as a whole sentence; only this line is a
    // live region, so a screen reader hears each stage, not each second.
    // Once another task has run since, the run's own state is said instead.
    const ended = run.state === "done" ? "The run finished." : run.state === "cancelled" ? "The run is stopped. Finished stages are kept." : "The run stopped before it finished.";
    const line = stopping ? STOPPING : (job?.message ?? ended);
    if (status.textContent !== line) status.replaceChildren(el("p", {}, el("strong", { text: line })));
    const total = run.earlier_seconds + run.seconds;
    const parts = [`Region: ${run.region.name}. Seed: ${run.seed}.`];
    if (run.single_worker) parts.push("This run uses one model worker.");
    if (run.adjust_constants) parts.push("Constants: adjusted to local data after a first loop with the borrowed ones.");
    if (run.telecommute) parts.push("Telecommuting: modeled, with borrowed MWCOG coefficients (a sensitivity test).");
    if (run.mtc_volume_delay) parts.push("Road delay: MTC's volume-delay curves (a sensitivity test).");
    if (run.explicit_error_terms) parts.push("Choices: explicit error terms (compare only with a base run made the same way and with the same seed).");
    if (run.vehicles) parts.push("Household vehicles: modeled, with borrowed models and a 2017 fleet (compare fuel shares between scenarios, not as a forecast).");
    if (run.school_escorting) parts.push("School drop-offs and pickups use borrowed, uncalibrated coefficients.");
    parts.push(running ? `Time so far: ${duration(total)}.` : `Time taken: ${duration(total)}.`);
    if (run.resumed) parts.push(`This attempt continues an earlier one, which took ${duration(run.earlier_seconds)} of that.`);
    parts.push(`Run folder: ${run.dir}`);
    progress.replaceChildren(el("p", { text: parts.join(" ") }));
    const entry = entries.find((e) => e.dir === run.dir);
    if (run.failure && !running) {
      const canResume = entry?.can_resume ?? false;
      const key = `${run.id}|${run.failure.kind}|${run.failure.message}|${canResume}`;
      setText(failure, key, () => failureBox(run.failure!, canResume));
    } else {
      failure.replaceChildren();
      delete failure.dataset.shown;
    }
  }

  // Resume: this session's run when it can continue, else the newest
  // unfinished run from before the app last closed.
  const mine = run && !running && run.state !== "done" ? entries.find((e) => e.dir === run.dir && e.can_resume) : undefined;
  const earlier = !run ? entries.find((e) => e.can_resume) : undefined;
  const target = mine ?? earlier ?? null;
  resumeId = target?.id ?? null;
  resume.hidden = !target || running || s.job?.state === "running";
  byId("run-resume-single").hidden = resume.hidden || !!target?.single_worker;
  const unfinished = byId("run-unfinished");
  if (earlier && !running) {
    const why = earlier.state === "interrupted" ? "the app closed while it ran" : earlier.state === "cancelled" ? "you stopped it" : "it failed";
    const text = `A run of ${earlier.region_name ?? "a region"} started ${utcMinute(earlier.created_utc)} did not finish: ${why}. ${earlier.stages_done ?? 0} of ${earlier.stage_count ?? 9} stages are done and kept${earlier.next_stage ? `; the next is "${earlier.next_stage}"` : ""}. Select Resume the run to continue it, or start a new run below.`;
    setText(unfinished, text, () => [el("p", { class: "notice", text })]);
  } else {
    unfinished.replaceChildren();
    delete unfinished.dataset.shown;
  }
}

function actionButton(text: string, label: string, onClick: () => void, primary = false): HTMLButtonElement {
  const b = el("button", { text, class: primary ? "primary" : undefined, attrs: { type: "button", "aria-label": label } });
  b.addEventListener("click", onClick);
  return b;
}

function renderRuns(entries: RunEntry[], runsDir: string, busy: boolean): void {
  byId("runs-folder").textContent = `Runs this app starts are kept in ${runsDir}. In this project's test runs a finished run folder took 357 MB (Nevada County, California) and 475 MB (Chittenden County, Vermont).`;
  const box = byId("runs-list");
  const key = JSON.stringify(entries) + String(busy);
  if (box.dataset.shown === key) return;
  box.dataset.shown = key;
  if (entries.length === 0) {
    box.replaceChildren(el("p", { text: "No runs yet." }));
    return;
  }
  const caption = plural(entries.length, "run", "runs");
  const table = el("table", { class: "runs-table" });
  table.append(el("caption", { text: caption }), headRow(["Region", "Started", "#Seed", "State", "Actions"]));
  const body = el("tbody");
  for (const e of entries) {
    const name = e.region_name ?? e.dir;
    const state = el("td", { class: "run-state" }, RUN_STATE[e.state]);
    // A running run's stages are in the list above, which is kept up to date.
    if (!e.finished && e.state !== "missing" && e.state !== "running" && e.stages_done !== undefined) state.append(el("span", { class: "hint block", text: `${e.stages_done} of ${e.stage_count ?? 9} stages done` }));
    if (e.single_worker) state.append(el("span", { class: "hint block", text: "One model worker" }));
    if (e.seconds) state.append(el("span", { class: "hint block", text: `ran ${duration(e.seconds)}` }));
    if (e.state === "failed" && e.failure) state.append(el("span", { class: "hint block", text: e.failure.message.split("\n")[0].slice(0, 200) }));
    if (e.resume_note) state.append(el("span", { class: "hint block", text: e.resume_note }));
    const used = [...(e.constants_adjusted ? ["constants adjusted to local data"] : []), ...(e.options ?? []).map((o) => o.label)];
    if (used.length > 0) state.append(el("span", { class: "hint block", text: `Options: ${used.join(", ")}` }));
    const actions = el("td", { class: "row-actions" });
    if (e.finished) actions.append(actionButton("See results", `See results of the ${name} run started ${utcMinute(e.created_utc)}`, () => void seeResults(e.dir), true));
    if (e.can_resume && e.id) {
      const b = actionButton("Resume", `Resume the ${name} run started ${utcMinute(e.created_utc)}`, () => void resumeRun(e.id!));
      b.disabled = busy;
      actions.append(b);
      if (!e.single_worker) {
        const one = actionButton("Resume with one worker", `Resume the ${name} run started ${utcMinute(e.created_utc)} with one worker`, () => void resumeRun(e.id!, true));
        one.disabled = busy;
        actions.append(one);
      }
    }
    if (e.state !== "missing") actions.append(actionButton("Open folder", `Open the folder of the ${name} run started ${utcMinute(e.created_utc)}`, () => void showFolder(e.dir)));
    if (e.source === "opened") actions.append(actionButton("Remove from list", `Remove ${name} from this list; the folder is not deleted`, () => void forget(e.dir)));
    body.append(
      el(
        "tr",
        {},
        el("th", { attrs: { scope: "row" } }, name, el("span", { class: "hint block url", text: e.dir }), e.source === "opened" ? el("span", { class: "hint block", text: "Opened from another folder" }) : null),
        el("td", { class: "nowrap", text: utcMinute(e.created_utc) }),
        el("td", { class: "num", text: e.seed === undefined ? "" : String(e.seed) }),
        state,
        actions,
      ),
    );
  }
  table.append(body);
  box.replaceChildren(scrollTable(table, caption));
}

async function loadEntries(): Promise<{ runs: RunEntry[]; runs_dir: string }> {
  return call<{ runs: RunEntry[]; runs_dir: string }>("runs_list");
}

function renderAll(s: RunStatus, list: { runs: RunEntry[]; runs_dir: string }): void {
  byId("run-status-label").textContent = "Results are uncalibrated. Travel choices use borrowed coefficients. Matching selected local totals does not establish how accurately the model predicts travel.";
  renderRegion(s);
  renderSetup(s);
  renderRun(s, list.runs);
  renderStages(s);
  renderIterations(s.run);
  renderWarnings(s.run);
  renderRuns(list.runs, list.runs_dir, s.job?.state === "running");
}

async function refresh(): Promise<RunStatus> {
  const [s, list] = await Promise.all([call<RunStatus>("run_status"), loadEntries()]);
  renderAll(s, list);
  return s;
}

/** Asks for the status once a second until no task is running. */
async function poll(): Promise<void> {
  if (polling) return;
  polling = true;
  try {
    let list = await loadEntries();
    for (;;) {
      const s = await call<RunStatus>("run_status");
      // Any task counts: while the lists load or a download runs, the
      // screen says a run must wait, and says so until that task ends.
      const running = s.job?.state === "running";
      // The list of runs changes only when a run starts or ends. A new
      // run joins it once its folder exists, a moment after it starts.
      const dir = s.run?.dir;
      const listed = dir === undefined || list.runs.some((e) => e.dir === dir && (e.state === "running") === (s.run?.state === "running"));
      if (!running || !listed) list = await loadEntries();
      renderAll(s, list);
      if (!running) break;
      await sleep(1000);
    }
  } catch (e) {
    byId("run-error").textContent = String(e);
  } finally {
    polling = false;
  }
}

/** Model runs have priority over the study area map and lists. */
async function waitForLists(): Promise<void> {
  try {
    await pausePicker(() => byId("run-job").replaceChildren(el("p", { text: "Pausing optional study area downloads." })));
  } catch {
    // The start call reports any problem.
  }
}

function readSeed(max: number): number | null {
  const text = byId<HTMLInputElement>("seed").value.trim();
  const error = byId("seed-error");
  if (!/^\d{1,10}$/.test(text) || Number(text) > max) {
    error.textContent = `The seed must be a whole number from 0 to ${count(max)}.`;
    byId<HTMLInputElement>("seed").setAttribute("aria-invalid", "true");
    return null;
  }
  error.textContent = "";
  byId<HTMLInputElement>("seed").removeAttribute("aria-invalid");
  return Number(text);
}

async function startRun(): Promise<void> {
  byId("run-error").textContent = "";
  const seed = readSeed(4294967295);
  if (seed === null) {
    byId<HTMLDetailsElement>("run-settings").open = true;
    byId("seed").focus();
    return;
  }
  if (starting) return;
  starting = true;
  const start = byId<HTMLButtonElement>("run-start");
  start.disabled = true;
  try {
    await waitForLists();
    await call("run_start", {
      seed,
      single_worker: byId<HTMLInputElement>("single-worker").checked,
      adjust_constants: byId<HTMLInputElement>("adjust-constants").checked,
      telecommute: byId<HTMLInputElement>(OPTION_INPUT.telecommute).checked,
      mtc_volume_delay: byId<HTMLInputElement>(OPTION_INPUT.mtc_volume_delay).checked,
      explicit_error_terms: byId<HTMLInputElement>(OPTION_INPUT.explicit_error_terms).checked,
      vehicles: byId<HTMLInputElement>(OPTION_INPUT.vehicles).checked,
      school_escorting: byId<HTMLInputElement>(OPTION_INPUT.school_escorting).checked,
    });
  } catch (e) {
    byId("run-error").textContent = String(e).replace(/^Error: /, "");
    start.disabled = false;
    return;
  } finally {
    starting = false;
  }
  // The buttons that had focus are hidden now; the status line is next.
  byId("run-heading").focus();
  await poll();
}

async function resumeRun(id: string, singleWorker = false): Promise<void> {
  byId("run-error").textContent = "";
  await waitForLists();
  try {
    await call("run_resume", singleWorker ? { id, single_worker: true } : { id });
  } catch (e) {
    byId("run-error").textContent = String(e).replace(/^Error: /, "");
    return;
  }
  byId("run-heading").focus();
  await poll();
}

async function seeResults(dir: string): Promise<void> {
  openResults(dir);
  location.hash = "#results";
}

async function showFolder(dir: string): Promise<void> {
  try {
    await call("run_show_folder", { dir });
    byId("runs-status").textContent = `Opened ${dir} in File Explorer.`;
  } catch (e) {
    byId("run-error").textContent = String(e).replace(/^Error: /, "");
  }
}

async function forget(dir: string): Promise<void> {
  try {
    await call("run_forget", { dir });
    byId("runs-status").textContent = `Removed ${dir} from the list. The folder was not deleted.`;
    await refresh();
  } catch (e) {
    byId("run-error").textContent = String(e).replace(/^Error: /, "");
  }
}

async function openFolder(): Promise<void> {
  const input = byId<HTMLInputElement>("open-path");
  const error = byId("open-error");
  error.textContent = "";
  try {
    const { run } = await call<{ run: RunEntry }>("run_open", { path: input.value });
    input.value = "";
    if (run.finished) {
      await seeResults(run.dir);
    } else {
      byId("runs-status").textContent = `Added ${run.dir} to the list. The run in it has not finished, so it has no results yet.`;
      await refresh();
    }
  } catch (e) {
    error.textContent = String(e).replace(/^Error: /, "");
    input.focus();
  }
}

export function initRunScreen(): void {
  byId("run-settings").addEventListener("input", describeSettings);
  describeSettings();
  byId("seed").addEventListener("input", () => {
    seedTouched = true;
    byId("seed-error").textContent = "";
  });
  byId("run-start").addEventListener("click", () => void startRun());
  byId("run-cancel").addEventListener("click", () => {
    void call<{ cancelled: boolean }>("job_cancel")
      .then((c) => {
        if (!c.cancelled) return;
        stopping = true;
        byId<HTMLButtonElement>("run-cancel").disabled = true;
        byId("run-job").replaceChildren(el("p", {}, el("strong", { text: STOPPING })));
      })
      .catch((e) => (byId("run-error").textContent = String(e)));
  });
  byId("run-resume").addEventListener("click", () => {
    if (resumeId) void resumeRun(resumeId);
  });
  byId("run-resume-single").addEventListener("click", () => {
    if (resumeId) void resumeRun(resumeId, true);
  });
  byId("run-see-results").addEventListener("click", () => {
    const dir = byId("run-see-results").dataset.dir;
    if (dir) openResults(dir);
  });
  byId("open-run").addEventListener("click", () => void openFolder());
  byId("open-path").addEventListener("keydown", (e) => {
    if (e.key === "Enter") void openFolder();
  });
}

/** Called each time the screen is shown. */
export async function runScreenShown(): Promise<void> {
  byId("run-error").textContent = "";
  try {
    const s = await refresh();
    if (s.job?.kind === "picker" && s.job.state === "running" && s.region) await waitForLists();
    if (s.job?.state === "running") await poll();
  } catch (e) {
    byId("run-error").textContent = String(e).replace(/^Error: /, "");
  }
}
