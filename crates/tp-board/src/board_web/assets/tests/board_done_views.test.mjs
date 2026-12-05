import { it, beforeEach } from "node:test";
import assert from "node:assert/strict";
import { installDomShim, resetDomShim } from "./support/dom_shim.mjs";
import { createBoardDom } from "../board_dom.js";
import { createBoardViews } from "../board_views.js";
import { createDraftStores } from "../state/board_lru.js";
import { createBoardRouting, routeFromLocation } from "../board_routing.js";

installDomShim();
beforeEach(() => resetDomShim());

function harness(clockOffsetMs = 0, navigate = () => {}) {
  const stores = createDraftStores();
  const state = {
    route: { view: "plan", ref: "P7", tab: "done" }, clockOffsetMs, seenAtOpen: null,
    formDrafts: stores.formDrafts, formStatuses: stores.formStatuses, pendingForms: new Set(),
    ingestPending: false, ingestTimer: null,
  };
  const dom = createBoardDom(state);
  const views = createBoardViews({
    state, dom, navigate, columns: ["todo", "doing", "review", "blocked", "done"],
    collection: (data, key) => data?.[key] || [], entryRecord: value => value,
    permitted: () => false, pageParams: (route, data) => ({ ...route, after: data.next_after }),
    nextAfter: data => data?.next_after, queryFilters: () => ({}), postKinds: [], entryKinds: [],
    errorMessage: error => error.message,
  });
  views.state = state;
  views.dom = dom;
  return views;
}

function task(ordinal, doneAt) {
  return { id: `P7.${ordinal}`, title: `Completed ${ordinal}`, column: "done", done_at: doneAt };
}

function planView() {
  return {
    plan: { id: "P7", title: "Done history", head_revision: 1, owner_user: "josh" },
    revision: { id: "P7@1" }, tasks: [], claims: [], sections_without_tasks: [], commits: [],
  };
}

it("done_tab_shows_monday_first_calendar_with_corrected_today_and_task_links", () => {
  const correctedNow = new Date(2026, 9, 7, 12).getTime();
  const clockOffsetMs = 9 * 86400000;
  const realNow = Date.now;
  Date.now = () => correctedNow - clockOffsetMs;
  try {
    const tasks = [
      task(3, new Date(2026, 9, 7, 10).getTime() / 1000),
      task(2, new Date(2026, 9, 6, 10).getTime() / 1000),
      task(1, new Date(2026, 9, 4, 10).getTime() / 1000),
    ];
    const page = harness(clockOffsetMs).renderPlan(planView(), { html: "", headings: [] },
      { tasks, month: "2026-10", next_before: null }, { view: "plan", ref: "P7", tab: "done" });
    const grid = page.querySelector(".done-calendar-grid");
    assert.equal(page.querySelector(".done-calendar-heading").textContent, "October 2026");
    assert.equal(grid.children.length, 35, "October 2026 is five Monday-first weeks");
    assert.deepEqual(page.querySelectorAll(".done-calendar-weekday").map(day => day.textContent),
      ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]);
    const day = grid.querySelectorAll(".done-calendar-day").find(cell => cell.dataset.day === "2026-10-07");
    assert.equal(day.querySelector(".done-calendar-count").textContent, "1 done");
    assert.equal(day.querySelector(".done-calendar-date").attributes.get("aria-current"), "date");
    assert.deepEqual(day.querySelectorAll(".done-task-link").map(item => item.textContent),
      ["P7.3 · Completed 3"]);
    const previous = page.querySelectorAll("a").find(item => item.textContent === "Previous month");
    const next = page.querySelectorAll("a").find(item => item.textContent === "Next month");
    const today = page.querySelectorAll("a").find(item => item.textContent === "Today");
    assert.equal(new URLSearchParams(previous.href.split("?")[1]).get("month"), "2026-09");
    assert.equal(new URLSearchParams(next.href.split("?")[1]).get("month"), "2026-11");
    assert.equal(new URLSearchParams(today.href.split("?")[1]).get("month"), "2026-10");
    assert.equal(page.querySelector(".done-calendar-jump").querySelector("input").value, "2026-10");
    assert.ok(page.querySelectorAll("a").some(link => link.textContent === "Done" && link.className === "active"));
  } finally { Date.now = realNow; }
});

