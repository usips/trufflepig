import { afterEach, it } from "node:test";
import assert from "node:assert/strict";
import { createBoardReader } from "../board_reader.js";
import { createBoardRouting, routeFromLocation } from "../board_routing.js";
import { createBoardDom } from "../board_dom.js";
import { installDomShim, resetDomShim } from "./support/dom_shim.mjs";

installDomShim();
afterEach(() => resetDomShim());

function harness({ ordinalTasks = false, planId = "P7", serverNow = Math.floor(Date.now() / 1000), doneReply } = {}) {
  const calls = [], state = { watermark: "40", clockOffsetMs: 0 };
  const cursor = { seq: "9007199254741000", id: `${planId}.1` };
  const plan = { plan: { id: planId }, revision: { id: `${planId}@1` }, server_now: serverNow,
    task_ceiling: { plan: planId, ordinal: 120 }, through: "39" };
  let renderedPlans = 0;
  const board = async (op, _, project) => {
    calls.push({ op, project });
    let data;
    if (op.op === "show") data = op.target.includes(".")
      ? { task: { id: op.target }, current_claim: null, claim_history: [], entries: [], commits: [],
          open_questions: 0, server_now: serverNow, claim_ttl_secs: 7_200 }
      : plan;
    else if (op.op === "tasks" && ordinalTasks) {
      const after = op.after == null ? 0 : Number(/^(?:P[1-9]\d*)\.([1-9]\d*)$/.exec(op.after)?.[1]);
      data = { tasks: Array.from({ length: 50 }, (_, index) => ({ id: `${planId}.${after + index + 1}` })),
        ceiling: op.ceiling || plan.task_ceiling, through: op.through || "40" };
    } else if (op.op === "tasks") data = {
      tasks: [{ id: `${planId}.1`, column: "done", done_at: serverNow }],
      next_before: null, server_now: serverNow,
    };
    else if (op.op === "done_tasks") data = doneReply ? await doneReply(op, calls) : {
      tasks: op.period === "undated" ? [{ id: `${planId}.1`, column: "done", done_at: serverNow }]
        : op.period === null ? [] : [{ id: `${planId}.1`, column: "done", done_at: op.period.start + 1 }],
      next_before: op.period === "undated" && !op.before ? cursor : null, server_now: serverNow,
    };
    else if (op.op === "projects") data = { projects: [] };
    else if (op.op === "claims") data = { claims: [] };
    else throw new Error(`Unexpected operation ${op.op}`);
    return { data, seq: "40", warnings: [] };
  };
  const reader = createBoardReader({
    state, board, dom: { planId: ref => /^P\d+/.exec(ref)?.[0] }, apiVersion: 13,
    views: {
      renderDone: (data, route) => ({ data, route, offset: state.clockOffsetMs }),
      renderPlan: (_, __, data, route) => ({ data, route, offset: state.clockOffsetMs }),
    },
    jsonFetch: async () => { renderedPlans++; return { api: 13, html: "", headings: [], snapshot_seq: "40" }; },
    readOp: (op, fields = {}) => ({ op, ...fields }), snapshotSeq: reply => reply.seq ?? null,
    minimumSeq: () => "40", parseBoardJson: JSON.parse, queryFilters: () => ({}),
  });
  return { calls, cursor, reader, renderedPlans: () => renderedPlans, state };
}

function periodFor(month) {
  const [year, value] = month.split("-").map(Number);
  const start = new Date(year, value - 1, 1), end = new Date(year, value, 1);
  return { start: start.getTime() / 1000, end: end.getTime() / 1000 };
}

it("board_done_reader_keeps_global_project_scope_and_undated_cursor", async () => {
  const { calls, reader, cursor } = harness();
  const first = await reader.fetchRoute({ view: "done", month: "undated", project: "W1" }, undefined, false);
  const done = calls.find(call => call.op.op === "done_tasks");
  assert.equal(done.op.plan, null);
  assert.equal(done.op.period, "undated");
  assert.equal(done.op.scope, "all");
  assert.equal(done.op.limit, 50);
  assert.equal(done.project, "W1");
  assert.equal(done.op.before, null);
  assert.deepEqual(first.page.data.next_before, cursor);
  await reader.fetchRoute({ view: "done", month: "undated", project: "W1", before: JSON.stringify(cursor) },
    undefined, false);
  assert.deepEqual(calls.filter(call => call.op.op === "done_tasks")[1].op.before, cursor);

  const unscoped = harness();
  await unscoped.reader.fetchRoute({ view: "done", month: "undated", project: "unscoped" }, undefined, false);
  const unscopedRead = unscoped.calls.find(call => call.op.op === "done_tasks");
  assert.equal(unscopedRead.op.scope, "unscoped");
  assert.equal(unscopedRead.project, undefined);
});

