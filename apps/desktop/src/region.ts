// Screen 1: pick a region. The planner searches for counties, an MPO, or a
// place, or clicks counties on the map, and ends with a named set of whole
// counties, saved with the `region_set` command.

import {
  call,
  type CountyMatchView,
  type ExpansionView,
  type FactsView,
  type GeoJSON,
  type PickerStatus,
  type RegionView,
  type SearchHit,
  type SearchPage,
  type SourceRecord,
} from "./api";
import { byId, bytes, count, day, el, plural, sqmi, termsSummary, vintage } from "./dom";
import { bboxOf, CountyMap } from "./map";

const KIND_HEADING: Record<SearchHit["kind"], string> = {
  county: "Counties",
  mpo: "Metropolitan Planning Organizations (MPOs)",
  place: "Places (cities, towns, and census designated places)",
};

const KIND_PLURAL: Record<SearchHit["kind"], string> = {
  county: "counties",
  mpo: "MPOs",
  place: "places",
};

let status: PickerStatus | null = null;
let loading = false;
let map: CountyMap | null = null;
let countyGeo: GeoJSON | null = null;
/** Show the rows in click order. The model supplies a stable name in FIPS order. */
const selected = new Set<string>();
let nameEdited = false;
let searchTimer: number | undefined;
let searchSeq = 0;
let selectionSeq = 0;
let proposalSeq = 0;
let dirty = false;
let saving = false;
let savedName = "";

function sleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

export function sourceList(records: SourceRecord[]): HTMLElement {
  const list = el("ul", { class: "source-list" });
  for (const r of records) {
    const short = termsSummary(r.license);
    list.append(
      el(
        "li",
        {},
        el("strong", { text: r.title }),
        el("br"),
        `${r.publisher}. Year: ${vintage(r.vintage)}. Retrieved ${day(r.retrieved_utc)}. ${bytes(r.size_bytes)}. Terms: ${short}.`,
        // The summary is the first clause only; the whole text is one step away.
        r.license.length > short.length ? el("details", {}, el("summary", { text: "Full terms", attrs: { "aria-label": `Full terms for ${r.title}` } }), el("p", { text: r.license })) : null,
        el("span", { class: "url block", text: r.source_url }),
      ),
    );
  }
  return list;
}

async function loadPicker(retryMissing = false): Promise<void> {
  if (loading) return;
  loading = true;
  const box = byId("picker-loading");
  if (!status?.loaded) box.replaceChildren(el("p", { text: "Loading the Census county list." }));
  try {
    let next = await call<PickerStatus>("picker_load", { retry_missing: retryMissing });
    for (;;) {
      const old = status;
      status = next;
      if (status.loaded && (!old?.loaded || old.map_year !== status.map_year || old.partial !== status.partial
        || (old.job?.id !== status.job?.id && !status.partial))) {
        await showPicker(status, old);
      }
      const j = status.job;
      if (j?.state !== "running") break;
      const msg = status.loaded
        ? "County search is ready. You can continue while the map and other lists load."
        : "Loading the Census county list. The map and other lists follow, about 29 MB in all.";
      if (box.textContent !== msg) box.replaceChildren(el("p", { text: msg }));
      // Byte counts go outside the live region so they are not read aloud every half second.
      byId("picker-progress").textContent = j.file_label ? `Downloading ${j.file_label}: ${bytes(j.bytes_done)}${j.bytes_total ? ` of ${bytes(j.bytes_total)}` : ""}.` : "";
      await sleep(status.loaded ? 500 : 200);
      next = await call<PickerStatus>("picker_status");
    }
  } catch (e) {
    const retry = el("button", { text: "Try again", attrs: { type: "button" } });
    retry.addEventListener("click", () => void loadPicker(retryMissing));
    box.replaceChildren(el("p", { class: "error", text: `Could not load the lists. ${String(e)}` }), retry);
    return;
  } finally {
    loading = false;
    byId("picker-progress").textContent = "";
  }
  if (!status.loaded) {
    const j = status.job;
    box.replaceChildren(
      el("p", { class: "error", text: `The county list could not be loaded. ${j?.error ?? j?.message ?? ""}` }),
      el("p", {
        text: "Connect to the internet once to download the county list and map. The app keeps a copy for offline use.",
      }),
    );
    const retry = el("button", { text: "Try again", attrs: { type: "button" } });
    retry.addEventListener("click", () => void loadPicker());
    const offline = await call<{ offline: boolean }>("app_info").then((i) => i.offline).catch(() => false);
    if (offline) {
      box.append(el("p", { text: "Offline mode is on, so the app did not try to download them." }));
      const online = el("button", { class: "primary", text: "Turn off offline mode and try again", attrs: { type: "button" } });
      online.addEventListener("click", () => void call("settings_set", { offline: false }).then(() => loadPicker()));
      box.append(el("div", { class: "actions" }, online, retry));
    } else {
      box.append(retry);
    }
    return;
  }
  box.replaceChildren();
  if (status.partial || status.problems?.length) {
    await offerMissingLists(status);
  }
}

