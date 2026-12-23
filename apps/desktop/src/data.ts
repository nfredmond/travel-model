// Screen 2: review the data found. Built entirely on the data layer's
// provenance ledger and notices, so a new source appears here with no
// change to this file: each ledger record is one row, each notice one item,
// and each file a download still needs one row.

import { call, earlyBoundaryCheck, pausePicker, prioritizeBoundaries, sameRegion, visibleDataReport, type DataStatus, type JobView, type PlannedFile, type ReportView, type SourceRecord } from "./api";
import { byId, bytes, day, downloadLine, downloadSize, el, modelSize, plural, sharingNotice, termsSummary, vintage } from "./dom";
import { boundaryDownload } from "./diagnostics";

const STEP_STATE: Record<string, string> = {
  waiting: "waiting",
  running: "working",
  ready: "ready",
  to_download: "files to download",
  failed: "failed",
  cancelled: "stopped",
  not_run: "not run",
};

const CACHE_STATUS: Record<SourceRecord["cache_status"], string> = {
  downloaded: "Downloaded in this session",
  reused: "In the cache",
  extracted: "Extracted from a larger published file",
};

let polling = false;
let prioritizing = false;

function sleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

function renderRegion(s: DataStatus): void {
  const box = byId("data-region");
  byId("data-setup").hidden = !s.region;
  if (!s.region) {
    box.replaceChildren(
      el("p", {}, "No region is chosen yet. ", el("a", { text: "Pick a region", attrs: { href: "#region" } }), " first."),
    );
    return;
  }
  box.replaceChildren(
    el(
      "p",
      { class: "lead" },
      el("strong", { text: s.region.name }),
      ` · ${plural(s.region.counties.length, "county", "counties")} (${s.region.counties.join(", ")}) · `,
      el("a", { text: "Change study area", attrs: { href: "#region" } }),
    ),
  );
}

/** Says a download did not finish, and for which region. Redrawn on every status. */
function renderInterrupted(s: DataStatus): void {
  const box = byId("data-interrupted");
  const it = s.interrupted;
  if (!it || s.job?.state === "running") {
    box.replaceChildren();
    return;
  }
  let text: string;
  if (!it.region) {
    text = "A record of an unfinished download is in the app's folder, but it cannot be read. Select Check again to see what is in the cache.";
  } else if (sameRegion(it.region, s.region)) {
    const report = visibleDataReport(s);
    const need = report?.complete && !s.offline && report.to_download.length > 0;
    text =
      "A download for this region stopped before it finished, for example because the app was closed. Files that finished are kept, and the OpenStreetMap extract continues from where it stopped." +
      (need ? " Select Download to continue." : "");
  } else {
    text = `A download for another region, ${it.region.name}, stopped before it finished. Its finished files are kept. To continue it, choose that region again and select Download.`;
  }
  const line = el("p", { class: "notice", text });
  if (box.textContent !== text) box.replaceChildren(line);
}

function renderJob(j: JobView | null): void {
  // Only the one-line status is a live region, so a screen reader hears
  // each change of stage, not every progress tick.
  const status = byId("data-job");
  const detail = byId("data-progress");
  const running = j?.state === "running" || prioritizing;
  byId("data-continue").hidden = running;
  byId<HTMLButtonElement>("cancel").hidden = !running || prioritizing;
  byId<HTMLButtonElement>("check").disabled = running;
  byId<HTMLButtonElement>("download").disabled = running;
  byId<HTMLInputElement>("offline").disabled = running;
  byId<HTMLInputElement>("nces-accept").disabled = running;
  if (prioritizing) {
    status.replaceChildren(el("p", { text: "Pausing the file check to get the Census boundaries." }));
    detail.replaceChildren();
    return;
  }
  if (!j) {
    status.replaceChildren();
    detail.replaceChildren();
    return;
  }
  // The app writes each status as a whole sentence; it is shown as written.
  if (status.textContent !== j.message) status.replaceChildren(el("p", {}, el("strong", { text: j.message })));
  const parts: HTMLElement[] = [];
  if (running) parts.push(...Object.values(j.downloads).map(downloadLine));
  if (j.error) parts.push(el("p", { class: "error", text: j.error }));
  if (running || j.kind === "fetch") {
    const list = el("ol", { class: "step-list" });
    for (const st of j.steps) {
      list.append(el("li", { class: `step-${st.state}` }, `${st.title}: `, el("strong", { text: STEP_STATE[st.state] ?? st.state })));
    }
    // Keep the planner's choice to open or close the list between updates.
    const old = detail.querySelector("details");
    const open = old ? old.open : running;
    const d = el("details", {}, el("summary", { text: "Download progress by source" }), list);
    d.open = open;
    parts.push(d);
  }
  detail.replaceChildren(...parts);
}

