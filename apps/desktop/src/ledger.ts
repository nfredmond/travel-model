// The parity ledger as tables. It is shown on the about page and in the
// results screen's "About this model" view. All text is inserted with
// textContent, never as HTML.

import { call } from "./api";
import { count, el } from "./dom";

type Align = "left" | "right" | "center" | null;

export interface LedgerSection {
  source: string;
  headers: string[];
  align: Align[];
  rows: string[][];
}

export interface Ledger {
  embedded: boolean;
  paragraphs: string[];
  sections: { source: string; comparisons: number }[];
  comparisons: number;
}

interface LedgerPage {
  total: number;
  page_size: number;
  sections: LedgerSection[];
}

/** Append text, showing `backtick` spans as code, as the Markdown source intends. */
export function appendInline(parent: HTMLElement, text: string): void {
  text.split("`").forEach((part, i) => {
    if (part === "") return;
    if (i % 2 === 1) parent.append(el("code", { text: part }));
    else parent.append(document.createTextNode(part));
  });
}

function renderSection(section: LedgerSection, id: string): HTMLElement {
  // A focusable, labelled scroll region lets keyboard users scroll a wide table.
  const region = el("div", { class: "table-scroll", attrs: { tabindex: "0", role: "region", "aria-labelledby": id } });
  const table = el("table");
  table.append(el("caption", { text: section.source, attrs: { id } }));
  const alignClass = (col: number): string | undefined => {
    const a = section.align[col];
    return a ? `align-${a}` : undefined;
  };
  const headRow = el("tr");
  section.headers.forEach((header, col) => {
    const th = el("th", { class: alignClass(col), attrs: { scope: "col" } });
    appendInline(th, header);
    headRow.append(th);
  });
  table.append(el("thead", {}, headRow));
  const body = el("tbody");
  for (const row of section.rows) {
    const tr = el("tr");
    row.forEach((cell, col) => {
      const td = el("td", { class: alignClass(col) });
      appendInline(td, cell);
      tr.append(td);
    });
    body.append(tr);
  }
  table.append(body);
  region.append(table);
  return region;
}

/** Draws the ledger into `target`. `prefix` keeps caption IDs unique when the ledger is on two screens. */
export function renderLedger(target: HTMLElement, ledger: Ledger, prefix: string): void {
  target.replaceChildren();
  if (ledger.comparisons === 0) {
    target.append(el("p", { text: "No comparisons recorded yet." }));
    return;
  }
  const source = el("p", { class: "ledger-source" });
  appendInline(source, "From `docs/parity-ledger.md`, embedded when this build was made.");
  target.append(source);
  for (const paragraph of ledger.paragraphs) {
    const p = el("p");
    appendInline(p, paragraph);
    target.append(p);
  }
  target.append(el("details", { class: "ledger-guide" },
    el("summary", { text: "How to read a comparison" }),
    el("p", {}, "Each row covers one test case. The ", el("strong", { text: "Values" }),
      " column shows how many items the test checked. ", el("strong", { text: "Outside" }),
      " shows how many missed the criterion. A pass means the result met that row’s criterion, which may allow a small numerical difference."),
    el("p", { text: "For example, the optional method for reducing random variation produced the same travel mode choices as ActivitySim in both test runs. The two math libraries rounded some intermediate values differently. The choice tests do not establish that every intermediate value matched exactly." }),
  ));
  const filter = el("select", { attrs: { id: `${prefix}-source` } },
    el("option", { text: "All sources", attrs: { value: "" } }));
  for (const section of ledger.sections) {
    filter.append(el("option", {
      text: `${section.source} (${count(section.comparisons)})`,
      attrs: { value: section.source },
    }));
  }
  const input = el("input", { attrs: {
    id: `${prefix}-search`, type: "search", maxlength: "160",
    placeholder: "Try school location or shortest path",
  } });
  const form = el("form", { class: "ledger-search", attrs: { role: "search", "aria-label": "Engine comparisons" } },
    el("label", {}, "Source tool", filter),
    el("label", {}, "Search comparisons", input),
    el("button", { text: "Search", class: "primary", attrs: { type: "submit" } }),
  );
  const status = el("p", { class: "hint", attrs: { role: "status" } });
  const results = el("div");
  const previous = el("button", { text: "Previous", attrs: { type: "button" } });
  const next = el("button", { text: "Next", attrs: { type: "button" } });
  const reset = el("button", { text: "Clear search", attrs: { type: "button" } });
  target.append(form, el("div", { class: "ledger-pages" }, status, previous, next, reset), results);
  let request = 0;
  let start = 0;
  let pageSize = 0;
  let query = "";
  async function page(offset: number): Promise<void> {
    const ticket = ++request;
    previous.disabled = next.disabled = true;
    reset.hidden = !query && !filter.value && !input.value;
    results.setAttribute("aria-busy", "true");
    status.textContent = "Reading comparisons…";
    try {
      const data = await call<LedgerPage>("ledger_page", { source: filter.value, query, offset });
      if (request !== ticket) return;
      start = offset;
      pageSize = data.page_size;
      const end = Math.min(offset + pageSize, data.total);
      status.textContent = data.total === 0
        ? "No comparisons match. Try a different source or search term."
        : `${count(offset + 1)}–${count(end)} of ${count(data.total)} comparisons`;
      previous.disabled = offset === 0;
      next.disabled = end >= data.total;
      previous.hidden = next.hidden = data.total <= pageSize;
      results.replaceChildren(...data.sections.map((section, i) =>
        renderSection(section, `${prefix}-caption-${i}`)));
    } catch (error) {
      if (request !== ticket) return;
      results.replaceChildren();
      status.textContent = `Could not read comparisons. ${String(error)}`;
    } finally {
      if (request === ticket) results.removeAttribute("aria-busy");
    }
  }
  function search(): void {
    query = input.value.trim();
    void page(0);
  }
  form.addEventListener("submit", (event) => { event.preventDefault(); search(); });
  filter.addEventListener("change", search);
  input.addEventListener("input", () => {
    reset.hidden = !input.value && !filter.value && !query;
    if (!input.value && query) search();
  });
  reset.addEventListener("click", () => {
    filter.value = input.value = "";
    search();
    input.focus();
  });
  previous.addEventListener("click", () => void page(Math.max(0, start - pageSize)));
  next.addEventListener("click", () => void page(start + pageSize));
  void page(0);
}
