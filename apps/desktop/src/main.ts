// The app shell: navigation between the four screens (pick a region, review
// the data found, run the model, results) and the about page with the
// parity ledger. All text is inserted with textContent, never as HTML.

import { call } from "./api";
import { dataScreenShown, initDataScreen } from "./data";
import { byId } from "./dom";
import { renderLedger, type Ledger } from "./ledger";
import { initRegionScreen, regionScreenShown } from "./region";
import { initResultsScreen, resultsScreenShown, setAppInfo } from "./results";
import { initRunScreen, runScreenShown } from "./run";

interface AppInfo {
  name: string;
  version: string;
  mode: "desktop" | "browser";
  ledger: Ledger;
  cache_dir: string;
  state_dir: string;
  runs_dir: string;
  has_third_party_notices: boolean;
}

const SCREENS = ["region", "data", "run", "results", "about"] as const;
type Screen = (typeof SCREENS)[number];
const TITLES: Record<Screen, string> = {
  region: "Choose a study area",
  data: "Review public data",
  run: "Run the model",
  results: "Results",
  about: "About this app",
};

function currentScreen(): Screen {
  const h = location.hash.replace("#", "");
  return (SCREENS as readonly string[]).includes(h) ? (h as Screen) : "region";
}

let first = true;
let pendingLedger: Ledger | undefined;

function showLedger(): void {
  if (!pendingLedger || currentScreen() !== "about") return;
  renderLedger(byId("ledger"), pendingLedger, "ledger");
  pendingLedger = undefined;
}

function show(): void {
  const screen = currentScreen();
  for (const s of SCREENS) byId(`screen-${s}`).hidden = s !== screen;
  for (const a of document.querySelectorAll<HTMLAnchorElement>("[data-screen]")) {
    if (a.dataset.screen === screen) a.setAttribute("aria-current", "page");
    else a.removeAttribute("aria-current");
  }
  document.title = `${TITLES[screen]}: Travel Model`;
  // Move focus to the new screen's heading so screen readers announce it,
  // except on first load, when focus stays at the top of the page.
  if (!first) {
    window.scrollTo(0, 0);
    byId(`${screen}-heading`).focus({ preventScroll: true });
  }
  first = false;
  if (screen === "region") regionScreenShown();
  if (screen === "data") void dataScreenShown();
  if (screen === "run") void runScreenShown();
  if (screen === "results") void resultsScreenShown();
  if (screen === "about") showLedger();
}

async function loadAbout(): Promise<void> {
  try {
    const info = await call<AppInfo>("app_info");
    byId("app-version").textContent = info.version;
    byId("cache-dir").textContent = `Downloaded public data is kept in ${info.cache_dir}. Model runs are kept in ${info.runs_dir}. Settings and the chosen region are kept in ${info.state_dir}.`;
    pendingLedger = info.ledger;
    showLedger();
    setAppInfo(info.ledger, info.version);
    if (info.mode === "browser") {
      const note = byId("mode-note");
      note.hidden = false;
      note.textContent = "This browser tab connects to the local app on this computer. Closing the tab leaves the app running. To stop it, close the travel-model process in Task Manager.";
    }
    const notices = byId<HTMLDetailsElement>("notices");
    if (!info.has_third_party_notices) {
      byId("notices-text").textContent = "The license notices were not embedded in this build. They are in the repository at licenses/MapLibre-GL-JS-and-npm-dependencies.txt.";
    } else {
      // The text is about 60 KB, so it is fetched the first time the section opens.
      let loaded = false;
      notices.addEventListener("toggle", () => {
        if (!notices.open || loaded) return;
        loaded = true;
        void call<{ text: string }>("third_party_notices")
          .then((n) => (byId("notices-text").textContent = n.text))
          .catch((e) => {
            loaded = false;
            byId("notices-text").textContent = `The notices could not be read: ${String(e)}`;
          });
      });
    }
  } catch (e) {
    // Nothing works without the app's answer (another copy holds the data
    // folder, or the page lost its session key), so say so on every screen.
    byId("app-error").textContent = String(e).replace(/^Error: /, "");
    byId("load-error").textContent = `Could not read app information: ${String(e)}`;
  }
}

function main(): void {
  window.addEventListener("hashchange", show);
  initRegionScreen();
  initDataScreen();
  initRunScreen();
  initResultsScreen();
  show();
  void loadAbout();
}

main();

export {};