/** A successful county lookup may still be missing city or map files.
 * Never switch a planner out of offline mode without an explicit choice. */
async function offerMissingLists(current: PickerStatus): Promise<void> {
  const box = byId("picker-problems");
  const offline = await call<{ offline: boolean }>("app_info").then((s) => s.offline).catch(() => null);
  if (current !== status || loading) return;
  const retry = el("button", {
    text: offline ? "Turn off offline mode and retry" : "Retry missing files",
    attrs: { type: "button", id: "retry-lists" },
  });
  const problems = [...(current.problems ?? [])];
  if (current.job?.error) problems.push(current.job.error);
  const title = offline ? "Offline mode is on." : "Some map or search files are missing.";
  box.replaceChildren(el("div", { class: "notice" },
    el("p", { text: `${title} You can continue with the county list or get the remaining files.` }),
    problems.length ? el("details", {}, el("summary", { text: "Missing files and reasons" }),
      el("ul", {}, ...problems.map((p) => el("li", { text: p })))) : null,
    retry));
  retry.addEventListener("click", async () => {
    retry.disabled = true;
    try {
      if (offline) await call("settings_set", { offline: false });
      box.replaceChildren();
      await loadPicker(true);
    } catch (e) {
      retry.disabled = false;
      box.append(el("p", { class: "error", text: String(e) }));
    }
  });
}

async function showPicker(status: PickerStatus, old: PickerStatus | null): Promise<void> {
  const downloaded = (status.sources ?? []).reduce((sum, r) => sum + r.size_bytes, 0);
  byId("picker-count").textContent = `Loaded ${count(status.county_count ?? 0)} counties (${status.county_year} Census Gazetteer)${status.mpo_count ? `, ${count(status.mpo_count)} MPOs` : ""}${status.place_count ? `, and ${count(status.place_count)} places` : ""}. These lists take ${bytes(downloaded)} in the cache.`;
  byId("picker-problems").replaceChildren();
  byId("coverage-note").textContent = status.island_areas_note ?? "";
  byId("picker-sources-body").replaceChildren(sourceList(status.sources ?? []));
  const search = byId<HTMLInputElement>("search");
  search.disabled = false;
  if (!old?.loaded) await restoreRegion();
  if (status.map_year && !old?.map_year) await initMap();
  if (!status.partial) {
    if (!status.map_year) {
      byId("map").replaceChildren(el("p", { class: "notice", text: "The map is unavailable. You can still search and select counties." }));
    } else if (old?.map_year && status.outline_year) {
      void map?.setDetail();
    }
    // The planner may already have typed a city or selected counties.
    if (old?.loaded && search.value.trim()) void runSearch(search.value);
    if (old?.loaded && selected.size) void renderSelection();
  }
}