function sizeCell(f: PlannedFile, r: ReportView): string {
  if (f.size_bytes !== null) return bytes(f.size_bytes);
  if (f.is_listing) return "small";
  if (f.range_read) return "not in the total";
  if (r.offline) return "unknown offline";
  if (f.size_note) return "not asked";
  return "not reported";
}

function downloadTable(files: PlannedFile[], caption: string, r: ReportView): HTMLElement {
  const table = el("table");
  table.append(el("caption", { text: caption }));
  table.append(
    el(
      "thead",
      {},
      el("tr", {}, el("th", { text: "File", attrs: { scope: "col" } }), el("th", { class: "num", text: "Size", attrs: { scope: "col" } }), el("th", { text: "Source", attrs: { scope: "col" } })),
    ),
  );
  const body = el("tbody");
  for (const f of files) {
    body.append(
      el(
        "tr",
        {},
        el("td", {}, f.what, f.reason ? el("span", { class: "hint block", text: `The cached copy was not used: ${f.reason}.` }) : null),
        el("td", { class: "num" }, sizeCell(f, r), f.size_note ? el("span", { class: "hint block", text: f.size_note }) : null),
        el("td", {}, el("span", { class: "url", text: f.url })),
      ),
    );
  }
  table.append(body);
  return el("div", { class: "table-scroll", attrs: { tabindex: "0", role: "region", "aria-label": caption } }, table);
}

function datasetTable(records: SourceRecord[]): HTMLElement {
  const caption = `${plural(records.length, "file", "files")} the model inputs will read`;
  const table = el("table", { class: "dataset-table" });
  table.append(el("caption", { text: caption }));
  table.append(
    el(
      "thead",
      {},
      el(
        "tr",
        {},
        el("th", { text: "Dataset and source", attrs: { scope: "col" } }),
        el("th", { text: "Year or period", attrs: { scope: "col" } }),
        el("th", { class: "num", text: "Size", attrs: { scope: "col" } }),
        el("th", { text: "License or terms", attrs: { scope: "col" } }),
        el("th", { text: "Status", attrs: { scope: "col" } }),
      ),
    ),
  );
  const body = el("tbody");
  for (const r of records) {
    const details = el(
      "details",
      {},
      el("summary", { text: "Details", attrs: { "aria-label": `Details for ${r.title}` } }),
      el(
        "dl",
        {},
        el("dt", { text: "How the date was chosen" }),
        el("dd", { text: r.vintage_method }),
        el("dt", { text: "Cite as" }),
        el("dd", { text: r.attribution }),
        el("dt", { text: "Downloaded from" }),
        el("dd", {}, el("span", { class: "url", text: r.source_url })),
        el("dt", { text: "Retrieved" }),
        el("dd", { text: r.retrieved_utc }),
        r.checksum_verified !== null ? el("dt", { text: "Publisher checksum" }) : null,
        r.checksum_verified !== null ? el("dd", { text: r.checksum_verified ? "matches the file" : "does not match" }) : null,
        r.notes.length > 0 ? el("dt", { text: "Notes" }) : null,
        r.notes.length > 0 ? el("dd", { text: r.notes.join("; ") }) : null,
      ),
    );
    body.append(
      el(
        "tr",
        {},
        el("td", {}, el("strong", { text: r.title }), el("span", { class: "hint block", text: r.publisher }), details),
        el("td", { text: vintage(r.vintage) }),
        el("td", { class: "num", text: bytes(r.size_bytes) }),
        el("td", {}, termsSummary(r.license), r.license.length > termsSummary(r.license).length ? el("details", {}, el("summary", { text: "Full terms", attrs: { "aria-label": `Full terms for ${r.title}` } }), el("p", { text: r.license })) : null),
        el("td", {}, CACHE_STATUS[r.cache_status], el("span", { class: "hint block", text: `retrieved ${day(r.retrieved_utc)}` })),
      ),
    );
  }
  table.append(body);
  return el("div", { class: "table-scroll", attrs: { tabindex: "0", role: "region", "aria-label": caption } }, table);
}

