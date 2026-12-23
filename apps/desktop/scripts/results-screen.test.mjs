import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { createServer } from "vite";

// Run the real results screen against a small stand-in for the page. Only
// the parts of the document that the screen touches while opening a study exist.
class Element {
  constructor(tag = "") { this.tagName = tag; this.nodes = []; this.attributes = {}; this.hidden = false; this.style = {}; this.dataset = {}; }
  append(...nodes) { this.nodes.push(...nodes); }
  replaceChildren(...nodes) { this.nodes = nodes; }
  setAttribute(name, value) {
    this.attributes[name] = value;
    if (name === "id") page.set(value, this);
    if (name === "hidden") this.hidden = true;
  }
  addEventListener() {}
  get textContent() { return this.nodes.map(n => typeof n === "string" ? n : n.textContent).join(""); }
  set textContent(text) { this.nodes = text ? [text] : []; }
}
const page = new Map();
const byId = id => {
  if (!page.has(id)) page.set(id, new Element());
  return page.get(id);
};

function study(dir, name) {
  return {
    dir, options: [], model_status: "Uncalibrated", integrity: { verified: true, files: 44, results_sha256: "a".repeat(64) },
    run: { seed: 1 },
    summary: { region: { name }, convergence: { converged: false, iterations: [{ iteration: 1 }] } },
  };
}

test("the results screen refuses a summary without its iterations and hides the earlier study", async () => {
  const studies = { complete: study("complete", "First County"), partial: study("partial", "Second County") };
  delete studies.partial.summary.convergence.iterations;
  const saved = Object.fromEntries(["window", "document", "sessionStorage"].map(k => [k, Object.getOwnPropertyDescriptor(globalThis, k)]));
  const define = (key, value) => Object.defineProperty(globalThis, key, { value, configurable: true, writable: true });
  define("document", { getElementById: byId, createElement: tag => new Element(tag), createTextNode: text => text });
  define("sessionStorage", { getItem: () => null, setItem() {} });
  define("window", { __TAURI__: { core: { invoke: async (_, { cmd, args }) => {
    if (cmd !== "run_results") throw new Error("unexpected command " + cmd);
    return structuredClone(studies[args.dir]);
  } } } });
  const vite = await createServer({
    root: fileURLToPath(new URL("..", import.meta.url)), configFile: false, logLevel: "error",
    appType: "custom", server: { middlewareMode: true, hmr: false, ws: false, watch: null }, optimizeDeps: { noDiscovery: true },
  });
  try {
    const { initResultsScreen, openResults, resultsScreenShown } = await vite.ssrLoadModule("/src/results.ts");
    initResultsScreen();
    openResults("complete");
    await resultsScreenShown();
    assert.equal(byId("results-body").hidden, false);
    assert.match(byId("results-run").textContent, /First County/);
    assert.equal(byId("results-error").textContent, "");

    openResults("partial");
    await resultsScreenShown();
    assert.match(byId("results-error").textContent, /no record of the run's iterations/);
    assert.match(byId("results-empty").textContent, /No results are shown/);
    assert.equal(byId("results-body").hidden, true);
  } finally {
    await vite.close();
    for (const [key, value] of Object.entries(saved)) {
      if (value) Object.defineProperty(globalThis, key, value);
      else delete globalThis[key];
    }
  }
});