async function initMap(): Promise<void> {
  const holder = byId("map");
  const source = byId("map-source");
  const area = byId<HTMLSelectElement>("map-area");
  const reset = byId<HTMLButtonElement>("map-reset");
  const fit = byId<HTMLButtonElement>("map-fit");
  const fail = (reason: string): void => {
    map?.destroy();
    map = null;
    area.disabled = reset.disabled = fit.disabled = true;
    byId("county-hover").textContent = "";
    holder.replaceChildren(el("p", { class: "notice", text: "The map is unavailable. You can still search and select counties." }), el("p", { class: "hint", text: reason }));
  };
  try {
    const m = await call<{ counties: GeoJSON | null; states: GeoJSON | null; state_labels?: Record<string, string> }>("picker_map");
    if (!m.counties) {
      fail("The county boundaries could not be loaded.");
      return;
    }
    countyGeo = m.counties;
    map?.destroy();
    holder.replaceChildren();
    const showScale = (local: boolean) => {
      const year = local ? status?.outline_year : status?.map_year;
      source.textContent = `U.S. Census Bureau, ${year ?? ""} cartographic boundaries at ${local ? "1:500,000" : "1:20,000,000"}. Select a county again to remove it.`;
    };
    map = new CountyMap(holder, m.counties, m.states, (geoid) => {
      if (saving) return;
      if (selected.has(geoid)) removeCounty(geoid);
      else addCounties([geoid]);
      void runSearch(byId<HTMLInputElement>("search").value);
    }, (name) => {
      byId("county-hover").textContent = name ?? "Point to a county for its name";
    }, fail, m.state_labels ?? {}, showScale);
    area.disabled = reset.disabled = false;
    fit.disabled = selected.size === 0;
    void map.setSelected(selected.keys());
    if (selected.size) void map.fitTo(selectionBounds());
    showScale(false);
  } catch (e) {
    fail(String(e));
  }
}

async function restoreRegion(): Promise<void> {
  try {
    const r = await call<{ region: RegionView | null }>("region_get");
    if (r.region && !dirty && selected.size === 0) {
      const facts = await call<FactsView>("county_facts", { geoids: r.region.counties });
      if (dirty || selected.size) return;
      for (const c of facts.counties) selected.add(c.geoid);
      byId<HTMLInputElement>("region-name").value = r.region.name;
      savedName = r.region.name;
      nameEdited = savedName !== facts.default_name;
      await renderSelection();
      void map?.fitTo(selectionBounds());
    }
  } catch {
    // A saved region that no longer reads is ignored; the planner picks again.
  }
}

function selectionBounds(): [number, number, number, number] | null {
  return countyGeo ? bboxOf(countyGeo, (p) => selected.has(String(p.geoid))) : null;
}

function addCounties(list: string[], name = ""): void {
  if (saving) return;
  dirty = true;
  for (const geoid of list) selected.add(geoid);
  if (!nameEdited) byId<HTMLInputElement>("region-name").value = name;
  void renderSelection();
}

function removeCounty(geoid: string): void {
  if (saving) return;
  dirty = true;
  selected.delete(geoid);
  if (!selected.size) nameEdited = false;
  if (!nameEdited) byId<HTMLInputElement>("region-name").value = "";
  void renderSelection();
}

