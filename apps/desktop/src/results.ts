// The saved study supplies all model values on the results screen.
// A planner can add observations for a separate, local comparison.
// The model status label stays visible across all eight views.

import { call, type ProvenanceRecord, type RunEntry, type RunNotice, type RunResults, type RunSummary } from "./api";
import { barChart, convergenceChart } from "./charts";
import { byId, bytes, count, day, duration, el, fill, fixed, headRow, percent, plural, scrollTable, sharingNotice, termsSummary, utcMinute, vintage } from "./dom";
import { assignmentLabel, checkedFiles, convergenceMessage, dailyRoadDemand, feedbackChange, inputVintages, metTarget, modelStatus, rampDifference, requireIterations, residentBasis, samplePercent, verifiedConvergence } from "./diagnostics";
import { ROAD_PERIODS, roadRatio, routeLabel } from "./map-labels";
import { renderLedger, type Ledger } from "./ledger";
import { renderCheckPanel, type InspectRoad } from "./results-check";
import { renderCountsPanel } from "./results-counts";
import { boundaryExposure, fitLine, throughShortfall } from "./evidence";
import { comparisonPanel } from "./results-compare";
import { pairsPanel } from "./results-pairs";
import { mapsPanelShown, releaseMapsPanel, renderMapsPanel, showCountMap, showRouteExample } from "./results-maps";

const STORAGE_KEY = "tm-results-dir";

interface View {
  id: string;
  title: string;
  render: (panel: HTMLElement, r: RunResults) => void | Promise<void>;
  shown?: (panel: HTMLElement) => void;
}

let wanted: string | null = null;
let request = 0;
let loaded: RunResults | null = null;
let active = "maps";
const drawn = new Map<string, Promise<void>>();
let ledger: Ledger | null = null;
let appVersion = "";

const MODE_LABEL: Record<string, string> = {
  drive_alone: "Drive alone",
  shared_ride: "Shared ride",
  walk: "Walk",
  bike: "Bicycle",
  transit: "Transit",
  ride_hail: "Taxi and ride-hail",
};

const PURPOSE_LABEL: Record<string, string> = {
  home: "Home",
  work: "Work",
  school: "School",
  univ: "College",
  shopping: "Shopping",
  escort: "Escorting someone",
  othmaint: "Other errands",
  othdiscr: "Other leisure",
  eatout: "Eating out",
  social: "Social visit",
  atwork: "Trips made from work",
};

const STAGE_TITLE: Record<string, string> = {
  "fetch-data": "Fetch public data",
  "build-zones": "Build zones",
  "synthesize-population": "Synthesize households and persons",
  "build-land-use": "Build the land-use table",
  "build-networks": "Build networks",
  "connect-zones": "Connect zones to the networks",
  "build-skims": "Build skims",
  "feedback-loop": "Feedback loop",
  "write-outputs": "Write the run folder",
};

/** Called by the about page once the app's facts are known. */
export function setAppInfo(l: Ledger, version: string): void {
  ledger = l;
  appVersion = version;
}

/** Chooses the run the results screen shows next. */
export function openResults(dir: string): void {
  if (wanted !== dir) active = "maps";
  wanted = dir;
  try {
    sessionStorage.setItem(STORAGE_KEY, dir);
  } catch {
    // Storage is blocked: the choice still holds until a reload.
  }
}

function heading(text: string): HTMLElement {
  return el("h2", { text, attrs: { tabindex: "-1" } });
}