async function checkSizeFirst(s: DataStatus): Promise<void> {
  if (prioritizing) return;
  prioritizing = true;
  byId("data-error").textContent = "";
  byId("data-size").hidden = true;
  renderJob(s.job);
  try {
    await prioritizeBoundaries(s);
  } catch (e) {
    byId("data-error").textContent = String(e);
  } finally {
    prioritizing = false;
  }
  await poll();
}

function renderSize(s: DataStatus, report: ReportView | null): void {
  const box = byId("data-size");
  box.hidden = true;
  box.replaceChildren();
  if (prioritizing) return;
  const working = s.job?.state === "running";
  if (working ? !sameRegion(s.job?.region, s.region) : !report?.complete) return;
  if (s.zone_preview) {
    box.append(modelSize(s.zone_preview));
  } else {
    const early = earlyBoundaryCheck(s);
    const files = early ? { bytes: null } : !working && report ? boundaryDownload(report) : null;
    if (!files || s.offline) return;
    const size = early ? "The file size is pending. The data check will restart afterward." : files.bytes === null ? "File size unavailable." : `About ${bytes(files.bytes)} to download.`;
    const button = el("button", { text: "Check model size", attrs: {
      id: "download-zones", type: "button", "aria-describedby": "zone-download-help",
    } });
    button.addEventListener("click", () => early ? void checkSizeFirst(s) : void start("data_fetch_zones", { region: s.region }));
    box.append(button, el("p", { class: "hint", attrs: { id: "zone-download-help" },
      text: `Download only the Census block group boundaries to count zones and estimate memory for the travel tables. ${size}` }));
  }
  box.hidden = false;
}