it("done_month_jump_clears_its_draft_before_navigating_between_months", () => {
  const navigations = [];
  const views = harness(0, (view, params) => navigations.push({ view, params }));
  const november = views.renderDone({ tasks: [], month: "2026-11" }, { view: "done", month: "2026-11" });
  const form = november.querySelector(".done-calendar-jump");
  const input = form.querySelector("input");
  input.value = "2026-10";
  form.listeners.get("input")[0]();
  const draftKey = form.dataset.draftKey;
  assert.equal(views.state.formDrafts.get(draftKey).month, "2026-10");
  form.listeners.get("submit")[0]({ preventDefault() {} });
  views.dom.captureForms(november);
  assert.equal(views.state.formDrafts.get(draftKey), undefined);
  assert.equal(navigations[0].view, "done");
  assert.equal(navigations[0].params.month, "2026-10");

  const october = views.renderDone({ tasks: [], month: "2026-10" }, { view: "done", month: "2026-10" });
  const next = october.querySelectorAll("a").find(item => item.textContent === "Next month");
  assert.equal(new URLSearchParams(next.href.split("?")[1]).get("month"), "2026-11");
  const returnedNovember = views.renderDone({ tasks: [], month: "2026-11" },
    { view: "done", month: "2026-11" });
  assert.equal(returnedNovember.querySelector(".done-calendar-jump").querySelector("input").value,
    "2026-11");
});

it("done_calendar_links_busy_day_to_full_agenda_with_three_visible_previews", () => {
  const tasks = Array.from({ length: 5 }, (_, index) => task(index + 1,
    new Date(2026, 10, 30, 12 - index).getTime() / 1000));
  tasks[0].title = "Review the complete daily task title without losing its accessible text ".repeat(3)
    + "in the agenda";
  const page = harness().renderDone({ tasks, month: "2026-11", next_before: null },
    { view: "done", month: "2026-11" });
  const cell = page.querySelectorAll(".done-calendar-day").find(day => day.dataset.day === "2026-11-30");
  assert.equal(cell.querySelectorAll(".done-task-link").length, 3);
  assert.equal(cell.querySelector(".done-calendar-count").textContent, "5 done");
  const all = cell.querySelector(".done-calendar-all");
  assert.equal(all.textContent, "View all 5");
  const dayLink = cell.querySelector(".done-calendar-date");
  assert.equal(new URLSearchParams(dayLink.href.split("?")[1]).get("day"), "2026-11-30");
  assert.equal(new URLSearchParams(dayLink.href.split("?")[1]).get("focus"), "done-day-agenda");
  assert.equal(new URLSearchParams(all.href.split("?")[1]).get("day"), "2026-11-30");
  assert.equal(new URLSearchParams(all.href.split("?")[1]).get("focus"), "done-day-agenda");
  assert.equal(cell.querySelector(".done-task-link").textContent, `P7.1 · ${tasks[0].title}`);

  const agenda = harness().renderDone({ tasks, month: "2026-11", day: "2026-11-30" },
    { view: "done", month: "2026-11", day: "2026-11-30" });
  assert.match(agenda.querySelector(".done-day-heading").textContent, /November 30, 2026 · 5 completed/);
  assert.equal(agenda.querySelectorAll(".done-task-link").length, 5);
  assert.equal(agenda.querySelector(".done-task-link").textContent, `P7.1 · ${tasks[0].title}`);
  assert.equal(new URLSearchParams(agenda.querySelector(".done-day-agenda").querySelector(".button").href.split("?")[1]).get("day"), null);
});

it("done_calendar_uses_empty_state_and_has_explicit_undated_route", () => {
  const page = harness().renderDone({ tasks: [], month: "2026-11" },
    { view: "done", month: "2026-11" });
  assert.equal(page.querySelector(".done-calendar").querySelector(".empty").textContent,
    "No completed tasks in November 2026.");
  const undated = page.querySelectorAll("a").find(item => item.textContent === "Browse undated completions");
  assert.equal(new URLSearchParams(undated.href.split("?")[1]).get("month"), "undated");
});