function numberOf(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

// ---------------------------------------------------------------- overview

function renderOverview(panel: HTMLElement, r: RunResults): void {
  const s = r.summary;
  const t = s.totals;
  const rows: [string, string][] = [];
  const resident = residentBasis(s);
  const add = (label: string, key: string, decimals: number, scale = 1): void => {
    const v = numberOf(t[key]);
    if (v !== null) rows.push([label, fixed(v * scale, decimals)]);
  };
  add("Households simulated", "households_simulated", 0);
  if (s.population?.group_quarters_units) rows.push(["Of those, group quarters residents counted as one-person households", count(s.population.group_quarters_units)]);
  add("Persons simulated", "persons_simulated", 0);
  add("Workers", "workers", 0);
  add("Students", "students", 0);
  add("Jobs in the region (LODES)", "jobs_in_region_lodes", 0);
  add("Person trips per day", "person_trips", 0);
  add("Person tours per day", "person_tours", 0);
  add("Trips per person per day", "trips_per_person", 2);
  add("Tours per person per day", "tours_per_person", 2);
  add("Average trip length, miles", "average_trip_miles", 2);
  add("Vehicles per household", "vehicles_per_household", 2);
  add("Resident vehicle trips before boundary adjustments", "vehicle_trips_daily", 0);
  const dailyDemand = dailyRoadDemand(s);
  if (dailyDemand !== null) rows.push(["Vehicle trips in the last road assignment, all traffic", fixed(dailyDemand, 0)]);
  add("Of those, trips within one zone that place no traffic on roads", "road_demand_intrazonal_vehicle_trips", 0);
  if (numberOf(t["vehicle_miles_per_person_inside_region_all_traffic"]) !== null) {
    add("Vehicle miles per day on roads inside the region, all traffic", "vehicle_miles_daily_assigned_inside_region", 0);
    add(`Vehicle miles inside the region, ${resident}`, "vehicle_miles_daily_assigned_inside_region_residents", 0);
    add("Vehicle miles per person per day on roads inside the region, all traffic", "vehicle_miles_per_person_inside_region_all_traffic", 2);
    add(`Daily vehicle miles per person inside the region, ${resident}`, "vehicle_miles_per_person_inside_region_residents", 2);
    add("Vehicle miles per day on every road of the network, inside and outside the region, all traffic", "vehicle_miles_daily_assigned_all_links", 0);
  } else {
    // Run folders written before the vehicle miles were split by who travels.
    add("Vehicle miles per day assigned to roads inside the region", "vehicle_miles_daily_assigned_inside_region", 0);
    add("Vehicle miles per person per day, inside the region", "vehicle_miles_per_person_inside_region", 2);
  }
  add("Resident vehicle miles from trip distances before boundary adjustments", "vehicle_miles_daily_from_trips", 0);
  add("Resident car trips within one zone before boundary adjustments, percent", "share_of_vehicle_trips_intrazonal", 1, 100);
  add("Taxi and ride-hail person trips, not assigned to roads", "ride_hail_person_trips_not_assigned", 0);
  const caption = `Totals for ${s.region.name}, one model day`;
  const table = el("table", { class: "facts" });
  table.append(el("caption", { text: caption }), headRow(["Measure", "#Value"]));
  table.append(el("tbody", {}, ...rows.map(([label, value]) => el("tr", {}, el("th", { text: label, attrs: { scope: "row" } }), el("td", { class: "num", text: value })))));

  const c = s.convergence;
  const settled = convergenceMessage(c);
  const fit = s.constant_adjustment?.fit?.final_loop;
  const unpaired = throughShortfall(r.through_pairing);
  const diagnostics = el("button", { text: "Review targets and boundary flows", attrs: { type: "button" } });
  diagnostics.addEventListener("click", () => activate("check", true));
  const local = el("button", { text: "Compare local road counts", attrs: { type: "button" } });
  local.addEventListener("click", () => activate("counts", true));

  // timings.json holds the attempt that finished the run. A stage kept from
  // an earlier attempt took its time then, and that time is not in the file.
  const stages = r.timings?.stages ?? [];
  const keptStages = stages.filter((st) => st.resumed).length;
  const taken = r.timings ? stages.filter((st) => !st.resumed).reduce((a, b) => a + b.seconds, 0) : null;
  const takenText =
    taken === null
      ? "not recorded"
      : keptStages === 0
        ? duration(taken)
        : `${duration(taken)} in the attempt that finished the run. ${plural(keptStages, "stage was", "stages were")} kept from an earlier attempt, whose time timings.json does not hold`;
  const facts: [string, string][] = [
    ["Region", `${s.region.name} (${plural(s.region.counties.length, "county", "counties")}: ${s.region.counties.join(", ")}), ${plural(s.region.zones, "zone", "zones")}`],
    ["Seed", String(r.run.seed)],
    ["Model finished", utcMinute(r.finished_utc)],
    ["Time taken", takenText],
    ["Program", `${s.program?.name ?? "travel-model"} ${r.run.version}, build ${r.run.build}`],
    ["Model pack", `${r.run.model_pack.name}, files SHA-256 ${r.run.model_pack.sha256_of_files}`],
    ["Private schools", r.run.include_private_schools ? "included (NCES Private School Survey)" : "left out"],
  ];
  facts.push(...inputVintages(r));
  facts.push(["Run folder", r.dir]);
  const dl = el("dl", { class: "facts-list" });
  for (const [k, v] of facts) dl.append(el("dt", { text: k }), el("dd", { text: v }));

  const stageRows = stages.map((st) =>
    el("tr", {}, el("th", { text: STAGE_TITLE[st.stage] ?? st.stage, attrs: { scope: "row" } }), el("td", { class: "num", text: st.resumed ? "not recorded" : duration(st.seconds) }), el("td", { text: st.resumed ? "kept from an earlier attempt" : "" })),
  );
  const stageTable = el("table", { class: "facts" });
  stageTable.append(el("caption", { text: "Time by stage" }), headRow(["Stage", "#Time", "Note"]), el("tbody", {}, ...stageRows));

  fill(
    panel,
    heading("One modeled weekday"),
    el("p", { class: verifiedConvergence(c) ? "hint" : "notice", text: settled }),
    fit ? el("p", {}, el("strong", { text: "Adjustment after feedback. " }), fitLine(fit) + ". These targets guided adjustment. Use separate observations to evaluate accuracy.") : null,
    unpaired === null ? null : el("p", { class: "notice", text: `The model could not pair ${fixed(unpaired, 1)} of the daily crossings it initially allocated to through traffic. Review the station table in Reality check before interpreting local travel.` }),
    el("div", { class: "actions" }, diagnostics, r.integrity.verified ? local : null),
    r.integrity.verified ? comparisonPanel(r) : null,
    r.integrity.verified ? pairsPanel(r) : null,
    el("p", { class: "hint", text: "The model first assigns residents activity locations inside the region. Person trips, mode shares and trip distances describe those choices. Road volumes and transit boardings reflect later adjustments for work outside the region." }),
    scrollTable(table, caption),
    el("p", {
      class: "hint",
      text: "All traffic includes residents, visitors, through travel and commercial vehicles on roads inside the region. Per-person figures divide by the simulated population. Assigned miles omit travel within a single zone and the links between zones and the road network.",
    }),
    ...travelSections(s),
    el("h3", { text: "Saved files" }),
    r.integrity.verified
      ? el("p", { class: "file-check" }, `${plural(r.integrity.files, "file", "files")} matched the saved checksums when opened. `,
        el("span", { class: "hint block url" }, "Results SHA-256 ", el("code", { text: r.integrity.results_sha256 })))
      : el("p", { class: "file-check notice" }, el("strong", { text: "Check the original run before using these results. " }),
          r.integrity.problem, " Restore a complete copy or start a new run."),
    el("h3", { text: "This run" }),
    dl,
    stageRows.length > 0 ? scrollTable(stageTable, "Time by stage") : null,
    el("h3", { text: "What the run folder holds" }),
    el(
      "ul",
      {},
      el("li", { text: "summary.json: the totals, mode shares, convergence, and lists this screen shows." }),
      el("li", { text: "results/: households, persons, tours, and trips as CSV tables; link_volumes.csv and link_volumes.geojson; zone_summary.csv." }),
      el("li", { text: "inputs/: the zones, land use, synthetic population, and networks the run built." }),
      el("li", { text: "notices.json, provenance.json, run.json, timings.json and manifest.json with checksums for the model files." }),
      el("li", { text: "exports/ holds saved maps and separate comparison reports. A local report includes the observations you supplied." }),
    ),
    el("p", { class: "hint", text: `Every table in the run folder carries a model_status column or field with this text: ${r.model_status}.` }),
  );
}

/** A text from the run that may hold a `[VERIFY: ...]` mark, shown as the notices show one. */
function runText(text: string | undefined): HTMLElement | null {
  if (!text) return null;
  return el("p", { class: "hint" }, text.includes("[VERIFY") ? el("strong", { text: "Holds a fact not verified yet. " }) : null, text);
}

/** A table of labeled values; a heading that starts with `#` marks a number column. */
function valueTable(caption: string, head: string[], rows: (string | HTMLElement)[][], foot?: (string | HTMLElement)[]): HTMLElement {
  const cell = (v: string | HTMLElement, i: number): HTMLElement => (i === 0 ? el("th", { attrs: { scope: "row" } }, v) : el("td", { class: head[i]?.startsWith("#") ? "num" : undefined }, v));
  const table = el("table", { class: "facts" });
  table.append(el("caption", { text: caption }), headRow(head), el("tbody", {}, ...rows.map((r) => el("tr", {}, ...r.map(cell)))));
  if (foot) table.append(el("tfoot", {}, el("tr", {}, ...foot.map(cell))));
  return scrollTable(table, caption);
}

const TELECOMMUTE_LABEL: Record<string, string> = {
  No_Telecommute: "Does not telecommute",
  "1_day_week": "1 day a week",
  "2_3_days_week": "2 or 3 days a week",
  "4_days_week": "4 days a week",
};

const BODY_LABEL: Record<string, string> = {
  Car: "Car",
  Van: "Van",
  SUV: "SUV",
  Pickup: "Pickup",
  Motorcycle: "Motorcycle",
};

/** Household vehicles, as summary.json holds them when the run modeled them. */
function vehicleSections(s: RunSummary): (HTMLElement | null)[] {
  const v = s.vehicles;
  if (!v) return [];
  const parts: (HTMLElement | null)[] = [
    el("h3", { text: "Household vehicles (run option)" }),
    el("p", {
      text: `${count(v.vehicles)} vehicles in ${count(v.households)} households (${fixed(v.vehicles_per_household, 2)} per household), ${fixed(v.mean_age_years, 1)} years old on average in the 2017 fleet.`,
    }),
    runText(v.what_it_means),
  ];
  const fuels = v.by_fuel_type ?? [];
  if (fuels.length) {
    parts.push(
      valueTable(
        "Vehicles by fuel type",
        ["Fuel type", "#Vehicles", "#Share, percent", "#Per household", "#Mean age, years"],
        fuels.map((f) => [f.label, count(f.vehicles), percent(f.share), fixed(f.per_household, 3), fixed(f.mean_age_years, 1)]),
      ),
    );
  }
  const cells = v.by_body_and_fuel_type ?? [];
  if (cells.length && fuels.length) {
    const bodies = (v.by_body_type ?? []).map((b) => b.body_type);
    const n = (b: string, f: string): number => cells.find((c) => c.body_type === b && c.fuel_type === f)?.vehicles ?? 0;
    parts.push(
      valueTable(
        "Vehicles by body type and fuel type",
        ["Body type", ...fuels.map((f) => `#${f.label}`), "#All fuels"],
        bodies.map((b) => [BODY_LABEL[b] ?? b, ...fuels.map((f) => count(n(b, f.fuel_type))), count(fuels.reduce((a, f) => a + n(b, f.fuel_type), 0))]),
        ["All body types", ...fuels.map((f) => count(f.vehicles)), count(v.vehicles)],
      ),
    );
  }
  const miles = v.vehicle_miles_by_fuel;
  if (miles?.rows.length) {
    parts.push(
      valueTable(
        "Resident vehicle miles by fuel before boundary adjustments",
        ["Fuel", "#Vehicle miles a day", "#Share, percent", "#Vehicle trips a day"],
        miles.rows.map((r) => [r.label, count(Math.round(r.vehicle_miles)), percent(r.share), count(Math.round(r.vehicle_trips))]),
        ["All", count(Math.round(miles.total)), "100.0", count(Math.round(miles.rows.reduce((a, r) => a + r.vehicle_trips, 0)))],
      ),
      runText(miles.measure),
    );
  }
  const rc = v.regional_constants;
  if (rc) {
    parts.push(
      el("h4", { text: "Regional settings of the vehicle type model" }),
      runText(`CBSA ${rc.cbsa}: ${rc.cbsa_source}`),
      runText(`MSA_POP ${count(rc.msa_pop)}: ${rc.msa_pop_source}`),
      runText(`CHARGERS_PER_CAP ${rc.chargers_per_cap}: ${rc.chargers_per_cap_source}`),
    );
  }
  parts.push(runText(v.batches), runText(v.about));
  return parts;
}

const EDGE_COMPONENT_LABEL: Record<string, string> = {
  commute_residents_to_work: "Residents driving to work outside the region",
  commute_residents_from_work: "Residents driving home from work outside the region",
  commute_nonresidents_to_work: "Nonresidents driving in to work inside the region",
  commute_nonresidents_from_work: "Nonresidents driving home from work inside the region",
  nonwork_crossing_residents: "Residents crossing the boundary for non-work trips",
  nonwork_crossing_nonresidents: "Nonresidents crossing the boundary for non-work trips",
  nonwork_crossing: "Non-work car trips with one end inside the region",
  through_auto: "Through trips, cars",
  through_single_unit: "Through trips, single-unit trucks",
  through_combination: "Through trips, combination trucks",
  external_single_unit: "Single-unit trucks crossing the edge",
  external_combination: "Combination trucks crossing the edge",
  internal_light: "Light commercial vehicles inside the region",
  internal_single_unit: "Single-unit trucks inside the region",
  internal_combination: "Combination trucks inside the region",
};

const VEHICLE_CLASS_LABEL: Record<string, string> = {
  drive_alone: "Residents, driving alone",
  shared_ride_2: "Residents, shared ride with 2",
  shared_ride_3: "Residents, shared ride with 3 or more",
  resident_external_auto: "Residents crossing the boundary",
  resident_park_ride: "Resident cars to and from transit parking",
  external_auto: "Nonresidents and through traffic, cars",
  commercial_light: "Light commercial vehicles",
  truck_single_unit: "Single-unit trucks",
  truck_combination: "Combination trucks",
};

/** Work from home, telecommuting, transit, and travel at the region's edge, as summary.json holds them. */
function travelSections(s: RunSummary): HTMLElement[] {
  const parts: (HTMLElement | null)[] = [];
  const wfh = s.work_from_home;
  if (wfh?.model) {
    const m = wfh.model;
    const tg = wfh.target;
    const target = tg
      ? ` The ACS reports ${count(Math.round(tg.workers_at_home))} of ${count(Math.round(tg.workers))} workers (${percent(tg.share)} percent, plus or minus ${fixed(100 * tg.margin_of_error_90, 1)} points) at home: ${tg.source}. The model aimed at that share over ${plural(m.passes, "pass", "passes")} and ${m.target_reached ? "came" : "did not come"} within its tolerance.`
      : " No ACS share was found for the region, so the model did not aim at one.";
    parts.push(el("h3", { text: "Work from home" }), el("p", { text: `${count(m.workers_at_home)} of ${count(m.workers)} workers (${percent(m.share)} percent) work from home on the model day.${target}` }), runText(wfh.about), runText(wfh.limits));
  }
  const tc = s.telecommute_frequency;
  if (tc?.workers_by_frequency?.length) {
    parts.push(
      el("h3", { text: "Telecommuting (run option)" }),
      valueTable(
        "Workers by days a week they telecommute",
        ["Telecommutes", "#Workers", "#With a work tour on the model day", "#Share with a work tour, percent"],
        tc.workers_by_frequency.map((w) => [TELECOMMUTE_LABEL[w.telecommute_frequency] ?? w.telecommute_frequency, count(w.workers), count(w.with_a_work_tour_on_the_modeled_day), w.workers > 0 ? percent(w.share_with_a_work_tour) : "no workers"]),
      ),
      runText(tc.about),
    );
  }
  parts.push(...vehicleSections(s));
  const escort = s.school_escorting;
  if (escort?.counts) {
    const c = escort.counts;
    parts.push(
      el("h3", { text: "School drop-offs and pickups" }),
      el("p", { text: `Household members accompany ${count(c.students)} students from ${count(c.households)} households on the modeled weekday.` }),
      valueTable(
        "Students and adults traveling together",
        ["Direction", "#Groups", "#Students"],
        [
          ["To school", count(c.drop_offs), count(c.students_to_school)],
          ["From school", count(c.pickups), count(c.students_from_school)],
        ],
      ),
      el("p", { text: `Adults make a separate trip for ${count(c.dedicated)} groups and accompany ${count(c.on_another_tour)} groups as part of another tour.` }),
      runText(escort.measure),
      runText(escort.what_it_means),
      runText(escort.correction),
      el("p", { class: "hint", text: "See results/escort_bundles.csv for each group and its school zones." }),
    );
  }
  const tr = s.transit;
  if (tr) {
    parts.push(el("h3", { text: "Transit" }));
    const routes = tr.busiest_routes ?? [];
    if (tr.linked_trips > 0) {
      const drive = numberOf(tr.drive_access_trips);
      parts.push(
        el("p", {
          text: `${count(Math.round(tr.linked_trips))} linked transit trips a day make ${count(Math.round(tr.boardings))} boardings (${fixed(tr.boardings_per_linked_trip, 2)} boardings per linked trip)${drive !== null ? `. Riders drive to or from transit on ${count(Math.round(drive))} trips` : ""}.`,
        }),
      );
      if (routes.length > 0) {
        parts.push(
          valueTable(
            "Routes with the most boardings",
            ["Route", "Agency", "Class", "#Boardings per day"],
            routes.map((r) => [r.route, r.agency, el("code", { text: r.class }), count(Math.round(r.boardings))]),
          ),
        );
      }
    } else {
      parts.push(el("p", { text: "The model loads no transit trips in this run." }));
    }
    const a = tr.trip_accounting;
    if (a) {
      parts.push(
        valueTable("Transit demand and route coverage", ["Person trips", "#Per weekday"], [
          ["Initial transit choices", fixed(a.original_linked_trip_weight, 1)],
          ["Removed for work outside the region", fixed(a.removed_work_weight, 1)],
          ["Removed for errands from an outside workplace", fixed(a.removed_atwork_weight, 1)],
          ["Remaining transit demand", fixed(a.retained_linked_trip_weight, 1)],
          ["Routed from origin to destination", fixed(tr.linked_trips, 1)],
          ["No usable route", tr.not_loaded == null ? "Unknown" : fixed(tr.not_loaded, 1)],
        ]),
        el("p", { class: "hint", text: "A transfer adds a boarding to the same linked trip. The model removes a share of work travel using the home zone’s outbound commute share. It cannot route transit to outside workplaces. See transit_trip_accounting.csv for the weights." }),
      );
    } else if (s.external_and_trucks) {
      parts.push(el("p", { class: "notice", text: "This run does not document a transit adjustment for commuters who work outside the region. It may count trips to internal workplaces instead." }));
    }
    parts.push(runText(tr.about), runText(tr.limits));
    if (tr.files) parts.push(el("p", { class: "hint", text: `Every route, stop, and transfer is in ${tr.files}.` }));
  } else {
    parts.push(el("h3", { text: "Transit" }), el("p", { class: "hint", text: "This run has no transit assignment. Missing results do not show that the region has no service. Check the transit schedules under Data sources and Notices." }));
  }
  const parking = s.park_ride;
  if (parking?.last_iteration) {
    const legs = parking.last_iteration;
    parts.push(
      el("h3", { text: "Driving to and from transit" }),
      valueTable("Park-and-ride vehicles", ["Measure", "#Per weekday"], [
        ["Car legs requested in the last iteration", fixed(legs.requested_vehicle_legs, 1)],
        ["Routed car legs", fixed(legs.routed_vehicle_legs, 1)],
        ["Of those, within one zone", fixed(legs.intrazonal_vehicle_legs, 1)],
        ["Car legs without a route", fixed(legs.unrouted_vehicle_legs, 1)],
        ["Assigned miles inside the region, averaged across full runs", fixed(parking.assigned_miles_inside_region, 1)],
      ]),
      runText(parking.method),
      el("p", { class: "hint", text: `See results/${parking.file} for the driving direction, parking lot, time period and vehicle weight.` }),
    );
  }
  const ex = s.external_and_trucks;
  if (ex?.by_component?.length) {
    const total = ex.by_component.reduce((a, b) => a + b.daily_vehicle_trips, 0);
    parts.push(
      el("h3", { text: "Travel across the region's edge, and trucks" }),
      valueTable(
        "Boundary and commercial vehicle trips added to road demand",
        ["Vehicle trips", "#Per day"],
        ex.by_component.map((c) => [EDGE_COMPONENT_LABEL[c.component] ?? c.component, count(Math.round(c.daily_vehicle_trips))]),
        ["All of these", count(Math.round(total))],
      ),
    );
    if (ex.by_class?.length) {
      parts.push(
        valueTable(
          "Daily vehicle trips loaded on the roads, by vehicle class",
          ["Vehicle class", "#Vehicle trips per day"],
          ex.by_class.map((c) => [c.class === "external_auto" && !ex.by_class?.some((row) => row.class === "resident_external_auto") ? "All cars crossing the boundary" : VEHICLE_CLASS_LABEL[c.class] ?? c.class, count(Math.round(c.daily_vehicle_trips))]),
        ),
      );
    }
    const facts: string[] = [];
    const boundary = boundaryExposure(ex);
    if (ex.stations !== undefined) {
      const counted = boundary.counted ? `, including ${count(boundary.counted.counted)} with a federal highway count` : "";
      facts.push(`The model uses ${plural(ex.stations, "boundary station", "boundary stations")}${counted}.`);
    }
    if (boundary.stationVolume !== null) {
      facts.push(`The counts and estimates used to size demand total ${fixed(boundary.stationVolume, 0)} crossings per day. A through trip crosses twice.`);
    }
    const work = numberOf(ex.resident_vehicle_trips_removed_from_work_tours);
    const nonwork = numberOf(ex.resident_vehicle_trips_removed_from_nonwork_tours?.removed);
    if (work !== null && nonwork !== null) {
      facts.push(`Before adding the boundary trips, the model removed ${fixed(work, 0)} resident car trips on work tours and ${fixed(nonwork, 0)} car trips on other tours from internal road demand.`);
    }
    const excess = (ex.through_over_count ?? 0) + (ex.commute_over_count ?? 0);
    const unplaced = ex.unplaced ? ex.unplaced.nonwork + ex.unplaced.trucks_internal + ex.unplaced.trucks_external : 0;
    const shortfall = (ex.resident_vehicle_trips_removed_from_nonwork_tours?.asked ?? 0) - (nonwork ?? 0);
    if (excess > 0.01) parts.push(el("p", { class: "notice", text: `At some stations, through and commute traffic exceed the available counts by ${fixed(excess, 1)} crossings per day in total. Review external_stations.csv before interpreting these volumes.` }));
    if (unplaced > 0.01) parts.push(el("p", { class: "notice", text: `The model could not place ${fixed(unplaced, 1)} non-work or truck trips. Road volumes omit these trips.` }));
    if (shortfall > 0.01) parts.push(el("p", { class: "notice", text: `Some home zones had too few eligible car trips. The model removed ${fixed(shortfall, 1)} fewer internal non-work trips than it sought to replace.` }));
    if (facts.length > 0) parts.push(el("p", { text: facts.join(" ") }));
    const commuting = ex.commuting;
    if (commuting?.basis) {
      const { basis, factors } = commuting;
      const counts = ex.commute_vehicle_trips;
      const older = basis.earlier_states.map((s) => `${s.usps} ${s.year} (${plural(s.jobs_from_region, "job", "jobs")})`);
      if (!basis.outbound_read) parts.push(el("p", { class: "notice", text: "The model could not read job flows to other states. Estimated boundary demand omits these commutes." }));
      if (basis.missing_states.length) parts.push(el("p", { class: "notice", text: `Estimated boundary demand omits jobs in ${basis.missing_states.join(", ")} because no file was available for those places.` }));
      if (commuting.unrouted_residents + commuting.unrouted_nonresidents > 0) {
        parts.push(el("p", { class: "notice", text: `No round trip through a station was available for ${fixed(commuting.unrouted_residents, 1)} residents and ${fixed(commuting.unrouted_nonresidents, 1)} nonresidents. The model removed the outside-work share from internal travel. Road volumes omit an estimated ${fixed(commuting.unrouted_vehicle_trips, 1)} vehicle trips per day.` }));
      }
      parts.push(el("details", {},
        el("summary", { text: "How the model estimates boundary commutes" }),
        el("p", { text: `For each home zone, the model estimates the share of resident workers with jobs outside the region from ${basis.study_year} Census LODES primary-job flows (${basis.job_type}). It applies that share to the zone's modeled workers. For inbound commutes, it uses the job counts directly.` }),
        older.length ? el("p", { text: `Older files supplement the travel estimate for ${older.join(", ")}. The comparison with ${basis.study_year} residence totals excludes these jobs.` }) : null,
        valueTable("Jobs with a modeled zone", ["Home and workplace", "#Jobs"], [
          ["Residents working inside", count(commuting.resident_jobs_inside)],
          ["Residents working outside", count(commuting.resident_jobs_outside)],
          ["Nonresidents working inside", count(commuting.jobs_held_by_nonresidents)],
        ]),
        commuting.jobs_without_zone > 0 ? el("p", { class: "notice", text: `The model could not place ${plural(commuting.jobs_without_zone, "job", "jobs")} in a zone.` }) : null,
        el("p", { text: `The model estimates ${fixed(commuting.estimated_residents_working_outside, 1)} residents work outside. Each worker contributes ${fixed(commuting.vehicle_trips_per_worker, 3)} vehicle trips per weekday after accounting for workdays, working from home, travel mode and car occupancy.` }),
        counts ? valueTable("Commute trips through stations, including returns", ["Workers", "#Vehicle trips per day"], [
          ["Residents working outside", fixed(counts.residents_working_outside, 1)],
          ["Nonresidents working inside", fixed(counts.nonresidents_working_inside, 1)],
        ]) : null,
        el("p", { class: "hint", text: `The model assumes ${percent(factors.share_working_on_a_weekday)} of workers work on a weekday, ${percent(factors.work_from_home_share)} work from home and ${percent(factors.auto_share)} of travelers commute by car, truck or van, with ${fixed(factors.occupancy, 2)} people per vehicle. Source for mode and work from home shares is ${factors.acs_source}.` }),
      ));
    }
    const audit = ex.crossing_audit;
    if (audit?.totals && audit.totals.stations > 0) {
      const a = audit.totals;
      const dropped = audit.stations_without_zone_access ?? [];
      const partial = audit.stations_serving_part_of_region ?? 0;
      const directions = a.directionally_connected === a.stations
        ? "Each trip must cross the road at its assigned station in the correct direction."
        : `Trips at ${count(a.directionally_connected)} of ${count(a.stations)} stations must use the station’s road in the correct direction. Trips at the other stations can use nearby crossings.`;
      parts.push(
        el("h3", { text: "Boundary crossings" }),
        el("p", { text: directions }),
        valueTable(
          "Daily crossings at modeled stations",
          ["Measure", "#Vehicles per day"],
          [
            ["Traffic counts and estimates used for demand", fixed(a.daily_volume_used, 1)],
            ["Trip ends in the last demand table", fixed(a.final_trip_ends, 1)],
            [`Trip ends averaged over ${plural(audit.iterations_averaged, "full iteration", "full iterations")}`, fixed(a.mean_trip_ends, 1)],
            ["All assigned traffic on those crossing links", fixed(a.assigned_crossings, 1)],
            ["Assigned traffic minus average trip ends", fixed(a.assigned_minus_demand, 1)],
            ["Sum of absolute differences across stations", fixed(a.sum_absolute_differences, 1)],
          ],
        ),
        runText(audit.method),
      );
      if (audit.terminal_routing) {
        if (dropped.length) parts.push(el("details", {},
          el("summary", { text: `${plural(dropped.length, "crossing excluded", "crossings excluded")} from station demand` }),
          el("p", { text: "These roads reach no modeled zone in both directions without crossing another verified station. They remain in the road network." }),
          el("ul", {}, ...dropped.map((road) => el("li", { text: road }))),
        ));
        if (partial) parts.push(el("p", { class: "hint", text: `Only part of the region can make round trips at ${plural(partial, "station", "stations")}. See the zone counts in ${audit.station_file}.` }));
      }
      if (a.gated_stations_below_demand.length > 0) {
        parts.push(el("p", { class: "notice", text: `Some trips appear to miss their assigned crossings. Review stations ${a.gated_stations_below_demand.join(", ")} in ${audit.station_file} before using the results.` }));
      }
      if (ex.freeway_corridors?.length) {
        parts.push(el("h3", { text: "Through traffic on divided freeways" }), runText(ex.corridor_method));
        for (const c of ex.freeway_corridors) {
          const gates = audit.corridor_gates.filter((g) => c.station_ids.includes(g.station_id));
          const ramps = audit.ramp_totals?.find((r) => r.station_ids[0] === c.station_ids[0] && r.station_ids[1] === c.station_ids[1]);
          parts.push(
            el("h4", { text: `${routeLabel(c.road)} between stations ${c.station_ids.join(" and ")}` }),
            el("p", { text: `The ${c.layer.year} Highway Performance Monitoring System reports ${fixed(c.gate_aadt[0], 0)} and ${fixed(c.gate_aadt[1], 0)} vehicles per day at the boundary and ${fixed(c.ramp_aadt, 0)} on ${count(c.ramps.length)} ramps. The model estimates at least ${fixed(c.conditional_minimum, 1)} direct trips if the mapped ramps account for all access and the counts cover comparable periods. ${c.applied ? "It uses this estimate." : "It keeps the starting shares."} ${c.reason}` }),
            ramps ? el("p", { text: `Assigned traffic on the ramps totals ${fixed(ramps.assigned_vehicles, 1)} vehicles per day. ${rampDifference(ramps.assigned_minus_aadt)} These ramps also serve trips that do not cross the study area boundary.` }) : null,
            valueTable(
              "Counted and assigned daily crossings",
              ["Station", "#Federal count", "#Mean trip ends", "#Assigned traffic"],
              gates.map((g) => [String(g.station_id), fixed(g.daily_volume_used, 0), fixed(g.mean_trip_ends, 1), fixed(g.assigned_crossings, 1)]),
            ),
          );
        }
        parts.push(el("p", { class: "hint", text: `Review individual entrances and exits in results/${audit.ramp_file}. Verify access points and count dates locally before relying on this estimate.` }));
      }
      if (ex.corridors_skipped?.length) {
        parts.push(el("p", { class: "hint", text: `The model could not verify access on these corridors. ${ex.corridors_skipped.join(". ")}.` }));
      }
    } else if (!audit && (ex.stations ?? 0) > 0) {
      parts.push(el("p", { class: "hint", text: "This earlier run did not compare station demand with assigned traffic at each crossing." }));
    }
    parts.push(runText(ex.about));
    if (ex.files) parts.push(el("p", { class: "hint", text: `Each trip and station is in ${ex.files}.` }));
  }
  return parts.filter((p): p is HTMLElement => p !== null);
}

// ---------------------------------------------------------------- charts

function figure(title: string, chart: HTMLElement, tables: HTMLElement[], note: string): HTMLElement {
  return el("section", { class: "figure" }, el("h3", { text: title }), el("div", { class: "figure-pair" }, el("div", { class: "figure-chart" }, chart), el("div", { class: "figure-table" }, ...tables)), el("p", { class: "hint", text: note }));
}

function renderCharts(panel: HTMLElement, r: RunResults): void {
  const s: RunSummary = r.summary;
  const parts: HTMLElement[] = [heading("Travel patterns and convergence"), el("p", { class: "lead", text: "Each chart has a table beside it with the same numbers. All three come from summary.json in the run folder." })];

  // Mode shares.
  const trips = s.mode_shares.person_trips;
  const tours = s.mode_shares.person_tours;
  const modes = Object.keys(trips).sort((a, b) => trips[b] - trips[a]);
  const modeChart = el("div");
  barChart(modeChart, {
    title: "Share of person trips by mode",
    description: modes.map((m) => `${MODE_LABEL[m] ?? m} ${percent(trips[m])} percent`).join(", "),
    bars: modes.map((m) => ({ label: MODE_LABEL[m] ?? m, value: 100 * trips[m], text: percent(trips[m]) })),
    tick: (v) => fixed(v, 0),
    axisLabel: "Percent of person trips",
  });
  const modeTable = el("table");
  modeTable.append(el("caption", { text: "Mode shares, percent" }), headRow(["Mode", "#Person trips", "#Person tours"]));
  modeTable.append(el("tbody", {}, ...modes.map((m) => el("tr", {}, el("th", { text: MODE_LABEL[m] ?? m, attrs: { scope: "row" } }), el("td", { class: "num", text: percent(trips[m]) }), el("td", { class: "num", text: tours[m] === undefined ? "" : percent(tours[m]) })))));
  const codes = Object.entries(s.mode_shares.person_trips_by_mode).sort((a, b) => b[1] - a[1]);
  const codeTable = el("table");
  codeTable.append(el("caption", { text: "Person trips by the donor model's mode codes" }), headRow(["Mode code", "#Person trips"]));
  codeTable.append(el("tbody", {}, ...codes.map(([code, n]) => el("tr", {}, el("th", { attrs: { scope: "row" } }, el("code", { text: code })), el("td", { class: "num", text: count(Math.round(n)) })))));
  parts.push(
    figure(
      "Mode shares",
      modeChart,
      [scrollTable(modeTable, "Mode shares, percent"), scrollTable(codeTable, "Person trips by the donor model's mode codes")],
      "These are residents’ original choices before boundary adjustments. They include modeled travel to internal workplaces later removed from assignment. A tour is a round trip from home or from work and can include trips by several modes.",
    ),
  );

  // Trips by purpose.
  const purposes = Object.entries(s.trips_by_purpose).sort((a, b) => b[1] - a[1]);
  const total = purposes.reduce((a, b) => a + b[1], 0);
  const purposeChart = el("div");
  barChart(purposeChart, {
    title: "Person trips per day by purpose",
    description: purposes.map(([p, n]) => `${PURPOSE_LABEL[p] ?? p} ${count(Math.round(n))}`).join(", "),
    bars: purposes.map(([p, n]) => ({ label: PURPOSE_LABEL[p] ?? p, value: n, text: count(Math.round(n)) })),
    tick: (v) => count(v),
    axisLabel: "Person trips per day",
  });
  const purposeTable = el("table");
  purposeTable.append(el("caption", { text: "Person trips per day by purpose" }), headRow(["Purpose", "Code in the files", "#Person trips", "#Share, percent"]));
  purposeTable.append(
    el(
      "tbody",
      {},
      ...purposes.map(([p, n]) =>
        el("tr", {}, el("th", { text: PURPOSE_LABEL[p] ?? p, attrs: { scope: "row" } }), el("td", {}, el("code", { text: p })), el("td", { class: "num", text: count(Math.round(n)) }), el("td", { class: "num", text: percent(n / total) })),
      ),
    ),
    el("tfoot", {}, el("tr", {}, el("th", { text: "All purposes", attrs: { scope: "row" } }), el("td", {}), el("td", { class: "num", text: count(Math.round(total)) }), el("td", { class: "num", text: "100.0" }))),
  );
  parts.push(
    figure(
      "Trips by purpose",
      purposeChart,
      [scrollTable(purposeTable, "Person trips per day by purpose")],
      "A trip's purpose is what the person does at its end, so every trip that ends at home counts as Home, whatever came before it.",
    ),
  );

  // Convergence.
  const c = s.convergence;
  const convChart = el("div");
  convergenceChart(convChart, {
    title: "Change between feedback iterations",
    description: c.iterations
      .map((it) => `Iteration ${it.iteration}. ${it.volume_change_from_zero ? "New traffic after zero assigned volume" : it.volume_change_percent === null || it.skim_change_percent === null ? "Change not measured" : `Link volumes changed ${feedbackChange(it.volume_change_percent, c.threshold_percent)} percent and road travel times ${feedbackChange(it.skim_change_percent, c.threshold_percent)} percent`}`)
      .join(". "),
    points: c.iterations.map((it) => ({
      iteration: it.iteration,
      note: it.sample_share < 1 ? `${samplePercent(it.sample_share)} percent sample` : "every household",
      shortNote: it.sample_share < 1 ? `${samplePercent(it.sample_share)}%` : "all",
      volume: it.volume_change_percent,
      skim: it.skim_change_percent,
    })),
    threshold: c.threshold_percent,
  });
  const convTable = el("table");
  convTable.append(el("caption", { text: "Feedback iterations" }), headRow(["#Iteration", "#Households simulated", "#Change in link volumes, percent", "#Change in road travel times, percent", "Periods meeting target", "Converged"]));
  convTable.append(
    el(
      "tbody",
      {},
      ...c.iterations.map((it) =>
        el(
          "tr",
          {},
          el("th", { class: "num", text: String(it.iteration), attrs: { scope: "row" } }),
          el("td", { class: "num" }, count(it.households_simulated), it.sample_share < 1 ? el("span", { class: "hint block", text: `${samplePercent(it.sample_share)} percent sample` }) : null),
          el("td", { class: "num", text: it.volume_change_from_zero ? "From zero" : feedbackChange(it.volume_change_percent, c.threshold_percent) }),
          el("td", { class: "num", text: feedbackChange(it.skim_change_percent, c.threshold_percent) }),
          el("td", { text: assignmentLabel(it, c.assignment_gap_targets) }),
          el("td", { text: it.volume_change_percent === null || it.skim_change_percent === null ? "Not tested"
            : it === c.iterations.at(-1) && c.assignment_converged !== undefined ? (verifiedConvergence(c) ? "Yes" : "No")
            : it.converged ? "Yes" : "No" }),
        ),
      ),
    ),
  );
  const outcome = convergenceMessage(c);
  const last = c.iterations.at(-1)?.assignment ?? [];
  const gap = (v: number | null | undefined): string => v == null ? "Not measured" : v === 0 ? "0" : v.toPrecision(4);
  const gaps = last.length ? [valueTable(
    "Road assignment in the final iteration",
    ["Period", "#Vehicle trips", "#Iterations", "#Relative gap", "#Target", "Met target"],
    last.map((a) => {
      const target = c.assignment_gap_targets?.[a.period];
      return [a.period, fixed(a.vehicle_trips, 0), count(a.iterations), gap(a.final_relative_gap), target === undefined ? "Not recorded" : gap(target), metTarget(a, target) ? "Yes" : "No"];
    }),
  )] : [];
  parts.push(
    figure(
      "Convergence by iteration",
      convChart,
      [scrollTable(convTable, "Feedback iterations"), ...gaps],
      `${outcome} Link volumes in the results are the average of the last ${plural(c.full_population_iterations_averaged_in_link_volumes, "iteration", "iterations")} on every household. A smaller relative gap means assigned trips are closer to their least-cost routes. ${c.measure}`,
    ),
  );

  // Congestion by period, a table only.
  const periods = s.roads?.volume_to_capacity_by_period ?? [];
  if (periods.length > 0) {
    const hours = s.roads?.capacity_hours_by_period;
    const showHours = hours && periods.every((p) => Number.isFinite(hours[p.period]));
    const vc = el("table");
    vc.append(el("caption", { text: "Road volume against capacity, by time period" }), headRow(["Time period", ...(showHours ? ["#Modeled capacity hours"] : []), "#Highest volume-to-capacity ratio on any link", "#Lane miles over capacity inside the region, percent"]));
    vc.append(
      el(
        "tbody",
        {},
        ...periods.map((p) => el("tr", {}, el("th", { text: ROAD_PERIODS.find((entry) => entry.id === p.period)?.label ?? p.period, attrs: { scope: "row" } }), ...(showHours ? [el("td", { class: "num", text: count(hours[p.period]) })] : []), el("td", { class: "num", text: roadRatio(p.highest) }), el("td", { class: "num", text: p.share_of_lane_miles_over_1_inside_region > 0 && p.share_of_lane_miles_over_1_inside_region < 0.001 ? "<0.1" : fixed(100 * p.share_of_lane_miles_over_1_inside_region, 1) }))),
      ),
    );
    parts.push(el("section", { class: "figure" }, el("h3", { text: "Congestion by time period" }), scrollTable(vc, "Road volume against capacity, by time period"), el("p", { class: "hint", text: "For each direction, the model divides passenger car equivalents by hourly capacity times the modeled hours. On Maps, select a period to see the highest ratio on each link for that period. All day shows the highest ratio across the five periods. The codes match results/link_volumes.csv." })));
  }
  panel.replaceChildren(...parts);
}

// ---------------------------------------------------------------- data sources

function sourceTable(records: ProvenanceRecord[]): HTMLElement {
  const caption = `${plural(records.length, "dataset file", "dataset files")} this run read`;
  const table = el("table", { class: "dataset-table" });
  table.append(el("caption", { text: caption }), headRow(["Dataset and source", "Year or period", "#Size", "License or terms", "Retrieved"]));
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
        r.sha256 ? el("dt", { text: "SHA-256 of the file" }) : null,
        r.sha256 ? el("dd", {}, el("span", { class: "url", text: r.sha256 })) : null,
        r.notes && r.notes.length > 0 ? el("dt", { text: "Notes" }) : null,
        r.notes && r.notes.length > 0 ? el("dd", { text: r.notes.join("; ") }) : null,
      ),
    );
    const terms = termsSummary(r.license);
    body.append(
      el(
        "tr",
        {},
        el("td", {}, el("strong", { text: r.title }), el("span", { class: "hint block", text: r.publisher }), details),
        el("td", { text: vintage(r.vintage) }),
        el("td", { class: "num nowrap", text: bytes(r.size_bytes) }),
        el("td", {}, terms, r.license.length > terms.length ? el("details", {}, el("summary", { text: "Full terms", attrs: { "aria-label": `Full terms for ${r.title}` } }), el("p", { text: r.license })) : null),
        el("td", { class: "nowrap", text: day(r.retrieved_utc) }),
      ),
    );
  }
  table.append(body);
  return scrollTable(table, caption);
}