it("plan_done_reads_ignore_the_project_selector_and_skip_plan_markup", async () => {
  const { calls, reader, renderedPlans } = harness();
  await reader.fetchRoute({ view: "plan", ref: "P7", tab: "done", month: "undated", project: "W99" },
    undefined, false);
  const done = calls.find(call => call.op.op === "done_tasks");
  assert.equal(done.op.plan, "P7");
  assert.equal(done.op.scope, "all");
  assert.equal(done.op.period, "undated");
  assert.equal(done.project, undefined);
  assert.equal(renderedPlans(), 0);
});

it("done_month_pages_follow_opaque_cursors_and_deduplicate_busy_months", async () => {
  const cursors = [{ opaque: "first" }, { opaque: "second" }], calls = [];
  const serverNow = Math.floor(Date.now() / 1000);
  const pageTasks = start => Array.from({ length: 200 }, (_, index) => ({ id: `P7.${start + index}` }));
  const { reader, calls: readCalls } = harness({ serverNow, doneReply: async op => {
    calls.push(op);
    if (calls.length === 1) return { tasks: pageTasks(1), next_before: cursors[0], server_now: serverNow };
    if (calls.length === 2) return { tasks: pageTasks(200), next_before: cursors[1], server_now: serverNow };
    return { tasks: [{ id: "P7.400" }], next_before: null, server_now: serverNow };
  } });
  const result = await reader.fetchRoute({ view: "done", month: "2024-10" }, undefined, false);
  assert.equal(calls.length, 3);
  assert.deepEqual(calls.map(call => call.period), Array(3).fill(periodFor("2024-10")));
  assert.deepEqual(calls.map(call => call.before), [null, cursors[0], cursors[1]]);
  assert.ok(calls.every(call => call.limit === 200 && call.plan === null));
  assert.equal(result.page.data.month, "2024-10");
  assert.equal(result.page.data.tasks.length, 400);
  assert.equal(result.page.data.next_before, null);
  assert.equal(result.page.data.omitted, 0);
  assert.equal(readCalls.filter(call => call.op.op === "done_tasks").length, 3);
});

it("explicit_earlier_months_stay_fixed_even_when_empty", async () => {
  const serverNow = Math.floor(new Date(2026, 5, 10).getTime() / 1000);
  const { calls, reader } = harness({ serverNow, doneReply: async () => ({ tasks: [], server_now: serverNow }) });
  const result = await reader.fetchRoute({ view: "done", month: "2020-02" }, undefined, false);
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0].op.period, periodFor("2020-02"));
  assert.equal(result.page.data.month, "2020-02");
  assert.deepEqual(result.page.data.tasks, []);
});

it("december_9999_uses_january_10000_as_its_exclusive_period_end", async () => {
  const { calls, reader } = harness();
  await reader.fetchRoute({ view: "done", month: "9999-12" }, undefined, false);
  const start = new Date(0), end = new Date(0);
  start.setFullYear(9999, 11, 1); start.setHours(0, 0, 0, 0);
  end.setFullYear(10000, 0, 1); end.setHours(0, 0, 0, 0);
  assert.deepEqual(calls[0].op.period, { start: start.getTime() / 1000, end: end.getTime() / 1000 });
  assert.ok(calls[0].op.period.end > calls[0].op.period.start);
});

it("bare_done_corrects_the_first_month_once_from_server_clock", async () => {
  const realNow = Date.now, localNow = new Date(2026, 0, 1, 0, 0).getTime();
  const serverNow = Math.floor(new Date(2025, 11, 31, 23, 59, 59).getTime() / 1000);
  Date.now = () => localNow;
  try {
    const { calls, reader, state } = harness({ serverNow, doneReply: async op => ({
      tasks: op.period.start === periodFor("2025-12").start ? [{ id: "P7.9", done_at: serverNow }] : [],
      server_now: serverNow,
    }) });
    const result = await reader.fetchRoute({ view: "done" }, undefined, false);
    assert.deepEqual(calls.map(call => call.op.period), [periodFor("2026-01"), periodFor("2025-12")]);
    assert.equal(result.page.data.month, "2025-12");
    assert.equal(state.clockOffsetMs, serverNow * 1000 - localNow);
  } finally { Date.now = realNow; }
});