it("done_column_shows_five_and_more_link", () => {
  const recentDone = Array.from({ length: 5 }, (_, index) => task(25 - index, 1700000000 - index));
  const page = harness().renderOverview({ plans: [{ ...planView(), done_count: 25, recent_done: recentDone }] },
    { entries: [] }, { view: "overview" });
  assert.equal(page.querySelectorAll(".task-card").length, 5);
  const done = page.querySelector(".lane-done");
  assert.equal(done.tagName, "DETAILS");
  assert.equal(done.attributes.has("open"), false);
  assert.equal(done.querySelector("summary").textContent, "Done (25)");
  const more = done.querySelectorAll("a").find(link => link.textContent === "20 more →");
  assert.equal(more?.href, "/#/P7?tab=done");
});

it("undated_done_keeps_the_returned_cursor_and_links_each_task", () => {
  const cursor = { seq: "9007199254741000", id: "P7.3" };
  const route = { view: "done", month: "undated", before: JSON.stringify(cursor), project: "W1" };
  const page = harness().renderDone({ tasks: [task(3, null)], month: "undated", next_before: cursor }, route);
  assert.equal(page.querySelectorAll(".done-task-link").length, 1);
  assert.equal(page.querySelector(".done-task-link").textContent, "P7.3 · Completed 3");
  const older = page.querySelectorAll("a").find(link => link.textContent === "Load older");
  const query = new URLSearchParams(older.href.split("?")[1]);
  assert.equal(query.get("project"), "W1");
  assert.deepEqual(JSON.parse(query.get("before")), cursor);
  assert.equal(query.get("month"), "undated");
  const latest = page.querySelectorAll("a").find(link => link.textContent === "Latest Done");
  assert.equal(new URLSearchParams(latest.href.split("?")[1]).get("before"), null);
  assert.ok(page.querySelectorAll("a").some(link => link.textContent === "Back to Done calendar"));
});

it("done_column_preserves_active_cards_and_complete_history_link", () => {
  const view = planView();
  view.tasks = [ { id: "P7.6", title: "Active", column: "todo" } ];
  const page = harness().renderOverview({ plans: [{ ...view, done_count: 1, recent_done: [task(1, 1)] }] },
    { entries: [] }, { view: "overview" });
  assert.equal(page.querySelectorAll(".task-card").length, 2);
  const done = page.querySelector(".lane-done");
  assert.equal(done.querySelectorAll(".task-card").length, 1);
  assert.equal(done.querySelector(".done-history-link").href, "/#/P7?tab=done");
  assert.equal(done.querySelector(".done-history-link").textContent, "View all completed tasks →");
});

it("done_card_opens_the_actual_task_beyond_the_first_ordinal_page", () => {
  const page = harness().renderDone({ tasks: [task(99, 1700000000)], month: "2023-11", next_before: null },
    { view: "done", month: "2023-11" });
  const target = page.querySelector(".done-task-link");
  const [path, query] = target.href.split("?");
  assert.equal(path, "/#/P7");
  assert.equal(new URLSearchParams(query).get("tab"), "tasks");
  assert.equal(new URLSearchParams(query).get("task"), "P7.99");
});

it("done_project_switch_clears_the_previous_completion_cursor", () => {
  const before = JSON.stringify({ seq: "9007199254741000", id: "P7.99" });
  const originals = ["location", "history"].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)]);
  try {
    globalThis.location = { hash: `#/done?project=W1&before=${encodeURIComponent(before)}`, search: "" };
    globalThis.history = { state: null, replaceState: () => {} };
    assert.equal(routeFromLocation().before, before);
    const request = new AbortController(), refresh = new AbortController();
    const state = { route: routeFromLocation(), projects: [], generation: 0,
      request, globalRefresh: refresh, overview: {}, attention: {} };
    const routing = createBoardRouting({ state, routeUrl: createBoardDom(state).routeUrl,
      notice: () => {}, load: () => {} });
    routing.adoptRoute({ ...state.route });
    assert.equal(state.route.before, before, "same project retains its page");
    routing.adoptRoute({ ...state.route, project: "W2" });
    assert.equal(state.route.before, "");
    assert.ok(request.signal.aborted);
    assert.ok(refresh.signal.aborted);
    assert.equal(state.overview, null);
    assert.equal(state.attention, null);
  } finally {
    for (const [key, descriptor] of originals) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else delete globalThis[key];
    }
  }
});
