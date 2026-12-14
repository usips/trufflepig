import { decodeBoardFragment } from "./board_dom.js";

const PAGE_BOUNDS = [
  "after", "before", "through", "taskAfter", "taskCeiling", "claimAfter", "repliesAfter", "backrefsAfter",
  "taskThrough", "claimThrough", "repliesThrough", "backrefsThrough",
];

function projectSessionKey() {
  const boardId = document.querySelector('meta[name="board-id"]')?.content || "board";
  return `trufflepig-board-project:${boardId}`;
}
function saveProject(project) {
  try {
    if (project) sessionStorage.setItem(projectSessionKey(), project);
    else sessionStorage.removeItem(projectSessionKey());
  } catch (_) { /* The URL still carries the selection. */ }
}
function savedProject() {
  try { return sessionStorage.getItem(projectSessionKey()) || ""; }
  catch (_) { return ""; }
}
function overviewFilterSessionKey() {
  const boardId = document.querySelector('meta[name="board-id"]')?.content || "board";
  return `trufflepig-board-show-inactive:${boardId}`;
}
function saveOverviewFilter(value) {
  try { sessionStorage.setItem(overviewFilterSessionKey(), value === "1" ? "1" : "0"); }
  catch (_) { /* The URL still carries the filter choice. */ }
}
function savedOverviewFilter() {
  try { return sessionStorage.getItem(overviewFilterSessionKey()) === "1" ? "1" : "0"; }
  catch (_) { return "0"; }
}

export function boardReadScope(project) { return project === "unscoped" ? "unscoped" : "all"; }
export function boardProjectSelector(project) {
  return project && project !== "unscoped" ? project : undefined;
}

export function routeFromLocation() {
  const [path = "", queryText = ""] = (location.hash.startsWith("#/") ? location.hash.slice(2) : "").split("?");
  const query = new URLSearchParams(queryText);
  const route = Object.fromEntries([
    "tab", "q", "plan", "kind", "harness", "user", "host", "task", "after", "through", "state",
    "heading", "oid", "repo", "taskAfter", "taskCeiling", "claimAfter", "repliesAfter",
    "backrefsAfter", "own_stale", "taskThrough", "claimThrough", "repliesThrough", "showInactive",
    "backrefsThrough", "before", "month", "day", "project", "focus",
  ].map(key => [key, query.get(key) || ""]));
  route.showInactive = query.has("showInactive")
    ? (query.get("showInactive") === "1" ? "1" : "0")
    : savedOverviewFilter();
  saveOverviewFilter(route.showInactive);
  const launchQuery = new URLSearchParams(location.search || "");
  const historyProject = typeof globalThis.history?.state?.boardProject === "string"
    ? globalThis.history.state.boardProject : null;
  route.project = query.has("project") ? query.get("project")
    : launchQuery.has("project") ? launchQuery.get("project") : historyProject ?? savedProject();
  saveProject(route.project);
  const target = decodeBoardFragment(path);
  route.view = /^P[1-9]\d*/.test(target) ? "plan"
    : /^E[1-9]\d*$/.test(target) ? "entry"
    : target.startsWith("edit/") ? "edit" : target || "overview";
  route.ref = ["plan", "entry"].includes(route.view) ? target : route.view === "edit" ? target.slice(5) : "";
  return route;
}

export function createBoardRouting({ state, routeUrl, notice, load }) {
  function historyStateForProject(project) {
    const current = history.state && typeof history.state === "object" ? history.state : {};
    return { ...current, boardProject: project || "" };
  }
  function updateProjectSelector(projects) {
    const select = document.getElementById("project");
    if (!select) return;
    const records = projects || [], selected = state.route.project || "";
    const option = (value, label) => {
      const item = document.createElement("option");
      item.value = value; item.textContent = label; return item;
    };
    select.replaceChildren(option("", "All"), ...records.map(project =>
      option(project.id, project.name)), option("unscoped", "Unscoped"));
    const project = records.find(item => item.id === selected);
    const unknown = Boolean(boardProjectSelector(selected) && !project);
    if (unknown) select.append(option(selected, selected));
    select.value = selected;
    const warning = document.getElementById("project-warning");
    if (warning) {
      const unavailable = project?.unavailable || [];
      warning.hidden = !projects || (!unavailable.length && !unknown);
      warning.textContent = unknown ? "Project unavailable" : "Unavailable members";
      warning.title = unavailable.map(member => member.name).join(", ");
    }
  }
  function adoptRoute(next) {
    const changed = (next.project || "") !== (state.route.project || "");
    if (changed) {
      for (const key of PAGE_BOUNDS) next[key] = "";
      state.generation++;
      state.request?.abort(); state.globalRefresh?.abort(); state.globalRefresh = null;
      state.overview = null; state.attention = null;
      const count = document.getElementById("attention-count");
      if (count) { count.textContent = ""; count.hidden = true; }
    }
    state.route = next; saveProject(next.project || "");
    const entryState = historyStateForProject(next.project);
    const currentUrl = typeof location.href === "string" ? location.href : routeUrl(next.view, next);
    history.replaceState(entryState, "", next.project || changed ? routeUrl(next.view, next) : currentUrl);
    updateProjectSelector(state.projects);
  }
  function navigate(view, params = {}, replace = false, focus = true) {
    const project = Object.hasOwn(params, "project") ? params.project : state.route.project;
    const fields = { ...params, project: project || "" };
    if ((project || "") !== (state.route.project || "")) {
      for (const key of PAGE_BOUNDS) delete fields[key];
    }
    saveProject(project || "");
    history[replace ? "replaceState" : "pushState"](
      historyStateForProject(project), "", routeUrl(view, fields));
    state.navigation++;
    adoptRoute(routeFromLocation());
    notice("");
    void load(focus);
  }
  document.getElementById("project")?.addEventListener("change", event => {
    navigate(state.route.view, { ...state.route, project: event.target.value });
  });
  updateProjectSelector(state.projects);
  const currentUrl = state.route.project ? routeUrl(state.route.view, state.route)
    : typeof location.href === "string" ? location.href : routeUrl(state.route.view, state.route);
  history.replaceState(historyStateForProject(state.route.project), "", currentUrl);
  return { navigate, adoptRoute, updateProjectSelector };
}