it("empty_bare_month_falls_back_to_latest_done_month_once", async () => {
  const realNow = Date.now, localNow = new Date(2026, 3, 15, 12).getTime();
  const serverNow = Math.floor(localNow / 1000), latestDoneAt = Math.floor(new Date(2025, 10, 29, 20).getTime() / 1000);
  Date.now = () => localNow;
  try {
    const { calls, reader } = harness({ serverNow, doneReply: async op => op.period === null
      ? { tasks: [{ id: "P7.4", done_at: latestDoneAt }], server_now: serverNow }
      : op.period.start === periodFor("2025-11").start
        ? { tasks: [{ id: "P7.4", done_at: latestDoneAt }], server_now: serverNow }
        : { tasks: [], server_now: serverNow } });
    const result = await reader.fetchRoute({ view: "done", project: "W1" }, undefined, false);
    const reads = calls.filter(call => call.op.op === "done_tasks");
    assert.equal(reads.length, 3);
    assert.deepEqual(reads.map(call => call.op.period), [periodFor("2026-04"), null, periodFor("2025-11")]);
    assert.ok(reads.every(call => call.op.scope === "all" && call.project === "W1"));
    assert.equal(reads[1].op.limit, 1);
    assert.equal(result.page.data.month, "2025-11");
    assert.equal(result.page.data.tasks[0].id, "P7.4");
  } finally { Date.now = realNow; }
});

it("done_day_uses_local_half_open_date_bounds_and_ignores_invalid_days", async () => {
  const serverNow = Math.floor(Date.now() / 1000);
  const { calls, reader } = harness({ serverNow });
  const valid = await reader.fetchRoute({ view: "done", month: "2026-03", day: "2026-03-15" }, undefined, false);
  const start = new Date(2026, 2, 15), end = new Date(2026, 2, 16);
  assert.deepEqual(calls[0].op.period, { start: start.getTime() / 1000, end: end.getTime() / 1000 });
  assert.equal(valid.page.data.month, "2026-03");
  assert.equal(valid.page.data.day, "2026-03-15");

  const invalid = await reader.fetchRoute({ view: "done", month: "2026-03", day: "2026-02-30" }, undefined, false);
  assert.deepEqual(calls[1].op.period, periodFor("2026-03"));
  assert.equal(invalid.page.data.day, null);
});

it("invalid_month_recovers_to_corrected_current_month_and_ignores_before", async () => {
  const realNow = Date.now, localNow = new Date(2026, 4, 2, 9).getTime();
  Date.now = () => localNow;
  try {
    const serverNow = Math.floor(localNow / 1000);
    const { calls, reader } = harness({ serverNow });
    const result = await reader.fetchRoute({ view: "done", month: "2026-13", before: "{not-json" }, undefined, false);
    assert.equal(calls.length, 1);
    assert.deepEqual(calls[0].op.period, periodFor("2026-05"));
    assert.equal(calls[0].op.before, null);
    assert.equal(result.page.data.month, "2026-05");
  } finally { Date.now = realNow; }
});

it("done_month_rejects_a_repeated_cursor_instead_of_looping", async () => {
  const cursor = { opaque: "same" };
  const { calls, reader } = harness({ doneReply: async op => ({ tasks: [], next_before: cursor }) });
  await assert.rejects(reader.fetchRoute({ view: "done", month: "2026-01" }, undefined, false), /repeated a Done cursor/);
  assert.equal(calls.filter(call => call.op.op === "done_tasks").length, 2);
});

it("done_month_paging_stops_when_navigation_aborts_the_signal", async () => {
  const controller = new AbortController(), cursor = { opaque: "next" };
  const { calls, reader } = harness({ doneReply: async () => {
    controller.abort(); return { tasks: [], next_before: cursor };
  } });
  await assert.rejects(reader.fetchRoute({ view: "done", month: "2026-01" }, controller.signal, false),
    error => error.name === "AbortError");
  assert.equal(calls.filter(call => call.op.op === "done_tasks").length, 1);
});

it("route_parser_keeps_calendar_month_day_and_undated_cursor_fields", () => {
  const previous = globalThis.location;
  try {
    globalThis.location = { hash: "#/done?month=undated&day=2026-04-03&before=%7B%22id%22%3A%22P7.2%22%7D", search: "" };
    const route = routeFromLocation();
    assert.equal(route.view, "done");
    assert.equal(route.month, "undated");
    assert.equal(route.day, "2026-04-03");
    assert.deepEqual(JSON.parse(route.before), { id: "P7.2" });
  } finally {
    if (previous === undefined) delete globalThis.location;
    else globalThis.location = previous;
  }
});

