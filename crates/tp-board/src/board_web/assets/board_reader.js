import { boardReadScope, boardProjectSelector } from "./board_routing.js";
import { actorMark, harnessVendor } from "./marks/agent_marks.js";
import { calendarMonth, dayKey, localDate, monthKey, parseCalendarDay } from "./pages/done_calendar_dates.js";

export function createBoardReader(context) {
  const {
    state, dom, views, board, jsonFetch, apiVersion, readOp, snapshotSeq, minimumSeq, cursorFromRoute,
    parseBoardJson, queryFilters,
  } = context;
  const { el, add, title, panel, planId, actorName, timeNode, link, refLink } = dom;
  const {
    renderOverview, renderAttention, renderClaims, feedbackPage, searchPage, editorPage, entryPage,
    entriesPage, diffPage, sanitizedMarkup, renderPlan, renderDone, projectChips,
  } = views;
  // Newest-first paging over the descending Entries window: one read
  // per page, following the server's next-before cursor.
  async function entriesNewestPage(route, readReply, plan = null) {
    const data = (await readReply(readOp("entries", {
      ...queryFilters(route), plan: plan || route.plan || null,
    }))).data;
    if (!Array.isArray(data?.entries)) throw new Error("Board reply is missing its entries collection.");
    return data;
  }
  // A stored revision links its neighbours, the diff from its predecessor,
  // the current plan, and the plan's history.
  function revisionLinks(revisionId, headRevision) {
    const match = /^(P[1-9]\d*)@([1-9]\d*)$/.exec(String(revisionId || ""));
    if (!match) return null;
    const [, plan, text] = match, number = BigInt(text);
    const head = /^[1-9]\d*$/.test(String(headRevision ?? "")) ? BigInt(headRevision) : null;
    const nav = el("nav", "revision-nav row wrap small");
    nav.setAttribute("aria-label", "Revision navigation");
    add(nav,
      number > 1n ? refLink(`${plan}@${number - 1n}`, `← Revision ${number - 1n}`, "button compact") : null,
      head !== null && number < head
        ? refLink(`${plan}@${number + 1n}`, `Revision ${number + 1n} →`, "button compact") : null,
      number > 1n ? refLink(`${plan}@${number - 1n}..${number}`, "Diff from previous", "button compact") : null,
      refLink(plan, "Current plan", "button compact"),
      link("History", "plan", { ref: plan, tab: "history" }, "button compact"));
    return nav;
  }
  function doneClock(data) {
    if (Number.isFinite(data?.server_now)) state.clockOffsetMs = data.server_now * 1000 - Date.now();
  }
  function taskWindow(route, view) {
    const bounds = { after: route.taskAfter || null, through: route.taskThrough || null,
      ceiling: route.taskCeiling ? parseBoardJson(route.taskCeiling) : null };
    if (!route.task) return bounds;
    const target = /^(P[1-9]\d*)\.([1-9]\d*)$/.exec(route.task);
    if (!target || target[1] !== view.plan.id) throw new Error("Choose a task from the current plan.");
    const ordinal = BigInt(target[2]);
    if (route.taskAfter || ordinal <= 50n) return bounds;
    const ceiling = view.task_ceiling;
    if (ceiling?.plan !== view.plan.id || ordinal > BigInt(ceiling.ordinal)) {
      throw new Error("This task is outside the captured plan task window.");
    }
    return { after: `${view.plan.id}.${ordinal - 1n}`, through: view.through, ceiling };
  }
  function donePeriod(month, day = null) {
    const start = day ? localDate(day.getFullYear(), day.getMonth(), day.getDate()) : month;
    const end = new Date(start);
    if (day) { end.setDate(end.getDate() + 1); end.setHours(0, 0, 0, 0); }
    else {
      end.setFullYear(month.getFullYear(), month.getMonth() + 1, 1);
      end.setHours(0, 0, 0, 0);
    }
    return { start: Math.floor(start.getTime() / 1000), end: Math.floor(end.getTime() / 1000) };
  }
  async function donePage(route, plan, period, before, limit, read) {
    const fields = { plan, period, before, limit, scope: plan === null ? boardReadScope(route.project) : "all" };
    const data = await read(readOp("done_tasks", fields), { ignoreProject: plan !== null });
    if (!Array.isArray(data?.tasks)) throw new Error("Board reply is missing its completed task collection.");
    doneClock(data);
    return data;
  }
  async function doneMonth(route, plan, month, day, read, firstPage = null) {
    const period = donePeriod(month, day), tasks = [], taskIds = new Set(), seenCursors = new Set();
    let page = firstPage, metadata = null, serverNow = null;
    let before = null;
    while (true) {
      if (!page) page = await donePage(route, plan, period, before, 200, read);
      if (!metadata) metadata = { ...page };
      if (Number.isFinite(page.server_now)) serverNow = Math.max(serverNow ?? page.server_now, page.server_now);
      for (const task of page.tasks) {
        if (typeof task?.id === "string") {
          if (taskIds.has(task.id)) continue;
          taskIds.add(task.id);
        }
        tasks.push(task);
      }
      const nextBefore = page.next_before;
      page = null;
      if (!nextBefore) break;
      const cursorKey = JSON.stringify(nextBefore);
      if (seenCursors.has(cursorKey)) throw new Error("Board repeated a Done cursor; refresh to retry.");
      seenCursors.add(cursorKey);
      before = nextBefore;
    }
    return { ...metadata, tasks, month: monthKey(month), day: day ? dayKey(day) : null,
      next_before: null, omitted: 0, server_now: serverNow };
  }
  async function doneTasks(route, plan, read) {
    const rawMonth = typeof route.month === "string" ? route.month : "";
    const nowMs = Date.now() + (state.clockOffsetMs || 0);
    if (rawMonth === "undated") {
      const page = await donePage(route, plan, "undated", route.before ? parseBoardJson(route.before) : null, 50, read);
      return { ...page, month: "undated", day: null };
    }
    const requestedDay = parseCalendarDay(route.day);
    let month = rawMonth ? calendarMonth(rawMonth, nowMs)
      : requestedDay ? calendarMonth(requestedDay, nowMs) : calendarMonth(null, nowMs);
    let monthName = monthKey(month);
    const validExplicitMonth = rawMonth === monthName;
    const day = requestedDay && monthKey(requestedDay) === monthName
      ? requestedDay : null;
    const explicit = validExplicitMonth || Boolean(day);

    let firstPage = await donePage(route, plan, donePeriod(month, day), null, 200, read);
    if (!explicit && Number.isFinite(firstPage.server_now)) {
      const serverMonth = monthKey(calendarMonth(new Date(firstPage.server_now * 1000), nowMs));
      if (serverMonth !== monthName) {
        month = calendarMonth(serverMonth, nowMs); monthName = serverMonth; firstPage = null;
      }
    }
    let result = await doneMonth(route, plan, month, day, read, firstPage);
    if (!explicit && !result.tasks.length) {
      const latest = await donePage(route, plan, null, null, 1, read);
      const latestDoneAt = latest.tasks[0]?.done_at;
      if (Number.isFinite(latestDoneAt)) {
        const latestMonth = calendarMonth(new Date(latestDoneAt * 1000), nowMs);
        if (monthKey(latestMonth) !== result.month) {
          month = latestMonth;
          result = await doneMonth(route, plan, month, null, read);
        }
      }
      if (Number.isFinite(latest.server_now)) result.server_now = Math.max(
        result.server_now ?? latest.server_now, latest.server_now);
    }
    return result;
  }
  async function fetchRoute(route, signal, forceSnapshot) {
    const replies = [];
    let projects = state.projects || [], projectRecords = null;
    const readReply = async (op, options = {}) => {
      signal?.throwIfAborted();
      const project = Object.hasOwn(op, "scope") && !options.ignoreProject
        ? boardProjectSelector(route.project) : undefined;
      let reply;
      try { reply = await board(op, signal, project); }
      catch (error) { if (projectRecords) error.projects = projectRecords; throw error; }
      signal?.throwIfAborted();
      if (snapshotSeq(reply) === null) throw new Error("A board read is missing its snapshot sequence.");
      replies.push({ seq: snapshotSeq(reply), warnings: reply.warnings || [], server_now: reply.data?.server_now });
      return reply;
    };
    const read = async (op, options) => (await readReply(op, options)).data;
    if (state.projects === null || route.view === "overview" || forceSnapshot) {
      projectRecords = await read(readOp("projects"));
      if (!Array.isArray(projectRecords)) {
        throw new Error("Board reply is missing its projects collection.");
      }
      projects = projectRecords;
    }
    const renderedReply = async (kind, ref) => {
      const result = await jsonFetch(`/api/v1/render/${kind}/${encodeURIComponent(ref)}`, { signal });
      if (result.api !== apiVersion || (kind === "plan"
        ? typeof result.html !== "string" || !Array.isArray(result.headings)
        : !Array.isArray(result.hunks))) {
        throw new Error("Board returned incompatible rendered evidence.");
      }
      const snapshot = { seq: result.snapshot_seq, warnings: [] };
      if (snapshotSeq(snapshot) === null) throw new Error("Rendered evidence is missing its snapshot sequence.");
      replies.push(snapshot); return result;
    };
    const readOverview = async (page = {}) => {
      const reply = await readReply(readOp("overview",
        { scope: boardReadScope(route.project), after: cursorFromRoute(page, true),
          through: page.through || null, limit: 50,
          active_only: (page.showInactive ?? route.showInactive) !== "1" }));
      const watermark = snapshotSeq(reply);
      const after = String(BigInt(watermark) > 20n ? BigInt(watermark) - 20n : 0n);
      const feed = await read(readOp("feed", {
        scope: boardReadScope(route.project), plan: null, after, through: watermark, limit: 20,
      }));
      return { ...reply.data, events: feed.events };
    };
    const readAttention = (page = {}) => read(readOp("attention",
      { scope: boardReadScope(route.project), after: cursorFromRoute(page, true),
        through: page.through || null, limit: 50 }));
    const readClaims = (plan, after, through, ownStale = false) => read(readOp("claims", {
      plan, own_stale: ownStale, scope: boardReadScope(route.project),
      after: after ? parseBoardJson(after) : null, through: through || null, limit: 50,
    }));
    let page, overview = null, attention = null;
    if (route.view === "overview") {
      [overview, attention] = await Promise.all([readOverview(route), readAttention()]);
      page = renderOverview(overview, attention, route, projects);
    } else if (route.view === "attention") {
      attention = await readAttention(route); page = renderAttention(attention, route);
    } else if (route.view === "done") {
      page = renderDone(await doneTasks(route, null, read), route);
    } else if (route.view === "claims") {
      page = renderClaims(
        await readClaims(route.plan || null, route.after, route.through, route.own_stale === "1"),
        route);
    } else if (route.view === "feedback") {
      const records = await read(readOp("feedback_list", {
        open_only: route.state !== "all",
        after: cursorFromRoute(route, true), through: route.through || null, limit: 20,
      }));
      const entryViews = new Map();
      for (let offset = 0; offset < records.feedback.length; offset += 4) {
        await Promise.all(records.feedback.slice(offset, offset + 4).map(async record => {
          entryViews.set(record.entry.id, await read(readOp("show", { target: record.entry.id })));
        }));
      }
      page = feedbackPage(records, route, entryViews);
    } else if (route.view === "search") {
      page = searchPage(
        route.q ? await read(readOp("search", { query: route.q, plan: route.plan || null, limit: 50 })) : null,
        route);
    } else if (route.view === "new") {
      page = editorPage("new", null, await read(readOp("repositories", { plan: null })));
    } else if (route.view === "entry") {
      const view = await read(readOp("show", { target: route.ref }));
      const [diff, repliesPage, backrefsPage] = await Promise.all([
        view.proposal ? renderedReply("proposal", route.ref) : Promise.resolve(null),
        route.repliesAfter ? read(readOp("entries", {
          ...queryFilters({}), kind: "answer", references: route.ref,
          after: parseBoardJson(route.repliesAfter), through: route.repliesThrough || null,
        })) : Promise.resolve(null),
        route.backrefsAfter ? read(readOp("entries", {
          ...queryFilters({}), references: route.ref,
          after: parseBoardJson(route.backrefsAfter), through: route.backrefsThrough || null,
        })) : Promise.resolve(null),
      ]);
      page = entryPage(view, diff, route, { replies: repliesPage, backrefs: backrefsPage });
    } else if (route.view === "entries") {
      page = entriesPage(await entriesNewestPage(route, readReply), route);
    } else if (["plan", "edit"].includes(route.view)) {
      if (!planId(route.ref)) throw new Error("Choose a plan using its P# reference.");
      if (route.view === "plan" && route.ref.includes("..")) {
        page = add(el("div"), title(`Revision diff · ${route.ref}`, "Complete stored revision differences."),
          diffPage(await renderedReply("diff", route.ref)));
      } else {
        const view = await read(readOp("show", { target: route.ref }));
        if (route.view === "edit") {
          const current = view.plan ? view : await read(readOp("show", { target: planId(route.ref) }));
          page = editorPage(route.view, { ...current, revision: view.plan ? view.revision : view });
        } else if (!view.plan) {
          const current = await read(readOp("show", { target: planId(route.ref) }));
          const actorLine = `${view.source} · ${actorName(view.actor)} · `;
          const heading = title(`Plan revision · ${view.id}`, actorLine);
          const detail = heading.querySelector("p"); detail.textContent = "";
          add(detail, actorMark({ ...view, vendor: harnessVendor(view.actor?.harness) }),
            el("span", "", actorLine), timeNode(view.created_at));
          page = add(el("div"),
            heading,
            revisionLinks(view.id, current.plan?.head_revision),
            projectChips(current.repo_keys, projects),
            panel("", sanitizedMarkup(await renderedReply("plan", route.ref))));
        } else {
          const [rendered, extra] = await Promise.all([
            route.tab === "done" ? Promise.resolve(null) : renderedReply("plan", view.revision.id),
            route.tab === "history" ? read(readOp("history",
              { plan: view.plan.id, after: cursorFromRoute(route), through: route.through || null, limit: 50 })) :
              route.tab === "entries" ? entriesNewestPage(route, readReply, view.plan.id) :
                route.tab === "done" ? doneTasks(route, view.plan.id, read) : route.tab === "tasks" ? Promise.all([
                  read(readOp("tasks", {
                    plan: view.plan.id, column: null, order: "ordinal", before: null,
                    ...taskWindow(route, view), limit: 50,
                  })),
                  readClaims(view.plan.id, route.claimAfter, route.claimThrough || view.through),
                  route.task ? read(readOp("show", { target: route.task })) : Promise.resolve(null),
                ]).then(([tasks, claims, taskView]) => {
                  if (route.task && taskView?.task?.id !== route.task) {
                    throw new Error("Board reply is missing the selected task detail.");
                  }
                  return { tasks, claims, taskView };
                }) : Promise.resolve(null),
          ]);
          page = renderPlan(view, rendered, extra, route, projects);
        }
      }
    } else throw new Error("This board page does not exist.");
    if (route.view !== "overview"
      && (forceSnapshot || state.watermark === null || state.overview === null)) {
      overview = await readOverview();
      if (!attention) attention = await readAttention();
    }
    const times = replies.map(reply => reply.server_now).filter(time => Number.isFinite(time));
    return { page, overview, attention, projects: projectRecords,
      serverNow: times.length ? Math.max(...times) : null,
      watermark: minimumSeq(replies), warnings: replies.flatMap(reply => reply.warnings) };
  }

  return { fetchRoute };
}
