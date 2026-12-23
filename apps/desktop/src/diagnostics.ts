// Read today's evidence and older run folders without attributing new
// convergence criteria or a wider definition of resident miles to old files.
import type { AssignmentView, IterationView, ReportView, RunEntry, RunResults, RunSummary } from "./api";

/** The Census download can include a separate boundary file for each state.
 * A partial total could understate the transfer, so show it only when known. */
export function boundaryDownload(report: ReportView): { bytes: number | null } | null {
  if (!report.complete || report.offline) return null;
  const step = report.steps.find(s => s.id === "tiger-bg");
  if (!step || step.state !== "to_download") return null;
  if (!step.missing.length || step.not_sized) return { bytes: null };
  let sum = 0;
  for (const file of step.missing) {
    if (file.is_listing || file.size_bytes === null || !Number.isSafeInteger(file.size_bytes) || file.size_bytes <= 0) {
      return { bytes: null };
    }
    sum += file.size_bytes;
  }
  return { bytes: Number.isSafeInteger(sum) ? sum : null };
}

export function metTarget(a: AssignmentView, target?: number): boolean {
  const gap = a.final_relative_gap;
  return a.converged === true && gap !== null && Number.isFinite(gap) && gap >= 0
    && (target === undefined || (Number.isFinite(target) && target > 0 && gap <= target));
}

export function assignmentLabel(iteration: IterationView, targets?: Record<string, number>): string {
  const periods = iteration.assignment;
  if (!periods?.length) return "No record";
  const n = periods.filter((p) => metTarget(p, targets?.[p.period])).length;
  return `${n} of ${periods.length}`;
}

function assignmentEvidence(c: RunSummary["convergence"]) {
  const last = c.iterations.at(-1);
  const periods = last?.assignment ?? [];
  const targets = c.assignment_gap_targets;
  const expected = ["EA", "AM", "MD", "PM", "EV"];
  const failed = periods.filter((a) => !metTarget(a, targets?.[a.period])).map((a) => a.period);
  if (c.assignment_converged !== undefined) {
    for (const p of expected) {
      if (periods.filter((a) => a.period === p).length !== 1 || !Number.isFinite(targets?.[p]) || !(Number(targets?.[p]) > 0)) failed.push(p);
    }
    for (const a of periods) if (!expected.includes(a.period)) failed.push(a.period);
  }
  return { periods, failed: [...new Set(failed)] };
}

// A final "yes" requires two directly comparable full-population iterations.
// In an adjusted run the first phase does not count toward the second.
function measuredFeedback(c: RunSummary["convergence"]): boolean | null {
  const previous = c.iterations.at(-2), last = c.iterations.at(-1);
  const limit = c.threshold_percent;
  if (!last || !previous || last.volume_change_from_zero || !Number.isFinite(limit) || limit <= 0
    || last.phase !== previous.phase || last.sample_share !== 1 || previous.sample_share !== 1) return null;
  let count = 0;
  for (let i = c.iterations.length - 1; i >= 0; i--) {
    const it = c.iterations[i];
    if (it.phase !== last.phase || it.sample_share !== 1) break;
    count++;
  }
  if (last.iterations_averaged !== count || previous.iterations_averaged !== count - 1
    || c.full_population_iterations_averaged_in_link_volumes !== count) return null;
  const volume = last.volume_change_percent, time = last.skim_change_percent;
  if (volume === null || time === null || !Number.isFinite(volume) || !Number.isFinite(time)
    || volume < 0 || time < 0) return null;
  return volume < limit && time < limit;
}

/** Distinguish tiny and nearly complete samples from no run or a full run. */
export function samplePercent(share: number): string {
  const p = 100 * share;
  if (p > 0 && p < 0.01) return "<0.01";
  if (p < 100 && p > 99.99) return ">99.99";
  return p.toLocaleString("en-US", { maximumFractionDigits: 2 });
}