function renderSources(panel: HTMLElement, r: RunResults): void {
  const records = r.provenance.records ?? [];
  const notices = r.provenance.notices ?? [];
  const sorted = [...notices].sort((a, b) => (a.severity === b.severity ? 0 : a.severity === "warning" ? -1 : 1));
  panel.replaceChildren(
    heading("Data sources"),
    el("p", { class: "lead", text: r.provenance.about ?? "" }),
    ...sharingNotice(records),
    el("p", { class: "hint", text: "The year or period can refer to observations, a transit service period or a file version. For some catalogs it is the date the app retrieved the list. Open Details for the basis of each date." }),
    records.length > 0 ? sourceTable(records) : el("p", { text: "The run recorded no dataset." }),
    el("p", { class: "hint", text: "The run folder stores these records in provenance.json." }),
    el("h3", { text: "What the data layer said about these sources" }),
    sorted.length === 0
      ? el("p", { text: "Nothing." })
      : el(
          "ul",
          { class: "notices" },
          ...sorted.map((n) => el("li", { class: `notice-${n.severity}` }, el("strong", { text: n.severity === "warning" ? "Warning: " : "Note: " }), n.message, el("span", { class: "hint block", text: `Dataset: ${n.dataset_id}` }))),
        ),
  );
}

// ---------------------------------------------------------------- about this model

