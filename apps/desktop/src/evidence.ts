import type { FitRow, RunSummary, StageFit } from "./api";

type External = RunSummary["external_and_trucks"];

function known(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0;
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
  return {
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
