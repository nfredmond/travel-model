// One function reaches the Rust side in both modes: the desktop window
// calls the Tauri command `api`, and browser mode posts to /api/<command>
// on the local server the app runs with --serve. Both run the same Rust code.

interface TauriGlobal {
  core: { invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> };
}

declare global {
  interface Window {
    __TAURI__?: TauriGlobal;
  }
}

export function inDesktopApp(): boolean {
  return window.__TAURI__ !== undefined;
}

// Browser mode: the app prints an address ending in ?session=<key>, a
// per-run key the server requires on every command. It is read from the
// address once and kept in sessionStorage, so a reload still works.
const SESSION_STORAGE_KEY = "tm-session";
let sessionKey: string | null | undefined;

function browserSessionKey(): string | null {
  if (sessionKey === undefined) {
    const fromAddress = new URLSearchParams(location.search).get("session");
    let stored: string | null = null;
    try {
      if (fromAddress) {
        sessionStorage.setItem(SESSION_STORAGE_KEY, fromAddress);
        // Once this tab has it, a copied address should not carry the key.
        const clean = new URL(location.href);
        clean.searchParams.delete("session");
        history.replaceState(history.state, "", clean);
      }
      stored = sessionStorage.getItem(SESSION_STORAGE_KEY);
    } catch {
      // Storage is blocked: the key from the address still works until a reload.
    }
    sessionKey = fromAddress ?? stored;
  }
  return sessionKey;
}

export async function call<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  const tauri = window.__TAURI__;
  if (tauri) {
    try {
      return await tauri.core.invoke<T>("api", { cmd, args });
    } catch (e) {
      throw new Error(typeof e === "string" ? e : String(e));
    }
  }
  const headers: Record<string, string> = { "Content-Type": "application/json" };
  const key = browserSessionKey();
  if (key) headers["X-TM-Token"] = key;
  const response = await fetch(`/api/${cmd}`, {
    method: "POST",
    headers,
    body: JSON.stringify(args),
  });
  if (response.status === 401) {
    throw new Error(
      "This page was opened without its session key. Open the address the app printed when it started, or start the app again.",
    );
  }
  let body: unknown;
  try {
    body = await response.json();
  } catch {
    throw new Error(`The app answered with HTTP ${response.status} and no readable message.`);
  }
  if (!response.ok) {
    const message = (body as { error?: string }).error;
    throw new Error(message ?? `HTTP ${response.status}`);
  }
  return body as T;
}

// ---------------------------------------------------------------- shapes

export interface SourceRecord {
  dataset_id: string;
  title: string;
  publisher: string;
  vintage: string;
  vintage_method: string;
  size_bytes: number;
  license: string;
  attribution: string;
  source_url: string;
  retrieved_utc: string;
  cache_status: "downloaded" | "reused" | "extracted";
  notes: string[];
  checksum_verified: boolean | null;
}

export interface RegionView {
  name: string;
  counties: string[];
}

export interface Download {
  label: string;
  bytes_done: number;
  bytes_total: number | null;
}

export interface JobView {
  id: number;
  kind: "picker" | "plan" | "fetch" | "run";
  state: "running" | "done" | "failed" | "cancelled";
  /** What is happening now, or how the task ended, as a whole sentence. */
  message: string;
  /** The region a check or download runs for. */
  region: RegionView | null;
  steps: { id: string; title: string; state: string }[];
  downloads: Record<string, Download>;
  file_label: string | null;
  bytes_done: number;
  bytes_total: number | null;
  error: string | null;
}

export interface PickerStatus {
  loaded: boolean;
  /** County search is available, with more sources still to read. */
  partial?: boolean;
  job: JobView | null;
  county_year?: number;
  county_count?: number;
  population_year?: number | null;
  place_population_year?: number | null;
  mpo_compiled?: string | null;
  mpo_count?: number | null;
  place_year?: number | null;
  place_count?: number | null;
  outline_year?: number | null;
  map_year?: number | null;
  problems?: string[];
  island_areas_note?: string;
  sources?: SourceRecord[];
}

