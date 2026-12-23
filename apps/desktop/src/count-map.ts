// Review one observation role without mixing opposite movements or
// exposing a holdout on the ordinary traffic map or its PNG export.
import { CountOverlay, byMovement, signedError, siteWarnings, type CountFeature, type CountLayer, type Movement } from "./count-overlay";
import { count, el, fixed } from "./dom";
import { bboxOf } from "./map";
import type { ResultMap } from "./resultmap";

const MOVEMENTS: Record<Movement, string> = { AB: "A to B", BA: "B to A", total: "Two-way total" };

export async function reviewMap(map: ResultMap, layer: CountLayer, role: CountLayer["role"], opener: HTMLElement, converged: boolean): Promise<void> {
  const groups = byMovement(layer, role);
  const study = layer.features[0].properties;
  const overlay = new CountOverlay();
  const close = el("button", { text: "Back to counts", attrs: { type: "button", autofocus: "" } });
  const host = el("div", { class: "count-map-host" });
  const movement = el("select", { attrs: { id: "count-movement" } });
  for (const key of ["AB", "BA", "total"] as const) {
    const n = groups.get(key)?.length;
    if (n) movement.append(el("option", { text: MOVEMENTS[key] + " (" + count(n) + ")", attrs: { value: key } }));
  }
  const locations = el("select", { attrs: { id: "count-location" } });
  const fit = el("button", { text: "Fit all", attrs: { type: "button" } });
  const detail = el("div", { class: "count-detail", attrs: { role: "status" } });
  const title = (role === "holdout" ? "Holdout" : "Calibration") + " · Weekday traffic differences";
  const dialog = el("dialog", { class: "count-map", attrs: { "aria-labelledby": "count-map-title" } },
    el("div", { class: "count-map-heading" }, el("h2", { text: title, attrs: { id: "count-map-title" } }), close),
    el("p", { class: "hint" }, el("strong", { text: layer.region.name }),
      " · Seed " + study.seed + (study.adjusted ? " · Adjusted constants" : " · Borrowed constants") + " · Uncalibrated",
      !converged && el("strong", { text: " · Convergence not demonstrated" })),
    el("p", { class: "hint", text: count(layer.matched) + " of " + count(layer.submitted) +
      " observations matched. Differences are modeled minus counted vehicles per weekday." }),
    el("div", { class: "count-map-tools" },
      el("label", { text: "Movement", attrs: { for: "count-movement" } }), movement,
      el("label", { text: "Site", attrs: { for: "count-location" } }), locations, fit),
    el("div", { class: "count-map-body" }, host, el("section", { class: "count-map-key" },
      el("h3", { text: "Vehicles per weekday" }),
      el("div", { class: "count-legend" },
        el("span", { class: "under", text: "− Below count" }),
        el("span", { class: "over", text: "+ Above count" }),
        el("span", { class: "equal", text: "0 Equal" })),
      detail,
      el("p", { class: "hint", text: "Arrows show travel along a road segment. A double arrow covers both directions. The exact counter location is unknown." }),
      el("details", {}, el("summary", { text: "Reading the map" }),
        el("p", { class: "hint", text: "A and B are link endpoints. A to B can run in different compass directions on different roads. Nearby labels may be hidden. Choose any matched site from the list to zoom in." })),
    )),
    el("p", { class: "hint", text: "Roads " + layer.attribution + " · Open Database License · openstreetmap.org/copyright. Zones from US Census TIGER/Line. Check observation rights before sharing." }),
  );

  function show(feature: CountFeature | null): void {
    overlay.selected = feature;
    locations.value = String(feature ? overlay.features.indexOf(feature) : -1);
    const targets = feature ? [feature] : overlay.features;
    const box = bboxOf({ type: "FeatureCollection", features: targets });
    if (box) map.zoomTo(box);
    map.refreshCounts();
    if (!feature) {
      detail.replaceChildren(el("p", { text: "Select an arrow or choose a site. The list starts with the largest absolute differences." }));
      return;
    }
    const p = feature.properties;
    const nodes = p.direction === "BA" ? [p.b_node, p.a_node] : [p.a_node, p.b_node];
    const direction = nodes.join(p.direction === "total" ? " ↔ " : " → ");
    const volume = p.modeled > 0 && p.modeled < 0.05 ? "under 0.1" : fixed(p.modeled, 1);
    detail.replaceChildren(
      el("h3", { text: p.site + " · " + (p.road_name || p.road_ref || "Unnamed road") }),
      el("dl", {},
        el("dt", { text: "Counted" }), el("dd", { text: count(p.weekday_vehicles) }),
        el("dt", { text: "Model" }), el("dd", { text: volume }),
        el("dt", { text: "Difference" }), el("dd", { text: signedError(p.difference) })),
      el("p", { class: "hint", text: "Link " + p.link_id + " · " + direction }),
      el("p", { class: "hint", text: p.date + " · " + p.source }),
      ...siteWarnings(p).map(text => el("p", { class: "hint", text })),
    );
  }

  function filter(): void {
    overlay.features = groups.get(movement.value as Movement)!;
    locations.replaceChildren(el("option", { text: "All matched sites", attrs: { value: "-1" } }));
    overlay.features.forEach(({ properties: p }, i) => locations.append(
      el("option", { text: p.site + " · " + signedError(p.difference) + " · Link " + p.link_id, attrs: { value: String(i) } })));
    show(null);
  }

  document.body.append(dialog);
  const stop = new AbortController();
  let restore: (() => void) | undefined;
  const dismiss = () => {
    stop.abort();
    restore?.();
    dialog.remove();
    if (opener.isConnected) opener.focus();
  };
  try {
    dialog.addEventListener("close", dismiss, { once: true });
    close.addEventListener("click", () => dialog.close());
    window.addEventListener("hashchange", () => dialog.close(), { signal: stop.signal });
    dialog.showModal();
    restore = await map.reviewCounts(host, overlay);
    if (!dialog.open) {
      restore();
      return;
    }
    movement.addEventListener("change", filter);
    fit.addEventListener("click", () => show(null));
    locations.addEventListener("change", () => show(overlay.features[Number(locations.value)] ?? null));
    overlay.onPick = show;
    filter();
  } catch (e) {
    dismiss();
    throw e;
  }
}
