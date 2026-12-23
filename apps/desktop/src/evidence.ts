import type { FitRow, RunSummary, StageFit, ThroughPairing } from "./api";

type External = RunSummary["external_and_trucks"];

/** Use the original movement. An excluded movement has no modeled value. */
export function zeroMismatch(row: { modeled: number | null; weekday_vehicles: number }) {
  if (row.modeled === null) return null;
  if (row.modeled === 0 && row.weekday_vehicles > 0) return "no-flow";
  if (row.weekday_vehicles === 0 && row.modeled > 0) return "no-counted-vehicles";
  return null;
}

function known(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0;
}

/** A link cannot supply both a two-way total and a directional count.
 * Class rows repeat the observations in each all-class total. */
export function assignmentExclusions(summaries: {
  road_class: string | null; unassignable_links: number; unassignable_observations: number;
}[]): string {
  let links = 0, observations = 0;
  for (const row of summaries) {
    if (row.road_class !== null) continue;
    links += row.unassignable_links;
    observations += row.unassignable_observations;
  }
  if (!links) return "";
  return `The model cannot assign trips to ${links} counted ${links === 1 ? "road" : "roads"}. The error statistics omit ${observations} ${observations === 1 ? "observation" : "observations"} there. Review those roads before interpreting the errors.`;
}

/** LODES primary jobs, not simulated persons, daily trips or a census of all workers.
 * The same internal jobs enter both denominators. Never add the two percentages. */
export function boundaryExposure(ex: External | null) {
  const c = ex?.commuting;
  const inside = c?.resident_jobs_inside;
  const out = c?.resident_jobs_outside;
  const incoming = c?.jobs_held_by_nonresidents;
  function share(flow: unknown) {
    if (!known(inside) || !known(flow) || inside + flow === 0) return null;
    return { numerator: flow, denominator: inside + flow, fraction: flow / (inside + flow) };
  }
  const coverage = c?.basis;
  const counted = ex?.stations_with_hpms_count;
  const stations = ex?.stations;
  const stationVolume = known(ex?.station_daily_volume) ? ex.station_daily_volume : null;
  const through = known(ex?.through_vehicle_trips) ? ex.through_vehicle_trips : null;
  return {
    stationVolume, through,
    noThrough: known(stations) && stations > 0 && stationVolume !== null && stationVolume > 0 && through === 0,
    nonwork: known(ex?.nonwork_crossing_vehicle_trips) ? ex.nonwork_crossing_vehicle_trips : null,
    trucks: known(ex?.truck_trips_crossing_edge) ? ex.truck_trips_crossing_edge : null,
    residents: coverage?.outbound_read ? share(out) : null,
    jobs: coverage ? share(incoming) : null,
    counted: known(counted) && known(stations) && counted <= stations && stations > 0 ? { counted, stations } : null,
    older: coverage?.earlier_states?.filter(s => s.jobs_from_region > 0) ?? [],
    missing: coverage?.missing_states ?? [],
    loadedOutbound: coverage?.outbound_read === true,
    year: coverage?.study_year,
    unrouted: known(c?.unrouted_vehicle_trips) ? c.unrouted_vehicle_trips : null,
    unzoned: known(c?.jobs_without_zone) ? c.jobs_without_zone : null,
  };
}

/** Crossings, not trips. Suppress rounding noise at the table's one decimal
 * place. There is no acceptable error threshold for a study here. */
export function throughShortfall(p: ThroughPairing | null) {
  if (!p) return null;
  const gap = p.target_ends - p.paired_ends;
  return gap >= 0.05 ? gap : null;
}

/** A county's shares of the two recorded cross-boundary flows. Never divide
 * by internal jobs or assume that an absent workplace file reports zero. */
export function countyJobs(ex: External | null) {
  const c = ex?.commuting;
  const list = c?.outside_counties;
  if (!Array.isArray(list?.rows) || !c?.basis?.outbound_read || c.basis.job_type !== "JT01") return null;
  const out = c.resident_jobs_outside;
  const incoming = c.jobs_held_by_nonresidents;
  if (!known(out) || !known(incoming)) return null;
  const ids = new Set<string>();
  let sumOut = 0, sumIn = 0;
  for (const r of list.rows) {
    if (ids.has(r.geoid) || !/^\d{5}$/.test(r.geoid)) return null;
    ids.add(r.geoid);
    if (!known(r.local_jobs_held_by_their_residents)) return null;
    if (r.resident_jobs_there !== null) {
      if (!known(r.resident_jobs_there) || !known(r.workplace_year)) return null;
      sumOut += r.resident_jobs_there;
    } else if (r.workplace_year !== null) return null;
    sumIn += r.local_jobs_held_by_their_residents;
  }
  if (sumOut !== out || sumIn !== incoming) return null;
  return { out, incoming, year: c.basis.study_year, namesYear: list.gazetteer_year,
    rows: list.rows.map(r => ({
      ...r,
      outShare: r.resident_jobs_there === null || !out ? null : r.resident_jobs_there / out,
      inShare: !incoming ? null : r.local_jobs_held_by_their_residents / incoming,
    })),
  };
}