/** Preserve the side of the stopping threshold when rounding to two places. */
export function feedbackChange(v: number | null, threshold: number): string {
  if (v === null || !Number.isFinite(v) || v < 0) return "Not measured";
  const text = v.toLocaleString("en-US", { useGrouping: false, minimumFractionDigits: 2, maximumFractionDigits: 2 });
  if (v < threshold && Number(text) >= threshold) return "<" + threshold;
  if (v >= threshold && Number(text) < threshold) return "≥" + threshold;
  if (v > 0 && v < 0.01 && v < threshold) return "<" + Math.min(0.01, threshold);
  return text;
}

/** Check the recorded period evidence before giving any view a success label. */
export function verifiedConvergence(c: RunSummary["convergence"]): boolean {
  return c.tested === true && c.converged === true && c.iterations.at(-1)?.converged === true
    && c.feedback_stable === true && measuredFeedback(c) === true
    && c.assignment_converged === true && !assignmentEvidence(c).failed.length;
}

export function convergenceMessage(c: RunSummary["convergence"]): string {
  const { periods, failed } = assignmentEvidence(c);
  const measured = measuredFeedback(c);
  let feedback: string;
  if (c.iterations.at(-1)?.volume_change_from_zero) {
    feedback = "The previous assignment had zero traffic. The model could not measure the percentage increase in traffic or test convergence.";
  } else if (!c.tested) {
    feedback = "There were too few consecutive full runs to measure changes in traffic and travel time.";
  } else if (measured === null) {
    feedback = "The run lacks a complete record of two comparable full iterations.";
  } else if (c.assignment_converged !== undefined && c.feedback_stable !== measured) {
    feedback = "The feedback status and the recorded changes do not agree. Review the final iterations in Charts.";
  } else if (measured) {
    feedback = `Traffic and travel time each changed by less than ${c.threshold_percent}% between the last two full runs.`;
  } else {
    feedback = `Traffic or travel time still changed by at least ${c.threshold_percent}% at the iteration limit.`;
  }
  if (failed.length || c.assignment_converged === false) {
    const names = failed.join(", ");
    return `Road assignment did not meet every target${names ? " (" + names + ")" : ""}. ${feedback} Review the gaps in Charts before using these volumes.`;
  }
  if (c.assignment_converged === undefined || !periods.length) {
    return `${feedback} This run did not record a combined check of feedback and road assignment.`;
  }
  if (c.assignment_converged !== true) return `${feedback} The road assignment status is missing or invalid.`;
  if (!verifiedConvergence(c)) return `${feedback} Road assignment met its targets. The run did not demonstrate convergence.`;
  return `The model converged. ${feedback} Road assignment met all ${periods.length} targets.`;
}

export function modelStatus(status: string): string {
  return /\buncalibrated\b/i.test(status) ? status : `Uncalibrated. ${status}`;
}

/** A finished run always records its iterations. Refuse a summary without them
 * before any view is drawn, so no other study's name stays on the page. */
export function requireIterations(summary: RunSummary | null | undefined): void {
  const list: unknown = summary?.convergence?.iterations;
  if (!Array.isArray(list) || list.length === 0) {
    throw new Error("This folder's summary.json has no record of the run's iterations. The file is incomplete, so its results cannot be shown.");
  }
}

/** A missing check can occur when a browser has retained an older app session. */
export function checkedFiles(record?: RunResults["integrity"]): RunResults["integrity"] {
  if (record?.verified === true && Number.isSafeInteger(record.files) && record.files > 0
    && typeof record.results_sha256 === "string" && /^[0-9a-f]{64}$/i.test(record.results_sha256)) return record;
  if (record?.verified === false && typeof record.problem === "string" && record.problem.trim()) return record;
  return { verified: false, problem: "No complete file check was available. Reopen the run in the current version of Travel Model." };
}

export function exportStatus(r: RunResults): string {
  const c = r.summary.convergence;
  const caveat = verifiedConvergence(c) ? "" : c.assignment_converged === undefined
    ? " Combined convergence was not recorded."
    : " The run did not demonstrate convergence.";
  const files = checkedFiles(r.integrity).verified ? "" : " Saved files could not be verified.";
  return modelStatus(r.model_status) + files + caveat;
}