it("calendar_back_restores_the_project_saved_on_each_history_entry", () => {
  const originals = ["location", "history"].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)]);
  try {
    globalThis.location = { hash: "#/done?month=2026-11", search: "", href: "http://board/#/done?month=2026-11" };
    const entries = [{ state: null, url: location.href }];
    let index = 0;
    const updateLocation = url => {
      const full = url.startsWith("http") ? url : `http://board${url}`;
      location.href = full;
      location.hash = full.slice(full.indexOf("#"));
      const question = full.indexOf("?"), hash = full.indexOf("#");
      location.search = question >= 0 && question < hash ? full.slice(question, hash) : "";
    };
    globalThis.history = {
      get state() { return entries[index].state; },
      pushState(state, _, url) {
        entries.splice(index + 1);
        entries.push({ state, url }); index++;
        updateLocation(url);
      },
      replaceState(state, _, url) {
        entries[index] = { state, url: url || entries[index].url };
        if (url) updateLocation(url);
      },
      back() { index--; updateLocation(entries[index].url); },
    };
    const state = { route: routeFromLocation(), projects: [], navigation: 0 };
    const routing = createBoardRouting({ state, routeUrl: createBoardDom(state).routeUrl,
      notice: () => {}, load: () => {} });
    routing.navigate("done", { ...state.route, month: "2026-11", project: "Tartarus" }, false, false);
    assert.equal(state.route.project, "Tartarus");
    history.back();
    const previous = routeFromLocation();
    routing.adoptRoute(previous);
    assert.equal(state.route.project, "");
    assert.equal(state.route.month, "2026-11");

    entries[index].state = { boardProject: "Tartarus" };
    location.hash = "#/done?project=Explicit&month=2026-11";
    assert.equal(routeFromLocation().project, "Explicit");
  } finally {
    for (const [key, descriptor] of originals) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else delete globalThis[key];
    }
  }
});

it("done_task_card_target_beyond_fifty_loads_its_captured_ordinal_window", async () => {
  const { calls, reader } = harness({ ordinalTasks: true, planId: "P10" });
  const route = { view: "plan", ref: "P10", tab: "tasks", task: "P10.71" };
  const result = await reader.fetchRoute(route, undefined, false);
  assert.equal(result.page.route.task, "P10.71");
  assert.ok(result.page.data.tasks.tasks.some(task => task.id === route.task));
  const operation = calls.find(call => call.op.op === "tasks").op;
  assert.equal(operation.after, "P10.70");
  assert.deepEqual(operation.ceiling, { plan: "P10", ordinal: 120 });
  assert.equal(operation.through, "39");
});

it("plan_task_details_read_the_selected_task_view_separately_from_plan_context", async () => {
  const { calls, reader } = harness();
  const selected = { id: "P7.1", title: "Selected task", column: "doing" };
  const result = await reader.fetchRoute({ view: "plan", ref: "P7", tab: "tasks", task: selected.id },
    undefined, false);
  const taskRead = calls.find(call => call.op.op === "show" && call.op.target === selected.id);
  const planRead = calls.find(call => call.op.op === "show" && call.op.target === "P7");
  assert.ok(planRead, "the page still reads plan context");
  assert.ok(taskRead, "the selected task is fetched through its own show operation");
  assert.equal(result.page.data.taskView.task.id, selected.id);
  assert.ok(result.page.data.tasks.tasks.some(task => task.id === selected.id));
});

it("done_task_target_respects_explicit_paging_and_rejects_foreign_or_zero_ids", async () => {
  const { calls, reader } = harness({ ordinalTasks: true });
  await reader.fetchRoute({ view: "plan", ref: "P7", tab: "tasks", task: "P7.99", taskAfter: "P7.50",
    taskCeiling: JSON.stringify({ plan: "P7", ordinal: 110 }), taskThrough: "35" }, undefined, false);
  const operation = calls.find(call => call.op.op === "tasks").op;
  assert.equal(operation.after, "P7.50");
  assert.deepEqual(operation.ceiling, { plan: "P7", ordinal: 110 });
  assert.equal(operation.through, "35");
  for (const task of ["P8.99", "P7.0"]) {
    await assert.rejects(harness({ ordinalTasks: true }).reader.fetchRoute({ view: "plan", ref: "P7", tab: "tasks", task },
      undefined, false), /current plan/);
  }
});