function renderReport(s: DataStatus): void {
  const box = byId("data-report");
  const download = byId<HTMLButtonElement>("download");
  const r = prioritizing ? null : visibleDataReport(s);
  renderSize(s, r);
  if (!r) {
    box.replaceChildren();
    download.hidden = true;
    return;
  }
  const files = r.to_download.filter((f) => !f.is_listing);
  const sized = files.filter((f) => !f.range_read);
  const listings = r.to_download.filter((f) => f.is_listing);
  const failed = r.steps.filter((st) => st.state === "failed");
  const ready = r.steps.filter((st) => st.state === "ready").length;
  const later = r.steps.filter((st) => st.not_sized);
  const noted = r.steps.filter((st) => st.note);
  const total = downloadSize(r);
  const parts: HTMLElement[] = [];

  // Summary.
  const summary = el("ul", { class: "summary" });
  summary.append(el("li", { text: `${ready} of ${r.steps.length} data sources are complete in the cache.` }));
  if (files.length > 0 && r.offline) {
    summary.append(el("li", { text: `${plural(files.length, "file is", "files are")} missing from the cache. Sizes can be checked only online.` }));
  } else if (files.length > 0) {
    if (sized.length > 0) {
      summary.append(el("li", { text: `${plural(sized.length, "file", "files")} to download (${total}).` }));
    }
    if (r.range_read_files > 0) {
      summary.append(
        el("li", {
          text: `The app reads part of ${plural(r.range_read_files, "national table", "national tables")}, usually less than 1 MB each. The estimate excludes these requests. The app downloads the full file only if the server requires it.`,
        }),
      );
    }
    if (r.unknown_sizes > 0) summary.append(el("li", { text: `${plural(r.unknown_sizes, "file's server", "files' servers")} gave no size, so the total leaves ${r.unknown_sizes === 1 ? "it" : "them"} out.` }));
    if (r.size_probe_failures > 0) {
      summary.append(
        el("li", {
          class: "error",
          text: `The app could not reach the servers to ask the size of ${plural(r.size_probe_failures, "file", "files")}, so the total leaves ${r.size_probe_failures === 1 ? "it" : "them"} out. The first error was: ${r.size_probe_error ?? "not recorded"}`,
        }),
      );
    }
  }
  if (later.length > 0) {
    summary.append(el("li", { text: `More files will follow for ${plural(later.length, "source", "sources")} that cannot be listed yet, so the total is a minimum: ${later.map((st) => st.title).join("; ")}.` }));
  }
  if (listings.length > 0) summary.append(el("li", { text: `${plural(listings.length, "directory listing or catalog", "directory listings or catalogs")} must be read online before the exact files are known.` }));
  if (failed.length > 0) summary.append(el("li", { class: "error", text: `${plural(failed.length, "source", "sources")} failed the check; see below.` }));
  if (r.download_errors.length > 0) summary.append(el("li", { class: "error", text: `${plural(r.download_errors.length, "source", "sources")} could not be downloaded; see below.` }));
  summary.append(el("li", { text: `${plural(r.notices.length, "notice", "notices")} about gaps and limits.` }));
  parts.push(el("h2", { text: "Data availability" }));
  if (!r.complete) {
    parts.push(el("p", { class: "notice", text: "This check was stopped before every source was checked, so the list below is incomplete. Select Check again." }));
  }
  parts.push(summary, el("p", { class: "hint", text: `Checked ${r.created_utc.replace("T", " ").replace("Z", " UTC")}${r.offline ? ", offline" : ""}. Cached files are checked by size here and against their recorded SHA-256 when a download re-uses them.` }));

  parts.push(...sharingNotice(r.records));
  if (r.offline && r.to_download.length > 0) {
    parts.push(el("p", { class: "notice", text: "You are working offline. The files below are not in the cache. Turn off offline mode and download them, or copy a cache folder from a computer that has them." }));
  }

  // Downloads that failed, each with the reason the data layer gave.
  if (r.download_errors.length > 0) {
    parts.push(
      el("h2", { text: "Sources that could not be downloaded" }),
      el("p", { class: "hint", text: `From the download that ended ${r.download_errors[0].when_utc.replace("T", " ").replace("Z", " UTC")}. If every source failed, check the network connection and whether a firewall or proxy blocks these sites.` }),
      el("ul", {}, ...r.download_errors.map((d) => el("li", {}, el("strong", { text: d.title }), `: ${d.error ?? "no reason was recorded"}`))),
    );
  }

  // Failures of the check itself.
  if (failed.length > 0) {
    parts.push(el("h2", { text: "Sources that failed the check" }), el("ul", {}, ...failed.map((st) => el("li", {}, el("strong", { text: st.title }), `: ${st.error ?? "unknown error"}`))));
  }

  // What the list cannot show yet, and how parts of it were made.
  if (later.length > 0 || noted.length > 0) {
    // Sources that share one note (the eight ACS table sources) are listed together.
    const byText = new Map<string, string[]>();
    for (const [text, title] of [...later.map((st) => [st.not_sized ?? "", st.title]), ...noted.map((st) => [st.note ?? "", st.title])]) {
      byText.set(text, [...(byText.get(text) ?? []), title]);
    }
    parts.push(
      el("h2", { text: "Notes on the list of files" }),
      el("ul", {}, ...[...byText].map(([text, titles]) => el("li", {}, el("strong", { text: `${titles.join("; ")}: ` }), text))),
    );
  }

  // Notices.
  if (r.notices.length > 0) {
    const sorted = [...r.notices].sort((a, b) => (a.severity === b.severity ? 0 : a.severity === "warning" ? -1 : 1));
    parts.push(
      el("h2", { text: "Gaps and notices" }),
      el("p", { class: "hint", text: "Raised by the data layer while reading each source. Warnings affect what the model can represent." }),
      el(
        "ul",
        { class: "notices" },
        ...sorted.map((n) => el("li", { class: `notice-${n.severity}` }, el("strong", { text: n.severity === "warning" ? "Warning: " : "Note: " }), n.message, el("span", { class: "hint block", text: `Dataset: ${n.dataset_id}` }))),
      ),
    );
  }

  // Files to download.
  if (r.to_download.length > 0) {
    parts.push(el("h2", { text: r.offline ? "Missing from the cache" : "Files to download" }), downloadTable(r.to_download, `${plural(r.to_download.length, "file", "files")} not in the cache`, r));
  }

  // Datasets in the cache.
  parts.push(el("h2", { text: "Datasets in the cache" }));
  if (r.records.length === 0) parts.push(el("p", { text: "None yet." }));
  else parts.push(datasetTable(r.records));
  parts.push(el("p", { class: "hint", text: `Cache folder: ${s.cache_dir}` }));
  box.replaceChildren(...parts);

  const needDownload = r.complete && !r.offline && r.to_download.length > 0;
  download.hidden = !needDownload;
  download.textContent = files.length > 0 ? `Download ${plural(files.length, "file", "files")} (${total})` : "Download";
}