/** Text from the model pack. A `[VERIFY: ...]` mark means the pack's author has not confirmed the fact. */
function packText(text: string | undefined): HTMLElement {
  const t = text ?? "";
  const m = /^\[VERIFY:\s*(.*)\]$/s.exec(t.trim());
  if (m) return el("dd", {}, el("strong", { text: "Unverified. " }), `The source does not confirm the ${m[1]}.`);
  return el("dd", { text: t });
}

function renderModel(panel: HTMLElement, r: RunResults): void {
  const s = r.summary;
  const pack = r.pack;
  const parts: HTMLElement[] = [heading("About this model")];
  parts.push(
    el("p", {
      class: "lead",
      text: "This model follows each person in a synthetic population through a day of activities and trips. It borrows travel behavior from other models. Even with local inputs and adjustments, the results remain uncalibrated.",
    }),
  );
  parts.push(el("h3", { text: "The donor model" }));
  if (!pack) {
    parts.push(el("p", { text: `The run used the model pack ${r.run.model_pack.name}. This copy of the app could not read its own model pack, so the donor model's details are not shown.` }));
  } else {
    const dl = el("dl", { class: "facts-list" });
    dl.append(el("dt", { text: "Donor model" }), el("dd", { text: pack.title }));
    dl.append(el("dt", { text: "Where the coefficients come from" }), el("dd", { text: pack.coefficients_origin }));
    dl.append(el("dt", { text: "Its home region" }), el("dd", { text: pack.region }));
    dl.append(el("dt", { text: "Survey and year used to estimate the coefficients" }), packText(pack.estimation_survey));
    dl.append(el("dt", { text: "Base year for income and parking costs" }), el("dd", { text: String(pack.dollar_year) }));
    dl.append(el("dt", { text: "Calibration status" }), el("dd", { text: pack.status }));
    if (pack.source) dl.append(el("dt", { text: "Files taken from" }), el("dd", {}, `${pack.source.path}, tag ${pack.source.tag}, `, el("span", { class: "url", text: pack.source.repository })));
    if (pack.license) dl.append(el("dt", { text: "License of those files" }), el("dd", { text: `${pack.license.spdx}, ${pack.license.holder}` }));
    parts.push(dl);
    if (pack.recorded_with_run) {
      const message = pack.same_as_run === false
        ? "The installed model pack has changed. These details come from the original run."
        : "The run saved these model details with its results.";
      parts.push(el("p", { class: "hint", text: message }));
    } else if (pack.same_as_run === false) {
      parts.push(el("p", { class: "notice", text: `These facts describe the model pack this app carries. The run used a pack with other files (SHA-256 ${r.run.model_pack.sha256_of_files}), so some of them may not hold for it.` }));
    } else if (pack.same_as_run === null) {
      parts.push(el("p", { class: "hint", text: "The app could not confirm that the run used the same model pack files as this app carries." }));
    }
    const references = pack.notes?.filter((note) => note.includes("https://")) ?? [];
    if (references.length) {
      parts.push(el("h3", { text: "Sources for the model units" }), el("ul", {}, ...references.map((note) => {
        const start = note.indexOf("https://");
        return el("li", {}, note.slice(0, start), el("span", { class: "url", text: note.slice(start) }));
      })));
    }
    if (pack.known_limits?.length) parts.push(el("h3", { text: "Known limits of the donor model" }), el("ul", {}, ...pack.known_limits.map((t) => el("li", { text: t }))));
  }
  parts.push(
    el("h3", { text: `Changes made to the donor model for this run (${s.changes_to_donor_model.length})` }),
    s.changes_to_donor_model.length > 0 ? el("ul", {}, ...s.changes_to_donor_model.map((t) => el("li", { text: t }))) : el("p", { text: "The run lists none." }),
    el("h3", { text: `What is not modeled (${s.not_modeled.length})` }),
    s.not_modeled.length > 0 ? el("ul", {}, ...s.not_modeled.map((t) => el("li", { text: t }))) : el("p", { text: "The run lists nothing." }),
    el("p", { class: "hint", text: "Both lists are from summary.json in the run folder." }),
    el("h3", { text: "Source comparisons for this app build" }),
    el("p", { text: "These tests compare the Rust engine with ActivitySim and AequilibraE on the same inputs. They cover the cases listed for this app build. They do not measure how closely this run matches local travel. For that, see the reality check." }),
  );
  if (!ledger) {
    parts.push(el("p", { text: "The ledger could not be read from the app." }));
  } else if (ledger.comparisons === 0) {
    parts.push(el("p", { text: "No comparisons recorded yet." }));
  } else {
    // The ledger runs to many tables, so it opens on request.
    const box = el("div");
    const info = ledger;
    const details = el("details", { class: "ledger-details" },
      el("summary", { text: `Show the parity ledger (${plural(info.comparisons, "comparison", "comparisons")})` }), box);
    details.addEventListener("toggle", () => {
      if (details.open && !box.childElementCount) renderLedger(box, info, "results-ledger");
    });
    parts.push(
      el("p", { text: `The ledger records ${plural(info.comparisons, "comparison", "comparisons")} grouped by source.` }),
      details,
    );
  }
  panel.replaceChildren(...parts);
}