async function renderSelection(): Promise<void> {
  const revision = ++selectionSeq;
  const box = byId("selection");
  const ids = [...selected.keys()];
  byId<HTMLButtonElement>("continue").disabled = !ids.length || saving;
  byId<HTMLButtonElement>("map-fit").disabled = !ids.length || !map;
  byId("clear").hidden = !ids.length;
  byId("region-name-field").hidden = !ids.length;
  byId("region-error").textContent = "";
  byId("continue-hint").hidden = ids.length > 0;
  void map?.setSelected(ids);
  if (ids.length === 0) {
    box.replaceChildren(el("p", { class: "empty-area", text: "No counties selected" }));
    return;
  }
  box.replaceChildren(el("p", { class: "hint", text: "Looking up population and land area…" }));
  let facts: FactsView;
  try {
    facts = await call<FactsView>("county_facts", { geoids: ids });
  } catch (e) {
    if (revision === selectionSeq) box.replaceChildren(el("p", { class: "error", text: String(e) }));
    return;
  }
  if (revision !== selectionSeq) return;
  // A city or MPO proposal can supply its own label. Preserve it and
  // anything the planner typed while the county lookup was pending.
  const name = byId<HTMLInputElement>("region-name");
  if (!nameEdited && !name.value) name.value = facts.default_name;
  const popYear = facts.population_year;
  const table = el("table", { class: "selection-table" });
  table.append(el("caption", { text: `${plural(ids.length, "county", "counties")} selected` }));
  table.append(
    el(
      "thead",
      {},
      el(
        "tr",
        {},
        el("th", { text: "County", attrs: { scope: "col" } }),
        el("th", { class: "num", text: popYear ? `People (${popYear})` : "People", attrs: { scope: "col" } }),
        el("th", { class: "num", text: "Sq mi", attrs: { scope: "col" } }),
        el("th", { text: "Edit", attrs: { scope: "col" } }),
      ),
    ),
  );
  const body = el("tbody");
  for (const c of facts.counties) {
    const remove = el("button", { class: "quiet", text: "Remove", attrs: { type: "button", "aria-label": `Remove ${c.name}, ${c.state}` } });
    remove.addEventListener("click", () => {
      removeCounty(c.geoid);
      void runSearch(byId<HTMLInputElement>("search").value);
      byId("selection-heading").focus();
    });
    body.append(
      el(
        "tr",
        {},
        el("th", { attrs: { scope: "row" }, text: `${c.name}, ${c.usps}` }),
        el("td", { class: "num", text: c.population === null ? "not available" : count(c.population) }),
        el("td", { class: "num", text: sqmi(c.land_area_m2) }),
        el("td", {}, remove),
      ),
    );
  }
  table.append(body);
  if (ids.length > 1) table.append(
    el(
      "tfoot",
      {},
      el(
        "tr",
        {},
        el("th", { attrs: { scope: "row" }, text: "Region total" }),
        el("td", { class: "num", text: facts.population === null ? "not available for every county" : count(facts.population) }),
        el("td", { class: "num", text: sqmi(facts.land_area_m2) }),
        el("td"),
      ),
    ),
  );
  const notes: string[] = [];
  if (popYear) notes.push(`Census population estimates for July 1, ${popYear}.`);
  else notes.push(status?.partial ? "County population estimates are pending." : "The county population estimates could not be loaded.");
  if (facts.counties.some((c) => c.population === null) && popYear) notes.push("The estimates file has no row for counties shown as not available (Puerto Rico's municipios are published separately).");
  notes.push(`Land area from the ${facts.land_area_year} Census Gazetteer.`);
  box.replaceChildren(el("div", { class: "table-scroll", attrs: { tabindex: "0", role: "region", "aria-label": "Counties in this region" } }, table), el("p", { class: "hint", text: notes.join(" ") }));
}

function hitText(h: SearchHit): string {
  return h.population === null ? h.label : `${h.label} (population ${count(h.population)})`;
}

/**
 * Runs a search and draws its results. `announce` is what the live region
 * says afterward; when it is given, it replaces the count of matches, so
 * "Added ..." is not overwritten by the redraw that follows an add.
 */
async function runSearch(text: string, announce?: string): Promise<void> {
  const seq = ++searchSeq;
  const results = byId("search-results");
  const counter = byId("search-count");
  if (text.trim().length < 2) {
    results.replaceChildren();
    counter.textContent = announce ?? "";
    return;
  }
  let page: SearchPage;
  try {
    page = await call<SearchPage>("picker_search", { text });
  } catch (e) {
    if (seq !== searchSeq) return;
    // The app restarted while this page stayed open: load the lists again.
    if (String(e).includes("not loaded")) {
      results.replaceChildren();
      void loadPicker();
      return;
    }
    results.replaceChildren(el("p", { class: "error", text: String(e) }));
    return;
  }
  if (seq !== searchSeq) return;
  const totals: Record<SearchHit["kind"], number> = { county: page.county_matches, mpo: page.mpo_matches, place: page.place_matches };
  const all = totals.county + totals.mpo + totals.place;
  const cut = page.hits.length < all;
  const limited = status?.partial ? "No county matches. City and MPO lists are pending."
    : !status?.place_count || !status.mpo_count ? "No matches in the available lists. Some places or MPOs are missing." : null;
  const said = all === 0 ? limited ?? "No matches." : cut ? `Showing ${page.hits.length} of ${plural(all, "match", "matches")}.` : `${plural(all, "match", "matches")}.`;
  counter.textContent = announce ?? (page.note ? `${said} ${page.note}` : said);
  results.replaceChildren();
  if (page.note) results.append(el("p", { class: "notice", text: page.note }));
  if (all === 0) {
    results.append(el("p", { class: "hint", text: limited ?? `Nothing matches "${text}". Each word you type must begin a word of the name or of its state.` }));
    return;
  }
  results.append(el("h2", { text: "Search results" }));
  for (const kind of ["county", "mpo", "place"] as const) {
    const group = page.hits.filter((h) => h.kind === kind);
    if (group.length === 0) continue;
    const list = el("ul", { class: "hit-list" });
    for (const h of group) {
      const already = kind === "county" && selected.has(h.id);
      const label = kind === "county" ? (already ? `${hitText(h)}, in the region` : `Add ${hitText(h)}`) : `Show the counties for ${hitText(h)}`;
      const b = el("button", { text: label, attrs: { type: "button" } });
      if (already) b.disabled = true;
      b.addEventListener("click", () => void choose(h));
      list.append(el("li", {}, b));
    }
    results.append(el("h3", { text: KIND_HEADING[kind] }), list);
    if (group.length < totals[kind]) {
      const order = kind === "mpo" ? "in name order" : (kind === "county" ? status?.population_year : status?.place_population_year) ? "largest population first" : "largest land area first";
      results.append(el("p", { class: "hint", text: `Showing ${group.length} of ${count(totals[kind])} ${KIND_PLURAL[kind]}, ${order}. Add a state, for example "${text.trim()}, Oregon", to narrow the list.` }));
    }
  }
}