/** Use the saved run for labels. A later comparison can add files to its ledger. */
export function inputVintages(r: RunResults): [string, string][] {
  const rows: [string, string][] = [];
  const records = r.provenance?.records ?? [];
  const unique = (a: string[]) => [...new Set(a.filter(Boolean))].sort();
  const vintages = (re: RegExp) => unique(records.filter((x) => re.test(x.dataset_id)).map((x) => x.vintage));
  const year = r.summary.population?.acs_year;
  if (Number.isInteger(year) && year > 1900) rows.push(["Census ACS", `${year - 4}–${year}`]);
  const lodes = r.summary.lodes;
  const names: Record<string, string> = { JT00: "all jobs", JT01: "primary jobs" };
  const employment = lodes?.employment_job_type ?? "JT00";
  const years = (states: string[] | undefined) => unique((states ?? []).map((s) => s.match(/\b\d{4}$/)?.[0] ?? ""));
  const employmentYears = years(lodes?.employment_states);
  const jobs = employmentYears.length ? employmentYears : vintages(/^lodes8-wac-[a-z]{2}-S000-JT00$/);
  if (jobs.length && names[employment]) rows.push(["LODES employment", `${jobs.join(", ")} ${names[employment]} (${employment})`]);
  const main = records.filter((x) => /^lodes8-od-main-[a-z]{2}-JT\d\d$/.test(x.dataset_id));
  const types = unique(main.map((x) => x.dataset_id.slice(-4)));
  const code = lodes ? lodes.commute_job_type : types.length === 1 ? types[0] : null;
  const regional = years(lodes?.commute_study_states?.states);
  const flows = regional.length ? regional : unique(main.filter((x) => x.dataset_id.endsWith("-" + code)).map((x) => x.vintage));
  if (code && names[code] && flows.length) {
    const basis = r.summary.external_and_trucks?.commuting?.basis;
    const extra = basis ? basis.earlier_states.map((s) => `${s.usps} ${s.year}`) : unique(records.flatMap((x) => {
      const state = x.dataset_id.match(/^lodes8-od-aux-([a-z]{2})-(JT\d\d)$/);
      return state && state[2] === code && /^\d{4}$/.test(x.vintage) && !flows.includes(x.vintage)
        ? [`${state[1].toUpperCase()} ${x.vintage}`] : [];
    }));
    rows.push(["LODES commuting", `${flows.join(", ")} ${names[code]} (${code})${extra.length ? ", auxiliary files " + extra.join(", ") : ""}`]);
  } else if (main.length) {
    rows.push(["LODES commuting", "Original job series unconfirmed. See Data sources."]);
  }
  const traffic = vintages(/^hpms-[a-z]{2}$/);
  if (traffic.length) rows.push(["FHWA HPMS", traffic.join(", ")]);
  const osm = r.run.data?.openstreetmap;
  const dates = unique([osm?.edits_up_to, ...(osm?.neighbors ?? []).map((n) => n.edits_up_to)]
    .map((s) => s?.match(/^\d{4}-\d{2}-\d{2}/)?.[0] ?? ""));
  if (dates.length) rows.push(["OpenStreetMap extracts", dates.join(", ")]);
  return rows;
}

export function residentBasis(s: RunSummary): string {
  if (s.totals.resident_miles_include_boundary_trips === true) return "residents including trips to the boundary";
  if (s.external_and_trucks) return "residents excluding replacement trips to the boundary";
  return "modeled resident car trips";
}