// ---------------------------------------------------------------- notices

function noticeItem(n: RunNotice): HTMLElement {
  const verify = n.message.includes("[VERIFY") || (n.source ?? "").includes("[VERIFY");
  return el(
    "li",
    { class: `notice-${n.severity}` },
    verify ? el("strong", { text: "Holds a fact not verified yet. " }) : null,
    n.message,
    el("span", { class: "hint block", text: `Stage: ${STAGE_TITLE[n.stage] ?? n.stage}${n.source ? `. Source: ${n.source}` : ""}` }),
  );
}

function renderNotices(panel: HTMLElement, r: RunResults): void {
  const all = r.notices.notices ?? [];
  const warnings = all.filter((n) => n.severity === "warning");
  const notes = all.filter((n) => n.severity !== "warning");
  panel.replaceChildren(
    heading("Notices"),
    el("p", {
      class: "lead",
      text: `The run raised ${plural(warnings.length, "warning", "warnings")} and ${plural(notes.length, "note", "notes")}. A warning is a gap, a default, or an estimate that can move results. A note records a source or a choice. ${r.notices.needing_verification > 0 ? `${plural(r.notices.needing_verification, "notice holds", "notices hold")} a fact that is not verified yet.` : ""}`,
    }),
    el("h3", { text: `Warnings (${warnings.length})` }),
    warnings.length > 0 ? el("ul", { class: "notices" }, ...warnings.map(noticeItem)) : el("p", { text: "None." }),
    el("h3", { text: `Notes (${notes.length})` }),
    notes.length > 0 ? el("ul", { class: "notices" }, ...notes.map(noticeItem)) : el("p", { text: "None." }),
    el("p", { class: "hint", text: "From notices.json in the run folder, in the order the stages ran." }),
  );
}