function proposalRow(c: CountyMatchView, id: string, checked: boolean): [HTMLElement, HTMLInputElement] {
  const input = el("input", { attrs: { type: "checkbox", id } });
  input.checked = checked;
  const name = c.name ?? c.geoid;
  return [el("div", { class: "checkbox" }, input, el("label", { attrs: { for: id } }, el("strong", { text: name }), ` (${c.geoid}): ${c.reason}.`)), input];
}

async function choose(h: SearchHit): Promise<void> {
  const proposal = ++proposalSeq;
  if (h.kind === "county") {
    clearSearch();
    addCounties([h.id]);
    void map?.fitTo(selectionBounds());
    // The button just pressed is replaced, so keep focus on the search box.
    byId<HTMLInputElement>("search").focus();
    void runSearch(byId<HTMLInputElement>("search").value, `Added ${h.label}.`);
    return;
  }
  const box = byId("proposal");
  let x: ExpansionView;
  try {
    x = await call<ExpansionView>("picker_expand", { kind: h.kind, id: h.id });
  } catch (e) {
    if (proposal !== proposalSeq) return;
    box.hidden = false;
    box.replaceChildren(el("p", { class: "error", attrs: { role: "alert" }, text: String(e) }));
    return;
  }
  if (proposal !== proposalSeq) return;
  void map?.showOutline(x.outline);
  const what = h.kind === "mpo" ? "MPO" : "place";
  const heading = el("h2", { text: `Counties for ${x.name} (${what})`, attrs: { tabindex: "-1", id: "proposal-heading" } });
  const fieldset = el("fieldset", {}, el("legend", { text: "Choose the counties to add" }));
  const boxes: [HTMLInputElement, string][] = [];
  const offered = [...x.counties.map((c) => ({ c, checked: true })), ...x.left_out.filter((c) => c.can_add).map((c) => ({ c, checked: false }))];
  offered.forEach(({ c, checked }, i) => {
    const [row, input] = proposalRow(c, `proposal-${i}`, checked);
    boxes.push([input, c.geoid]);
    fieldset.append(row);
  });
  // A county code that is no longer in the county list is reported, not offered.
  const retired = x.left_out.filter((c) => !c.can_add);
  const retiredNote =
    retired.length > 0
      ? el("div", {}, el("p", { class: "hint", text: "Not offered, because the code is no longer a county:" }), el("ul", { class: "hint" }, ...retired.map((c) => el("li", { text: `${c.geoid}: ${c.reason}.` }))))
      : null;
  const problem = el("p", { class: "error", attrs: { role: "alert" } });
  const add = el("button", { class: "primary", text: "Add the checked counties", attrs: { type: "button" } });
  add.addEventListener("click", () => {
    const chosen = boxes.filter(([b]) => b.checked).map(([, g]) => g);
    if (chosen.length === 0) {
      // Say why nothing happened, and put focus where the fix is.
      problem.textContent = "No county is checked. Check at least one county, or select Close without adding.";
      boxes[0]?.[0].focus();
      return;
    }
    const regionName = selected.size === 0 ? (h.kind === "mpo" ? `${x.name} area` : x.name) : undefined;
    clearSearch();
    addCounties(chosen, regionName);
    void runSearch(byId<HTMLInputElement>("search").value, `Added ${plural(chosen.length, "county", "counties")} for ${x.name}.`);
    box.hidden = true;
    void map?.showOutline(null);
    void map?.fitTo(selectionBounds());
    byId("selection-heading").focus();
  });
  const close = el("button", { text: "Close without adding", attrs: { type: "button" } });
  close.addEventListener("click", () => {
    box.hidden = true;
    void map?.showOutline(null);
    byId<HTMLInputElement>("search").focus();
  });
  box.hidden = false;
  box.replaceChildren(heading, el("p", { class: "hint", text: x.method }), fieldset, retiredNote ?? "", problem, el("div", { class: "actions" }, add, close));
  if (x.outline) void map?.fitTo(bboxOf(x.outline));
  heading.focus();
}