/** Older runs recorded the last assignment by vehicle class, before a daily total was added. */
export function dailyRoadDemand(s: RunSummary): number | null {
  const total = s.totals.road_demand_vehicle_trips_daily;
  if (total !== undefined) return typeof total === "number" && Number.isFinite(total) && total >= 0 ? total : null;
  const rows = s.external_and_trucks?.by_class;
  if (!rows?.length || new Set(rows.map(row => row.class)).size !== rows.length ||
      rows.some(row => !row.class || !Number.isFinite(row.daily_vehicle_trips) || row.daily_vehicle_trips < 0)) return null;
  return rows.reduce((sum, row) => sum + row.daily_vehicle_trips, 0);
}

/** Earlier exports did not distinguish resident mileage from all traffic. */
export function allTrafficMiles(s: RunSummary): number | null {
  const total = s.totals.vehicle_miles_daily_assigned_inside_region;
  return Number.isFinite(s.totals.vehicle_miles_per_person_inside_region_all_traffic) &&
    typeof total === "number" && Number.isFinite(total) ? total : null;
}

// A study name is editable. Compare the counties recorded in both files instead.
function countySet(codes?: string[]): string | null {
  if (!Array.isArray(codes) || !codes.length || new Set(codes).size !== codes.length ||
      codes.some(code => typeof code !== "string" || !/^\d{5}$/.test(code))) return null;
  return [...codes].sort().join(",");
}

function folderKey(path: string): string {
  return path.replaceAll("\\", "/").replace(/\/+$/, "").toLowerCase();
}