// ---------------------------------------------------------------- shell

function inspectRoad(r: RunResults, origin: "check" | "counts"): InspectRoad {
  return (id, label, button) => {
    activate("maps", true);
    void drawn.get("maps")?.then(() => {
      if (loaded !== r || active !== "maps") return;
      return showRouteExample(id, label, () => {
        if (loaded !== r) return;
        activate(origin, false);
        if (button.isConnected) button.focus();
      }, origin === "counts");
    }).catch((error) => {
      if (loaded === r) byId("results-error").textContent = `Could not show the selected road. ${String(error)}`;
    });
  };
}

const VIEWS: View[] = [
  { id: "overview", title: "Overview", render: renderOverview },
  { id: "maps", title: "Maps", render: (p, r) => renderMapsPanel(p, r, appVersion), shown: mapsPanelShown },
  { id: "charts", title: "Charts", render: renderCharts },
  { id: "check", title: "Reality check", render: (p, r) => renderCheckPanel(p, r, inspectRoad(r, "check"), () => activate("counts", true)) },
  { id: "counts", title: "Local counts", render: (p, r) => renderCountsPanel(p, r, {
    inspect: inspectRoad(r, "counts"),
    map: async (layer, role, opener) => {
      // The initial Maps tab may still be loading its network.
      await drawn.get("maps");
      if (loaded !== r || !opener.isConnected || opener.closest("[hidden], details:not([open])")) return;
      await showCountMap(layer, role, opener, verifiedConvergence(r.summary.convergence));
    },
  }) },
  { id: "sources", title: "Data sources", render: renderSources },
  { id: "model", title: "About this model", render: renderModel },
  { id: "notices", title: "Notices", render: renderNotices },
];