/** The private school survey needs the planner's agreement before any download. */
function renderNces(s: DataStatus): void {
  byId("nces-text").textContent = s.nces.agreement;
  byId<HTMLInputElement>("nces-accept").checked = s.nces.accepted;
  byId("nces-state").textContent = s.nces.accepted
    ? "You accepted this agreement on this computer, so the Private School Survey is one of the sources below."
    : "Until you accept, private schools are left out: the app does not download the Private School Survey.";
}

function renderAll(s: DataStatus): void {
  renderRegion(s);
  renderNces(s);
  renderJob(s.job);
  renderInterrupted(s);
}

async function poll(): Promise<void> {
  if (polling) return;
  polling = true;
  try {
    let lastJob = -1;
    let sizeAvailable = false;
    for (;;) {
      const s = await call<DataStatus>("data_status");
      renderAll(s);
      const running = s.job?.state === "running";
      // Draw the early action only when its state changes, preserving focus.
      const showSize = !!s.zone_preview || earlyBoundaryCheck(s);
      if (!running || s.job?.id !== lastJob) renderReport(s);
      else if (showSize !== sizeAvailable) renderSize(s, null);
      sizeAvailable = showSize;
      if (s.job) lastJob = s.job.id;
      if (!running) break;
      await sleep(500);
    }
  } catch (e) {
    byId("data-error").textContent = String(e);
  } finally {
    polling = false;
  }
}

async function start(cmd: "data_plan" | "data_fetch" | "data_fetch_zones", args: Record<string, unknown> = {}): Promise<void> {
  byId("data-error").textContent = "";
  try {
    await pausePicker(() => byId("data-job").replaceChildren(el("p", { text: "Pausing optional study area downloads." })));
    await call(cmd, args);
  } catch (e) {
    byId("data-error").textContent = String(e);
    return;
  }
  await poll();
}

export function initDataScreen(): void {
  byId("check").addEventListener("click", () => void start("data_plan"));
  byId("download").addEventListener("click", () => void start("data_fetch"));
  byId("cancel").addEventListener("click", () => {
    void call("job_cancel").then(() => poll()).catch((e) => (byId("data-error").textContent = String(e)));
  });
  const offline = byId<HTMLInputElement>("offline");
  offline.addEventListener("change", () => {
    void call("settings_set", { offline: offline.checked }).then(() => start("data_plan")).catch((e) => {
      offline.checked = !offline.checked;
      byId("data-error").textContent = String(e);
    });
  });
  const nces = byId<HTMLInputElement>("nces-accept");
  nces.addEventListener("change", () => {
    void call("settings_set", { accept_nces_data_usage_agreement: nces.checked })
      .then(() => start("data_plan"))
      .catch((e) => (byId("data-error").textContent = String(e)));
  });
}

/** Called each time the screen is shown: re-checks the cache for the region. */
export async function dataScreenShown(): Promise<void> {
  byId("data-error").textContent = "";
  let s: DataStatus;
  try {
    s = await call<DataStatus>("data_status");
  } catch (e) {
    byId("data-error").textContent = String(e);
    return;
  }
  byId<HTMLInputElement>("offline").checked = s.offline;
  renderAll(s);
  renderReport(s);
  if (!s.region) {
    renderAll({ ...s, job: null });
    renderReport({ ...s, report: null });
    return;
  }
  if (s.job?.state === "running") {
    await poll();
    return;
  }
  // A list for another region, or one from a check that was stopped, is
  // replaced by a new check.
  const usable = visibleDataReport(s)?.complete;
  if (!usable) await start("data_plan");
  else {
    renderAll(s);
    renderReport(s);
  }
}