/** Yield the cache to the planner's next task. Rust checks the task kind
 * under the job lock so this cannot stop a model run or data download. */
export async function pausePicker(waiting: () => void): Promise<void> {
  const { cancelled } = await call<{ cancelled: boolean }>("picker_pause");
  if (!cancelled) return;
  waiting();
  for (;;) {
    const { job } = await call<{ job: JobView | null }>("job_status");
    if (job?.kind !== "picker" || job.state !== "running") return;
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
}

export interface SearchHit {
  kind: "county" | "mpo" | "place";
  id: string;
  label: string;
  population: number | null;
}

export interface SearchPage {
  hits: SearchHit[];
  per_kind: number;
  county_matches: number;
  mpo_matches: number;
  place_matches: number;
  /** Set when the search names something that cannot be chosen. */
  note: string | null;
}

export interface CountyMatchView {
  geoid: string;
  /** False for a code that is not in the county list (a retired county). */
  can_add: boolean;
  name: string | null;
  share: number | null;
  overlap_m2: number | null;
  reason: string;
}

export interface ExpansionView {
  kind: string;
  id: string;
  name: string;
  counties: CountyMatchView[];
  left_out: CountyMatchView[];
  method: string;
  outline: GeoJSON | null;
}

export interface CountyFacts {
  geoid: string;
  name: string;
  usps: string;
  state: string;
  land_area_m2: number;
  population: number | null;
}

export interface FactsView {
  counties: CountyFacts[];
  default_name: string;
  population: number | null;
  population_year: number | null;
  land_area_m2: number;
  land_area_year: number;
}

export interface PlannedFile {
  step_id: string;
  what: string;
  url: string;
  cache_path: string;
  reason: string | null;
  size_bytes: number | null;
  size_note: string | null;
  is_listing: boolean;
  /** A national file read by range requests; not counted in the total. */
  range_read: boolean;
}

export interface StepReport {
  id: string;
  title: string;
  state: "ready" | "to_download" | "failed" | "cancelled" | "not_run";
  missing: PlannedFile[];
  error: string | null;
  /** Something to tell the planner about this source's list. */
  note: string | null;
  /** Set when more files follow that cannot be listed yet; says what follows. */
  not_sized: string | null;
}

export interface Notice {
  dataset_id: string;
  severity: "info" | "warning";
  message: string;
}

export interface DownloadError {
  id: string;
  title: string;
  error: string | null;
  when_utc: string;
}

export interface ReportView {
  kind: string;
  region: RegionView;
  offline: boolean;
  created_utc: string;
  /** False when the check was stopped before every source was checked. */
  complete: boolean;
  steps: StepReport[];
  records: SourceRecord[];
  notices: Notice[];
  to_download: PlannedFile[];
  /** Sum of the sizes servers reported, leaving out range-read files. */
  known_bytes: number;
  /** Files a server was asked about and gave no size for. */
  unknown_sizes: number;
  range_read_files: number;
  /** Files whose size could not be asked because the request failed. */
  size_probe_failures: number;
  size_probe_error: string | null;
  /** Titles of sources that need more files than are listed. */
  not_sized_steps: string[];
  /** Why each source failed in the last download, for sources still incomplete. */
  download_errors: DownloadError[];
}

/** A download that did not finish. `region` is null when the record cannot be read. */
export interface Interrupted {
  region: RegionView | null;
  started_utc: string | null;
}

export interface ZonePreview {
  zones: number;
  year: number;
  base_bytes: number | null;
}

export interface DataStatus {
  job: JobView | null;
  report: ReportView | null;
  region: RegionView | null;
  zone_preview: ZonePreview | null;
  offline: boolean;
  interrupted: Interrupted | null;
  cache_dir: string;
  nces: { accepted: boolean; agreement: string };
}

/** An early boundary request interrupts a check. Its partial list should
 * only appear if the planner is idle and can start a new check. */
export function visibleDataReport(s: DataStatus): ReportView | null {
  const r = s.report;
  if (!r || !sameRegion(r.region, s.region) || r.offline !== s.offline) return null;
  if (!r.complete && s.job?.state === "running") return null;
  return r;
}

/** Only the current online check may be interrupted for an early count. */
export function earlyBoundaryCheck(s: DataStatus): boolean {
  const job = s.job;
  return !s.offline && !s.zone_preview && job?.kind === "plan" && job.state === "running"
    && sameRegion(job.region, s.region)
    && job.steps.some(step => step.id === "tiger-bg" && step.state === "to_download");
}

/** Wait for that exact check to release the cache. The download command
 * verifies the study area again in case another window changed it. */
export async function prioritizeBoundaries(s: DataStatus): Promise<void> {
  if (!earlyBoundaryCheck(s) || !s.job) throw new Error("Review the current data check and try again.");
  const request = { check_id: s.job.id, region: s.region };
  await call("data_prioritize_zones", request);
  for (;;) {
    const { job } = await call<{ job: JobView | null }>("job_status");
    if (job?.id !== request.check_id || job.kind !== "plan" || !sameRegion(job.region, s.region)) {
      throw new Error("Another task started. Review the current study area and try again.");
    }
    if (job.state === "failed") throw new Error(job.error || job.message);
    if (job.state !== "running") break;
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  await call("data_fetch_zones", request);
}

// A loose GeoJSON type: the front end only passes it to MapLibre.
export type GeoJSON = { type: "FeatureCollection"; features: unknown[] };

// ---------------------------------------------------------------- runs

/** One of the nine stages, with what it does and how long it has taken in test runs. */
export interface StageInfo {
  id: string;
  title: string;
  does: string;
  typical: string;
}

export interface StageProgress {
  id: string;
  title: string;
  /** `kept`: finished by an earlier attempt of the same run and read back. */
  state: "waiting" | "running" | "done" | "kept" | "failed" | "stopped";
  seconds: number | null;
  /** The latest progress message inside the stage, as the run wrote it. */
  message: string | null;
  done: number;
  total: number;
}

export interface AssignmentView {
  period: string;
  vehicle_trips: number;
  iterations: number;
  final_relative_gap: number | null;
  converged: boolean;
}

export interface IterationView {
  iteration: number;
  sample_share: number;
  households_simulated: number;
  volume_change_percent: number | null;
  volume_change_from_zero?: boolean;
  skim_change_percent: number | null;
  assignment?: AssignmentView[] | null;
  converged: boolean;
  /** In a run that adjusts its constants: which constants the iteration ran with. */
  phase?: "borrowed constants" | "adjusted constants" | null;
}

export interface RunFailure {
  kind: "usage" | "data" | "stage" | "cancelled" | "file" | "internal";
  stage: string | null;
  /** The run's own error text. */
  message: string;
  missing: string[];
  missing_count: number;
  /** What to do next: whether trying again will help. */
  advice: string;
  see_data_screen: boolean;
}

export interface RunProgress {
  id: string;
  dir: string;
  region: RegionView;
  seed: number;
  /** The planner asked for the constants to be adjusted to local data. */
  adjust_constants: boolean;
  /** The planner turned on telecommute frequency. */
  telecommute: boolean;
  /** The planner turned on MTC's volume-delay curves. */
  mtc_volume_delay: boolean;
  /** The planner turned on explicit error terms. */
  explicit_error_terms: boolean;
  /** The planner turned on household vehicles. */
  vehicles: boolean;
  school_escorting: boolean;
  single_worker: boolean;
  resumed: boolean;
  state: "running" | "done" | "failed" | "cancelled";
  started_utc: string;
  /** Seconds this attempt has run. */
  seconds: number;
  /** Seconds earlier attempts of the same run took. */
  earlier_seconds: number;
  stages: StageProgress[];
  current: string | null;
  iterations: IterationView[];
  max_iterations: number;
  converge_percent: number;
  downloads: Record<string, Download>;
  notices: number;
  warning_count: number;
  warnings: { stage: string; message: string }[];
  failure: RunFailure | null;
  results_sha256: string | null;
}

export interface RunStatus {
  /** The running or last task of any kind; a run has kind `run`. */
  job: JobView | null;
  /** The run started or resumed since the app opened. */
  run: RunProgress | null;
  region: RegionView | null;
  zone_preview: ZonePreview | null;
  offline: boolean;
  include_private_schools: boolean;
  pack_found: boolean;
  pack_dir: string | null;
  runs_dir: string;
  cache_dir: string;
  default_seed: number;
  max_seed: number;
  stages: StageInfo[];
  times_source: string;
  model_status: string;
  /** The label of a run that adjusts its constants, with its sources left as a placeholder. */
  adjusted_status_example: string;
  /** The run options the screen offers, each off unless the planner turns it on. */
  run_options: RunOptionText[];
}

/** A run option: the key `run_start` takes, the checkbox label, a short label for lists, and the planner's text. */
export interface RunOptionText {
  id: "telecommute" | "mtc_volume_delay" | "explicit_error_terms" | "vehicles" | "school_escorting";
  label: string;
  short: string;
  text: string;
}

/** An option a run used, from its run.json. */
export interface RunOptionUsed {
  id: RunOptionText["id"];
  label: string;
  text: string;
}

export interface RunEntry {
  /** Set for a run the app started; null for a folder opened from elsewhere. */
  id: string | null;
  dir: string;
  source: "app" | "opened";
  region_name?: string;
  counties?: string[];
  seed?: number;
  /** `interrupted`: the app closed while the run was going. `missing`: the folder is gone. */
  state: "running" | "finished" | "cancelled" | "failed" | "interrupted" | "missing";
  finished: boolean;
  stages_done?: number;
  stage_count?: number;
  next_stage?: string | null;
  created_utc?: string | null;
  ended_utc?: string | null;
  seconds?: number | null;
  failure?: RunFailure | null;
  /** Execution preference stored with a run this app started. */
  single_worker?: boolean;
  can_resume: boolean;
  resume_note?: string | null;
  /** The run adjusted its constants to local data (its run.json has `constant_adjustment`). */
  constants_adjusted?: boolean;
  /** The run options this run used; empty when every option was off. */
  options?: RunOptionUsed[];
}

// ---------------------------------------------------------------- results

export interface RunNotice {
  stage: string;
  topic: string;
  severity: "info" | "warning";
  message: string;
  source?: string;
}

export interface ProvenanceRecord {
  dataset_id: string;
  title: string;
  publisher: string;
  vintage: string;
  vintage_method: string;
  size_bytes: number;
  license: string;
  attribution: string;
  source_url: string;
  retrieved_utc: string;
  sha256?: string;
  cache_path?: string;
  notes?: string[];
}

export interface CheckCell {
  number?: number;
  text?: string;
  missing?: string;
}

export interface CheckTable {
  key: string;
  title: string;
  columns: { key: string; label: string; unit: string }[];
  rows: { key: string; label: string; cells: CheckCell[] }[];
}

export interface Guideline {
  measure: string;
  applies_to: string;
  /** The range as printed, in words. */
  range: string;
  upper: number | null;
  lower: number | null;
  citation: { document: string; publisher: string; year: number; location: string; url: string };
}

export interface Comparison {
  key: string;
  title: string;
  model_label: string;
  summary: string[];
  tables: CheckTable[];
  notes: string[];
  sources: { dataset: string; publisher: string; vintage: string; detail: string }[];
  guidelines: Guideline[];
  /** Set when the run adjusted its constants to match this comparison: what was matched. */
  target?: string | null;
}

export interface RealityCheck {
  computed: boolean;
  /** Set when the file is there but cannot be read. */
  problem: string | null;
  model_label?: string;
  comparisons?: Comparison[];
  not_run?: { key: string; title: string; reason: string }[];
  unobserved?: { key: string; topic: string; gap: string; model_does: string; planner_can: string }[];
  /** Present when the run adjusted its constants to local data. */
  adjustment?: { summary: string[]; targets: string[]; checks: string[]; unconfirmed_targets?: string[] } | null;
}

export interface IterationSummary extends IterationView {
  iterations_averaged: number;
  persons_simulated: number;
}

export interface FitRow {
  group: "vehicles_available" | "commute_mode" | "commute_distance";
  key: string;
  target: number | null;
  model: number | null;
  difference: number | null;
  state: "within" | "outside" | "unavailable";
  reason: string | null;
  zero_model: boolean;
}

export interface StageFit {
  rows: FitRow[];
  within: number;
  outside: number;
  unavailable: number;
  all_within: boolean;
}

/** `summary.json` of a run folder: the parts the results screen reads. */
export interface RunSummary {
  model_status: string;
  region: { name: string; counties: string[]; zones: number };
  seed: number;
  population: { households: number; persons: number; group_quarters_units: number; employed_persons: number; acs_year: number };
  lodes?: {
    employment_job_type: string;
    employment_states: string[];
    commute_job_type: string | null;
    commute_study_states: { lodes_year: string; states: string[] } | null;
  };
  totals: Record<string, number | unknown>;
  mode_shares: {
    person_trips: Record<string, number>;
    person_tours: Record<string, number>;
    person_trips_by_mode: Record<string, number>;
  };
  trips_by_purpose: Record<string, number>;
  convergence: {
    converged: boolean;
    tested: boolean;
    feedback_stable?: boolean;
    assignment_converged?: boolean;
    assignment_gap_targets?: Record<string, number>;
    threshold_percent: number;
    measure: string;
    full_population_iterations_averaged_in_link_volumes: number;
    iterations: IterationSummary[];
  };
  location_fit?: { measure?: string; last_iteration?: { step: string; text: string }[] };
  roads: {
    highest_daily_volume: { link_id: number; name: string; route: string; class: string; daily_volume: number; max_volume_to_capacity: number }[];
    capacity_hours_by_period?: Record<string, number>;
    volume_to_capacity_by_period: { period: string; highest: number; share_of_lane_miles_over_1_inside_region: number }[];
  };
  changes_to_donor_model: string[];
  not_modeled: string[];
  program?: { name: string; version: string };
  /** Transit loads of the final iteration. Absent in run folders written before transit assignment. */
  transit?: {
    about?: string;
    limits?: string;
    files?: string;
    linked_trips: number;
    boardings: number;
    boardings_per_linked_trip: number;
    drive_access_trips?: number;
    not_loaded?: number;
    trip_accounting?: {
      method: string;
      original_linked_trip_weight: number;
      retained_linked_trip_weight: number;
      removed_work_weight: number;
      removed_atwork_weight: number;
    } | null;
    busiest_routes?: { agency: string; route: string; class: string; boardings: number }[];
  };
  park_ride?: {
    method: string;
    file: string;
    assigned_miles_inside_region: number;
    last_iteration: {
      requested_vehicle_legs: number;
      routed_vehicle_legs: number;
      intrazonal_vehicle_legs: number;
      unrouted_vehicle_legs: number;
      free_flow_skim_miles: number;
    };
  };
  /** Vehicle trips crossing the region's edge, and trucks. Absent in older run folders. */
  external_and_trucks?: {
    about?: string;
    files?: string;
    by_component?: { component: string; daily_vehicle_trips: number }[];
    by_class?: { class: string; daily_vehicle_trips: number }[];
    stations?: number;
    stations_with_hpms_count?: number;
    station_daily_volume?: number;
    through_vehicle_trips?: number;
    nonwork_crossing_vehicle_trips?: number;
    truck_trips_crossing_edge?: number;
    commuting?: {
      basis?: {
        job_type: string;
        study_year: number;
        outbound_read: boolean;
        earlier_states: { usps: string; year: number; jobs_from_region: number }[];
        missing_states: string[];
      };
      resident_jobs_inside: number;
      resident_jobs_outside: number;
      jobs_held_by_nonresidents: number;
      outside_counties?: {
        gazetteer_year: number | null;
        rows: {
          geoid: string;
          name: string | null;
          resident_jobs_there: number | null;
          workplace_year: number | null;
          local_jobs_held_by_their_residents: number;
        }[];
      } | null;
      jobs_without_zone: number;
      estimated_residents_working_outside: number;
      unrouted_residents: number;
      unrouted_nonresidents: number;
      unrouted_vehicle_trips: number;
      vehicle_trips_per_worker: number;
      factors: {
        acs_source: string;
        share_working_on_a_weekday: number;
        work_from_home_share: number;
        auto_share: number;
        occupancy: number;
      };
    };
    commute_vehicle_trips?: { residents_working_outside: number; nonresidents_working_inside: number };
    crossing_audit?: {
      method: string;
      terminal_routing?: boolean;
      stations_without_zone_access?: string[];
      stations_serving_part_of_region?: number;
      iterations_averaged: number;
      totals: {
        stations: number;
        directionally_connected: number;
        daily_volume_used: number;
        final_trip_ends: number;
        mean_trip_ends: number;
        assigned_crossings: number;
        assigned_minus_demand: number;
        sum_absolute_differences: number;
        gated_stations_below_demand: number[];
      };
      corridor_gates: {
        station_id: number;
        daily_volume_used: number;
        mean_trip_ends: number;
        assigned_crossings: number;
        assigned_minus_demand: number;
      }[];
      ramp_totals?: { station_ids: number[]; assigned_vehicles: number; assigned_minus_aadt: number }[];
      station_file: string;
      ramp_file: string;
    };
    corridor_method?: string;
    freeway_corridors?: {
      road: string;
      station_ids: number[];
      layer: { state_fips: string; year: number };
      gate_aadt: number[];
      ramps: { link_id: number; entering: boolean; route_id: string; aadt: number }[];
      ramp_aadt: number;
      conditional_minimum: number;
      feasible_maximum: number;
      initial_targets: number[];
      applied: boolean;
      reason: string;
      vehicles: number[];
    }[];
    corridors_skipped?: string[];
    through_over_count?: number;
    commute_over_count?: number;
    unplaced?: { nonwork: number; trucks_external: number; trucks_internal: number };
    resident_vehicle_trips_removed_from_work_tours?: number;
    resident_vehicle_trips_removed_from_nonwork_tours?: { asked?: number; removed: number };
  };
  /** Workers at home on the model day against the ACS share. Absent in older run folders. */
  work_from_home?: {
    about?: string;
    limits?: string;
    model?: { workers: number; workers_at_home: number; share: number; passes: number; target_reached: boolean };
    target?: { share: number; margin_of_error_90: number; source: string; workers_at_home: number; workers: number } | null;
  };
  /** Present when the run modeled telecommute frequency. */
  telecommute_frequency?: {
    about?: string;
    workers_by_frequency?: { telecommute_frequency: string; workers: number; with_a_work_tour_on_the_modeled_day: number; share_with_a_work_tour: number }[];
  };
  /** Present when the run modeled school drop-offs and pickups. */
  school_escorting?: {
    what_it_means: string;
    measure: string;
    correction: string;
    counts: {
      students: number;
      households: number;
      drop_offs: number;
      pickups: number;
      students_to_school: number;
      students_from_school: number;
      dedicated: number;
      on_another_tour: number;
    };
  };
  /** Present when the run modeled household vehicles. */
  vehicles?: {
    about?: string;
    what_it_means?: string;
    households: number;
    vehicles: number;
    vehicles_per_household: number;
    mean_age_years: number;
    by_fuel_type?: { fuel_type: string; label: string; vehicles: number; share: number; per_household: number; mean_age_years: number }[];
    by_body_type?: { body_type: string; vehicles: number; share: number; per_household: number }[];
    by_body_and_fuel_type?: { body_type: string; fuel_type: string; vehicles: number }[];
    vehicle_miles_by_fuel?: {
      measure?: string;
      total: number;
      rows: { fuel: string; label: string; vehicle_miles: number; share: number; vehicle_trips: number }[];
    };
    regional_constants?: {
      cbsa: string;
      cbsa_source: string;
      msa_pop: number;
      msa_pop_source: string;
      chargers_per_cap: number;
      chargers_per_cap_source: string;
    };
    batches?: string;
  };
  /** Present when the run adjusted its constants to local data. */
  constant_adjustment?: {
    fit?: { before: StageFit; fixed_skim: StageFit; final_loop: StageFit } | null;
    demand_runs?: number;
    settings?: { share_tolerance_points?: number; distance_tolerance_percent?: number };
    not_adjusted?: string[];
    sources?: string[];
    after_final_loop?: {
      auto?: { key: string; model: number; target: number }[];
      mode?: { key: string; model: number; target: number }[];
      distance?: { model: number; target: number };
    };
    constants?: { name: string; file: string; borrowed: number; adjusted: number; target: string; unit: string; change_in_minutes_of_in_vehicle_time?: number | null }[];
    files?: string;
  };
}

export interface PackFacts {
  name: string;
  title: string;
  status: string;
  coefficients_origin: string;
  estimation_survey: string;
  region: string;
  dollar_year: number;
  known_limits: string[];
  notes: string[];
  source: { repository: string; tag: string; commit: string; path: string };
  license: { spdx: string; holder: string };
  /** Whether the run used the same pack files as this app carries; null when unknown. */
  same_as_run: boolean | null;
  /** The saved run included these facts, even if the installed pack has changed. */
  recorded_with_run: boolean;
}

/** Each through trip uses two boundary stations. These are station ends. */
export interface ThroughPairing {
  target_ends: number;
  paired_ends: number;
  stations: {
    id: number;
    road: string;
    side: string;
    class: string;
    daily_volume: number;
    target: number;
    paired: number;
  }[];
}

export interface RunResults {
  dir: string;
  integrity: { verified: true; files: number; results_sha256: string } | { verified: false; problem: string };
  model_status: string;
  /** The run options this run used; empty when every option was off. */
  options: RunOptionUsed[];
  run: {
    seed: number;
    counties: string[];
    version: string;
    build: string;
    run_key?: string;
    feedback?: Record<string, unknown>;
    constant_adjustment?: Record<string, unknown>;
    run_options?: Record<string, unknown>;
    include_private_schools: boolean;
    model_pack: { name: string; sha256_of_files: string };
    data?: { openstreetmap?: { title: string; edits_up_to: string; neighbors?: { edits_up_to: string }[] } };
  };
  finished_utc: string | null;
  summary: RunSummary;
  transit_share: number | null;
  through_pairing: ThroughPairing | null;
  notices: { count: number; warnings: number; needing_verification: number; notices: RunNotice[] };
  provenance: { about: string; records: ProvenanceRecord[]; notices: Notice[] };
  timings: { stages: { stage: string; seconds: number; resumed: boolean }[] } | null;
  reality_check: RealityCheck;
  zones: { file: string; columns: string[]; rows: string[][] };
  pack: PackFacts | null;
}

export interface LayerFile {
  file: string;
  geojson: GeoJSON & { attribution?: string; license?: string; unrounded_traffic?: boolean };
}

export function sameRegion(a: RegionView | null | undefined, b: RegionView | null | undefined): boolean {
  if (!a || !b) return false;
  return a.name === b.name && a.counties.length === b.counties.length && a.counties.every((c, i) => c === b.counties[i]);
}