function panelOf(id: string): HTMLElement {
  return byId(`results-panel-${id}`);
}

function activate(id: string, focusTab: boolean): void {
  active = id;
  for (const v of VIEWS) {
    const tab = byId(`results-tab-${v.id}`);
    const on = v.id === id;
    tab.setAttribute("aria-selected", String(on));
    tab.tabIndex = on ? 0 : -1;
    panelOf(v.id).hidden = !on;
    if (on && focusTab) tab.focus();
  }
  const view = VIEWS.find((v) => v.id === id);
  if (!view || !loaded) return;
  if (!drawn.has(id)) {
    const current = loaded;
    drawn.set(id, Promise.resolve().then(() => {
      if (current !== loaded) return;
      return view.render(panelOf(id), current);
    }).catch((error) => {
      if (current !== loaded) return;
      drawn.delete(id);
      panelOf(id).replaceChildren(el("p", { class: "error", attrs: { role: "alert" }, text: `Could not display ${view.title}. ${String(error)}` }));
    }));
  } else {
    view.shown?.(panelOf(id));
  }
}

/** Builds the tab list once. Arrow keys move between tabs, as in any tab list; Home and End go to the ends. */
function buildTabs(): void {
  const tabs = byId("results-tabs");
  const panels = byId("results-panels");
  for (const v of VIEWS) {
    const tab = el("button", { text: v.title, attrs: { type: "button", role: "tab", id: `results-tab-${v.id}`, "aria-controls": `results-panel-${v.id}`, "aria-selected": "false", tabindex: "-1" } });
    tab.addEventListener("click", () => activate(v.id, false));
    tabs.append(tab);
    panels.append(el("div", { class: "tab-panel", attrs: { role: "tabpanel", id: `results-panel-${v.id}`, "aria-labelledby": `results-tab-${v.id}`, tabindex: "0", hidden: "" } }));
  }
  tabs.addEventListener("keydown", (e) => {
    const i = VIEWS.findIndex((v) => v.id === active);
    let next = -1;
    if (e.key === "ArrowRight" || e.key === "ArrowDown") next = (i + 1) % VIEWS.length;
    else if (e.key === "ArrowLeft" || e.key === "ArrowUp") next = (i + VIEWS.length - 1) % VIEWS.length;
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = VIEWS.length - 1;
    if (next < 0) return;
    e.preventDefault();
    activate(VIEWS[next].id, true);
  });
}

