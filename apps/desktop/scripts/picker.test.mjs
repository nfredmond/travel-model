import assert from "node:assert/strict";
import test from "node:test";
import { earlyBoundaryCheck, pausePicker, prioritizeBoundaries, visibleDataReport } from "../src/api.ts";
import { downloadSize } from "../src/dom.ts";

// Exercise the same command bridge as the desktop, supplying the job that
// exists when a planner moves on to Data or Run.
async function simulate(replies) {
  const calls = [];
  let notices = 0;
  const previous = globalThis.window;
  globalThis.window = { __TAURI__: { core: { invoke: async (command, { cmd }) => {
    assert.equal(command, "api");
    calls.push(cmd);
    assert.ok(replies.length, "unexpected additional command");
    return replies.shift();
  } } } };
  try {
    await pausePicker(() => { notices++; });
    assert.equal(replies.length, 0);
    return { calls, notices };
  } finally {
    if (previous === undefined) delete globalThis.window;
    else globalThis.window = previous;
  }
}

test("no pause notice or polling when no picker task needs to yield", async () => {
  assert.deepEqual(await simulate([{ cancelled: false }]), { calls: ["picker_pause"], notices: 0 });
});

test("wait for the picker to release the cache before opening a new task", async () => {
  assert.deepEqual(await simulate([
    { cancelled: true },
    { job: { kind: "picker", state: "running" } },
    { job: { kind: "picker", state: "cancelled" } },
  ]), { calls: ["picker_pause", "job_status", "job_status"], notices: 1 });
});

test("a new task or closed picker receives no cancellation or further polling", async () => {
  for (const job of [null, ...["fetch", "run", "plan"].map(kind => ({ kind, state: "running" }))]) {
    assert.deepEqual(await simulate([{ cancelled: true }, { job }]), {
      calls: ["picker_pause", "job_status"], notices: 1,
    });
  }
});

const region = { name: "Study", counties: ["06057"] };
const other = { name: "Study", counties: ["06061"] };
const job = { kind: "plan", state: "running", id: 42, region, steps: [{ id: "tiger-bg", state: "to_download" }] };
const check = { offline: false, job, region, zone_preview: null };

test("a restarted check hides the interrupted report until the replacement arrives", () => {
  const report = { region, offline: false, complete: false };
  for (const kind of ["plan", "fetch"]) {
    assert.equal(visibleDataReport({ ...check, report, job: { ...job, kind } }), null);
  }
  const stopped = { ...check, job: { ...job, state: "cancelled" }, report };
  assert.equal(visibleDataReport(stopped), report);
  const ready = { ...report, complete: true };
  assert.equal(visibleDataReport({ ...check, job: null, report: ready }), ready);
  assert.equal(visibleDataReport({ ...check, report: ready, region: other }), null);
  assert.equal(visibleDataReport({ ...check, report: ready, offline: true }), null);
});

test("missing sizes never promise a zero-byte download or an exact partial total", () => {
  const known = { known_bytes: 32500, unknown_sizes: 0, size_probe_failures: 0, not_sized_steps: [],
    complete: true, range_read_files: 0, to_download: [{ is_listing: false }] };
  assert.equal(downloadSize(known), "33 KB");
  for (const change of [{ unknown_sizes: 1 }, { size_probe_failures: 1 }, { not_sized_steps: ["Transit"] },
    { complete: false }, { range_read_files: 1 }, { to_download: [{ is_listing: true }] }]) {
    assert.equal(downloadSize({ ...known, ...change }), "at least 32 KB");
    assert.equal(downloadSize({ ...known, ...change, known_bytes: 0 }), "size unknown");
  }
  assert.equal(downloadSize({ ...known, known_bytes: 0 }), "size unknown");
  for (const [known_bytes, lowerBound] of [
    [981, "981 bytes"], [999999, "999 KB"], [1999999, "1.9 MB"], [1099999999, "1.09 GB"],
  ]) {
    assert.equal(downloadSize({ ...known, unknown_sizes: 1, known_bytes }), "at least " + lowerBound);
  }
});

test("an early estimate requires this region's active online check and missing boundaries", () => {
  assert.ok(earlyBoundaryCheck(check));
  for (const change of [{ offline: true }, { job: null }, { region: other }, { region: null }, { zone_preview: { zones: 10 } }]) {
    assert.equal(earlyBoundaryCheck({ ...check, ...change }), false);
  }
  for (const change of [
    { state: "done" }, { kind: "fetch" }, { kind: "picker" }, { kind: "run" },
    { steps: [] }, { steps: [{ id: "osm", state: "to_download" }] },
    ...["failed", "ready", "waiting", "running"].map(state => ({ steps: [{ id: "tiger-bg", state }] })),
  ]) assert.equal(earlyBoundaryCheck({ ...check, job: { ...job, ...change } }), false);
});

test("only a matching, released check leads to the requested boundary download", async () => {
  const previous = globalThis.window;
  const done = { ...job, state: "cancelled" };
  try {
    for (const result of [done, { ...done, state: "done" }, null, { ...done, state: "failed" },
      { ...done, region: other }, { ...done, id: 43 }, { ...done, kind: "run" }]) {
      const calls = [];
      const jobs = [job, result];
      globalThis.window = { __TAURI__: { core: { invoke: async (_, { cmd, args }) => {
        calls.push(cmd);
        if (cmd === "job_status") return { job: jobs.shift() };
        assert.deepEqual(args, { check_id: 42, region });
        return {};
      } } } };
      const expected = ["data_prioritize_zones", "job_status", "job_status"];
      if (result === done || result?.state === "done") {
        await prioritizeBoundaries(check);
        expected.push("data_fetch_zones");
      } else await assert.rejects(prioritizeBoundaries(check));
      assert.deepEqual(calls, expected);
    }
  } finally {
    if (previous === undefined) delete globalThis.window;
    else globalThis.window = previous;
  }
});