function clearSearch(): void {
  ++searchSeq;
  ++proposalSeq;
  window.clearTimeout(searchTimer);
  byId<HTMLInputElement>("search").value = "";
  byId("search-results").replaceChildren();
  byId("proposal").hidden = true;
  byId("search-count").textContent = "";
  void map?.showOutline(null);
}

async function saveAndContinue(next: "data" | "run" = "data"): Promise<void> {
  if (saving || !selected.size) return;
  saving = true;
  byId<HTMLButtonElement>("continue").disabled = true;
  byId<HTMLButtonElement>("clear").disabled = true;
  byId<HTMLInputElement>("region-name").disabled = true;
  const err = byId("region-error");
  err.textContent = "";
  const field = byId<HTMLInputElement>("region-name");
  const counties = [...selected];
  try {
    // Also covers an immediate navigation click before the selection table arrives.
    const requested = field.value.trim();
    const name = requested || (await call<FactsView>("county_facts", { geoids: counties })).default_name;
    await call("region_set", { name, counties });
    field.value = name;
    if (!requested) nameEdited = false;
    dirty = false;
    savedName = name;
    location.hash = "#" + next;
  } catch (e) {
    err.textContent = `Could not save the study area. ${String(e)}`;
  } finally {
    saving = false;
    byId<HTMLButtonElement>("continue").disabled = !selected.size;
    byId<HTMLButtonElement>("clear").disabled = false;
    byId<HTMLInputElement>("region-name").disabled = false;
  }
}

export function initRegionScreen(): void {
  const search = byId<HTMLInputElement>("search");
  search.addEventListener("input", () => {
    ++searchSeq;
    ++proposalSeq;
    byId("search-results").replaceChildren();
    byId("proposal").hidden = true;
    void map?.showOutline(null);
    window.clearTimeout(searchTimer);
    searchTimer = window.setTimeout(() => void runSearch(search.value), 200);
  });
  search.addEventListener("keydown", (event) => {
    if (event.key === "Escape") clearSearch();
    if (event.key === "ArrowDown" || event.key === "Enter") {
      const first = byId("search-results").querySelector<HTMLButtonElement>("button:enabled");
      if (event.key === "ArrowDown") first?.focus();
      else first?.click();
    }
  });
  byId("region-name").addEventListener("input", () => { dirty = true; nameEdited = true; });
  for (const next of ["data", "run"] as const) {
    document.querySelector(`[data-screen="${next}"]`)?.addEventListener("click", (event) => {
      if (!dirty || byId("screen-region").hidden) return;
      event.preventDefault();
      if (selected.size) void saveAndContinue(next);
      else {
        byId("region-error").textContent = savedName ? `Choose a county to replace the saved study area, “${savedName}”.` : "Choose a county to continue.";
        search.focus();
      }
    });
  }
  const area = byId<HTMLSelectElement>("map-area");
  area.addEventListener("change", () => void map?.showArea(area.value));
  byId("map-reset").addEventListener("click", () => void map?.showArea(area.value));
  byId("map-fit").addEventListener("click", () => void map?.fitTo(selectionBounds()));
  byId("continue").addEventListener("click", () => void saveAndContinue());
  byId("clear").addEventListener("click", () => {
    selected.clear();
    dirty = true;
    clearSearch();
    nameEdited = false;
    byId<HTMLInputElement>("region-name").value = "";
    void renderSelection();
  });
  byId("selection-heading").setAttribute("tabindex", "-1");
  void renderSelection();
}

export function regionScreenShown(): void {
  map?.resize();
  if (!status?.loaded || status.partial) void loadPicker();
  else if (status.problems?.length) void offerMissingLists(status);
}