function showEmpty(parts: (HTMLElement | string)[]): void {
  byId("results-body").hidden = true;
  byId("results-empty").replaceChildren(el("p", {}, ...parts));
}

async function load(dir: string): Promise<void> {
  const error = byId("results-error");
  error.textContent = "";
  const id = ++request;
  releaseMapsPanel();
  loaded = null;
  showEmpty(["Reading the selected run and checking the saved files…"]);
  let r: RunResults;
  try {
    r = await call<RunResults>("run_results", { dir });
    r.integrity = checkedFiles(r.integrity);
    if (id !== request || dir !== wanted) return;
    requireIterations(r.summary);
  } catch (e) {
    if (id !== request || dir !== wanted) return;
    loaded = null;
    showEmpty(["No results are shown. ", el("a", { text: "Choose a run on the run screen", attrs: { href: "#run" } }), "."]);
    error.textContent = String(e).replace(/^Error: /, "");
    return;
  }
  loaded = r;
  drawn.clear();
  for (const v of VIEWS) panelOf(v.id).replaceChildren();
  byId("results-empty").replaceChildren();
  byId("results-body").hidden = false;
  // The run's own status text, in view on every results view.
  // The options a run used change its results, so they sit beside the status.
  const options = r.options ?? [];
  const c = r.summary.convergence;
  const status = modelStatus(r.model_status);
  const label: (string | Node)[] = [el("strong", { text: status })];
  if (!r.integrity.verified) {
    label.push(el("span", { class: "block", text: "Saved files could not be verified. See Overview." }));
  }
  if (!verifiedConvergence(c)) {
    label.push(el("span", { class: "block", text: convergenceMessage(c) }));
  }
  byId("results-label").replaceChildren(...label);
  const info = el("details", {}, el("summary", { text: options.length > 0 ? `Run details · ${options.map((o) => o.label).join(", ")}` : "Run details and file location" }),
    el("p", { class: "hint url", text: r.dir }),
    ...options.map((o) => el("p", { class: "hint" }, el("strong", { text: o.label }), " ", o.text)),
  );
  byId("results-run").replaceChildren(
    el("p", { class: "lead" }, el("strong", { text: r.summary.region.name }), ` · Seed ${r.run.seed}${r.finished_utc ? " · " + utcMinute(r.finished_utc) : ""}`),
    info,
  );
  byId("results-folder-status").textContent = "";
  activate(VIEWS.some((v) => v.id === active) ? active : "overview", false);
}

export function initResultsScreen(): void {
  buildTabs();
  try {
    wanted = sessionStorage.getItem(STORAGE_KEY);
  } catch {
    wanted = null;
  }
  byId("results-open-folder").addEventListener("click", () => {
    if (!loaded) return;
    const status = byId("results-folder-status");
    void call<{ opened: string }>("run_show_folder", { dir: loaded.dir })
      .then((o) => (status.textContent = `Opened ${o.opened} in File Explorer.`))
      .catch((e) => (status.textContent = `The folder could not be opened: ${String(e).replace(/^Error: /, "")}`));
  });
}

/** Called each time the screen is shown. */
export async function resultsScreenShown(): Promise<void> {
  if (!wanted) {
    // No run was chosen: show the newest finished one.
    try {
      const { runs } = await call<{ runs: RunEntry[] }>("runs_list");
      wanted ??= runs.find((r) => r.finished)?.dir ?? null;
    } catch (e) {
      byId("results-error").textContent = String(e).replace(/^Error: /, "");
    }
  }
  if (!wanted) {
    loaded = null;
    showEmpty(["No run has finished yet. ", el("a", { text: "Start a run, or open a run folder, on the run screen", attrs: { href: "#run" } }), "."]);
    return;
  }
  if (loaded?.dir !== wanted) await load(wanted);
  else activate(active, false);
}