export const NO_THROUGH_NOTE = "The model includes traffic at the boundary but estimates no trips passing through the region. It limits through pairs to freeways, expressways and principal arterials. Check results/external_stations.csv and look for plausible through routes on other roads. A zero estimate does not establish that no vehicles pass through.";

export function fitLine(fit: StageFit): string {
  return `${fit.within} within tolerance, ${fit.outside} outside, ${fit.unavailable} unavailable`;
}

/** Use the Rust assessment for thresholds and changes in the target. */
export function fitNotes(row: FitRow, first: FitRow, fixed: FitRow): string[] {
  if (row.state === "unavailable") return [row.reason || "A comparable model and target pair is missing."];
  const notes: string[] = [];
  if (row.zero_model) notes.push("Zero modeled with a positive target. Check whether this choice is available.");
  if (row.target === 0) notes.push("Observed zero. Review sampling error.");
  if (fixed.state === "within" && row.state === "outside") notes.push("Moved outside after feedback.");
  if (first.difference !== null && row.difference !== null && Math.abs(row.difference) > Math.abs(first.difference)) {
    notes.push("Farther from target than before adjustment.");
  }
  return notes;
}

export const SOURCE_ROLE: Record<string, string> = {
  vehicles_available: "ACS vehicle availability also contributes to the population inputs. Ownership shares can agree while household differences remain.",
  commute_mode: "The survey measures usual travel to work. The model assigns internal work destinations first and later changes the trips loaded on roads and transit.",
  commute_distance: "The comparison covers only home and job locations inside the region. Trips to outside workplaces are absent from this distance measure.",
  home_to_work_flows: "LODES also supplies job locations and boundary flows. The distance adjustment uses the same family of data.",
  commute_time: "The comparison uses morning road times. Reported commute times can include other modes, departure periods and trips beyond the boundary.",
  traffic_volumes: "The model uses some HPMS counts at the boundary. Other sections can contribute to class medians. A modeled weekday differs from annual average daily traffic, which includes weekends.",
  transit: "Compare agency coverage and the service period first. Scheduled service, passenger trips and boardings measure different things.",
};

type Choice = { seed?: number; constants_adjusted?: boolean };

/** The list covers the same counties. Unselected folders are never verified. */
export function omittedRuns(n: number): string {
  if (n <= 0) return "";
  const runs = n === 1 ? "run in these counties was" : "runs in these counties were";
  return `${n} other listed ${runs} not selected. Compatibility was not checked.`;
}

/** A small signed change can be the only worsening in the experiment. */
export function pairNumber(value: number | null, signed = false): string {
  if (value === null || !Number.isFinite(value)) return "n/a";
  const n = Math.abs(value);
  const sign = value < 0 ? "−" : signed && value > 0 ? "+" : "";
  return sign + (n > 0 && n < 0.0005 ? n.toPrecision(2)
    : n.toLocaleString("en-US", { minimumFractionDigits: 3, maximumFractionDigits: 3 }));
}

/** With missing pairs a blank adverse list is inconclusive. */
export function gapCoverage(targets: { paired: number }[], seeds: number) {
  const possible = targets.length * seeds;
  const available = targets.reduce((sum, target) => sum + target.paired, 0);
  if (available === 0) return "No target changes are available. The effect of adjustment on these gaps is unknown.";
  if (available < possible) return `${possible - available} of ${possible} target changes are unavailable across the selected seeds. Missing comparisons can hide a larger gap.`;
  return "";
}

/** Catch omissions and duplicate roles while the user is choosing runs.
 * Rust verifies the evidence and rebuilds every pair on submit and save. */
export function pairSelection(choices: Choice[], listed = choices.length): { ready: boolean; text: string } {
  const seeds = new Map<number, Set<boolean>>();
  for (const choice of choices) {
    const seed = choice.seed;
    if (seed === undefined || !Number.isSafeInteger(seed) || seed < 0) {
      return { ready: false, text: "Use runs with known whole-number seeds the app can represent exactly." };
    }
    const roles = seeds.get(seed) ?? new Set<boolean>();
    const adjusted = choice.constants_adjusted === true;
    if (roles.has(adjusted)) {
      return { ready: false, text: `Seed ${seed} has two ${adjusted ? "adjusted" : "borrowed"} runs. Select just one.` };
    }
    roles.add(adjusted);
    seeds.set(seed, roles);
  }
  const missing = [...seeds].filter(([, roles]) => roles.size === 1)
    .map(([seed, roles]) => `${seed} (${roles.has(true) ? "borrowed" : "adjusted"})`);
  if (missing.length) return { ready: false, text: `Still needed for seed ${missing.join(", ")}.` };
  if (seeds.size < 2) return { ready: false, text: "Include a second seed to see how the change varies." };
  const omitted = omittedRuns(listed - choices.length);
  return { ready: true, text: `${seeds.size} complete pairs selected. The app will verify the selected folders and compare inputs. ${omitted}`.trim() };
}