export function comparisonCandidates(current: RunResults, entries: RunEntry[]): RunEntry[] {
  const area = countySet(current.run.counties);
  if (!area) return [];
  const seen = new Set([folderKey(current.dir)]);
  return entries.filter(e => {
    if (!e.finished || e.state !== "finished" || countySet(e.counties) !== area) return false;
    const key = folderKey(e.dir);
    if (!key || seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

function sourceFiles(r: RunResults): Map<string, Set<string>> | null {
  const records = r.provenance?.records;
  if (!records?.length) return null;
  const files = new Map<string, Set<string>>();
  for (const a of records) {
    // Multiple downloads of the same bytes do not constitute an input change.
    if (!a.dataset_id || !a.vintage || !a.sha256 || !/^[0-9a-f]{64}$/i.test(a.sha256)) return null;
    const values = files.get(a.dataset_id) ?? new Set<string>();
    values.add(a.vintage + "/" + a.sha256.toLowerCase());
    files.set(a.dataset_id, values);
  }
  return files;
}

// Compare the saved setting values independent of field order, preserving the order of sample shares.
function settingsKey(settings: unknown): string | undefined {
  return JSON.stringify(settings, (_, v) => v && typeof v === "object" && !Array.isArray(v)
    ? Object.fromEntries(Object.keys(v).sort().map(key => [key, v[key]])) : v);
}

/** Recheck both folders at comparison time, including the run already on screen. */
export function compareRuns(displayed: RunResults, current: RunResults, reference: RunResults) {
  const shown = checkedFiles(displayed.integrity);
  const now = checkedFiles(current.integrity);
  const base = checkedFiles(reference.integrity);
  if (!now.verified) throw new Error("The open run failed its file check. " + now.problem);
  if (!base.verified) throw new Error("The reference run failed its file check. " + base.problem);
  if (!shown.verified || shown.results_sha256 !== now.results_sha256 ||
      folderKey(displayed.dir) !== folderKey(current.dir) || displayed.run.build !== current.run.build) {
    throw new Error("The open run changed or could not be verified. Reopen it before comparing.");
  }
  if (folderKey(reference.dir) === folderKey(current.dir)) throw new Error("Choose a different run folder.");
  const area = countySet(current.run.counties);
  if (!area || [current, reference].some(r => countySet(r.run.counties) !== area ||
      countySet(r.summary.region.counties) !== area)) throw new Error("The county lists do not match.");
  requireIterations(current.summary);
  requireIterations(reference.summary);
  for (const r of [current, reference]) {
    if (!Number.isSafeInteger(r.run.seed) || r.run.seed !== r.summary.seed) {
      throw new Error("The seed is missing or inconsistent in a run folder.");
    }
  }
  const changes: string[] = [];
  if (current.run.seed !== reference.run.seed) changes.push("Different seeds can change individual choices.");
  if (current.run.build !== reference.run.build) changes.push("The runs used different engine builds.");
  if (current.run.model_pack.sha256_of_files !== reference.run.model_pack.sha256_of_files) {
    changes.push("The model pack files differ.");
  }
  if (current.run.include_private_schools !== reference.run.include_private_schools) {
    changes.push("The private school data settings differ.");
  }
  if (settingsKey(current.run.feedback) !== settingsKey(reference.run.feedback)) {
    changes.push("The traffic assignment or feedback settings differ.");
  }
  if (settingsKey(current.run.constant_adjustment) !== settingsKey(reference.run.constant_adjustment)) {
    changes.push("The settings for adjusting model constants differ.");
  }
  if (settingsKey(current.run.run_options) !== settingsKey(reference.run.run_options)) {
    changes.push("The model options differ.");
  }
  if (!current.run.run_key || !reference.run.run_key) {
    changes.push("The complete settings could not be compared.");
  } else if (current.run.run_key !== reference.run.run_key && !changes.length) {
    changes.push("The recorded model settings differ.");
  }
  const match = now.results_sha256.toLowerCase() === base.results_sha256.toLowerCase();
  if (!match && current.summary.region.name !== reference.summary.region.name) {
    changes.push("The study area names differ. The name affects the results signature even when travel estimates agree.");
  }
  if (current.summary.region.zones !== reference.summary.region.zones) changes.push("The number of zones differs.");
  const a = sourceFiles(current), b = sourceFiles(reference);
  const changedSources: string[] = [];
  if (!a || !b) {
    changes.push("At least one source list lacks a date or file checksum.");
  } else {
    for (const key of new Set([...a.keys(), ...b.keys()])) {
      const x = a.get(key), y = b.get(key);
      if (!x || !y || x.size !== y.size || [...x].some(v => !y.has(v))) changedSources.push(key);
    }
  }
  if (!verifiedConvergence(current.summary.convergence)) changes.push("The open run did not demonstrate convergence.");
  if (!verifiedConvergence(reference.summary.convergence)) changes.push("The reference run did not demonstrate convergence.");
  return { match, changes, changedSources: changedSources.sort() };
}

export function comparisonValues(reference: unknown, current: unknown, decimals: number, scale = 1): string[] {
  const numeric = (v: unknown) => typeof v === "number" && Number.isFinite(v) ? v * scale : null;
  const a = numeric(reference), b = numeric(current);
  const format = (n: number | null) => n === null ? "Unavailable"
    : n.toLocaleString("en-US", { minimumFractionDigits: decimals, maximumFractionDigits: decimals });
  if (a === null || b === null) return [format(a), format(b), "Unavailable"];
  const change = b - a;
  // Preserve the sign of small changes even when both displayed totals round alike.
  const magnitude = Math.abs(change);
  const limit = 10 ** -(decimals + 2);
  if (magnitude > 0 && magnitude < limit) {
    return [format(a), format(b), (change < 0 ? "Down" : "Up") + " <" + limit.toFixed(decimals + 2)];
  }
  const number = magnitude > 0 && magnitude < 0.5 * 10 ** -decimals
    ? magnitude.toLocaleString("en-US", { maximumFractionDigits: decimals + 2 }) : format(magnitude);
  return [format(a), format(b), (change < 0 ? "−" : change > 0 ? "+" : "") + number];
}

/** Keep direction consistent with a table shown to one decimal place. */
export function rampDifference(delta: number): string {
  if (!Number.isFinite(delta)) return "The difference from the federal counts is unavailable.";
  const amount = Math.abs(delta).toLocaleString("en-US", { minimumFractionDigits: 1, maximumFractionDigits: 1 });
  if (amount === "0.0") return "Assigned traffic matches the federal counts to the nearest tenth of a vehicle.";
  return `That is ${amount} ${delta < 0 ? "below" : "above"} the federal counts.`;
}
