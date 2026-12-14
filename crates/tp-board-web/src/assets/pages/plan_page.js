import { createBoardEntries } from "../board_entries.js";
import { createBoardGrantPanel } from "../board_grants.js";
import { decodeBoardFragment } from "../board_dom.js";
import { actorAttribution, actorMark, agentMark, harnessVendor } from "../marks/agent_marks.js";
import { commitAnchor } from "../board_refs.js";

export function createPlanPage(context) {
  const {
    state, dom, board, jsonFetch, navigate, scheduleRefresh, submitMutation, notice, apiVersion,
    entryRecord, collection, permitted, nextAfter, pageParams, queryFilters, postKinds, entryKinds,
    entryCard, taskCard, workingCard, postForm, taskDetails, doneTasks, projectChips,
  } = context;
  const {
    el, add, button, routeUrl, link, refLink, badge, actorName, shortActor, timeNode, age,
    ageNode, panel, empty, omitted, title, field, formStatus, planId, focusKey, retainForm,
  } = dom;
  const { entriesPage } = createBoardEntries(context);
  const { grantPanel } = createBoardGrantPanel(context);
  function planTabs(ref, selected) {
    const tabs = el("nav", "tabs"); tabs.setAttribute("aria-label", "Plan sections");
    for (const [key, label] of [
      ["ssot", "Plan"], ["tasks", "Tasks"], ["done", "Done"], ["entries", "Entries"],
      ["history", "History"], ["commits", "Commits"], ["review", "Review"],
    ]) {
      const tab = link(label, "plan", { ref: planId(ref), tab: key }, selected === key ? "active" : "");
      if (selected === key) tab.setAttribute("aria-current", "page");
      tabs.append(tab);
    }
    return tabs;
  }
  function sanitizedMarkup(rendered) {
    const item = el("div", "markup");
    // Only the server's sanitized render endpoint supplies this HTML.
    item.innerHTML = rendered.html;
    for (const anchor of item.querySelectorAll('a[href^="#"]')) {
      const heading = decodeBoardFragment(anchor.getAttribute("href").slice(1));
      anchor.href = routeUrl(state.route.view, { ...state.route, heading }); anchor.dataset.nav = "true";
    }
    // Plain text outside links and code links like any board text; the
    // linkifier adds only text, anchor, and code nodes.
    return dom.linkifyTextNodes(item, { plan: planId(state.route.ref) });
  }
  function annotateHeadings(markup, rendered, view) {
    const anchors = [...markup.querySelectorAll("[id]")];
    for (const heading of rendered.headings) {
      const element = anchors.find(item => item.id === heading.anchor);
      if (!element) continue;
      const tasks = view.tasks.filter(task => task.section === heading.title);
      const markers = el("span", "heading-markers");
      for (const task of tasks) {
        markers.append(refLink(task.id, task.id, "badge heading-task"));
        const claim = view.claims.find(item => item.task === task.id && !item.ended_at);
        if (claim) {
          const marker = badge(claim.stale ? "stale" : "claimed");
          marker.textContent = "";
          const source = view.entries?.find(entry => entry?.id === claim.entry);
          add(marker, actorAttribution({ ...claim,
            origin: source?.origin, authority: source?.authority,
          }), el("span", "",
            [claim.model, claim.effort, claim.stale ? "stale" : null].filter(Boolean).join(" · ")));
          markers.append(marker);
        } else {
          markers.append(badge(task.column));
          if (view.claims_omitted) {
            markers.append(link("Claim details omitted", "claims", {
              plan: view.plan.id,
              after: view.claims_next_after ? JSON.stringify(view.claims_next_after) : null,
              through: view.through,
            }, "badge"));
          }
        }
      }
      if (!tasks.length && view.sections_without_tasks.includes(heading.title)) markers.append(badge("No task"));
      else if (!tasks.length && view.tasks_omitted) {
        markers.append(link("Task details omitted", "plan", {
          ref: view.plan.id, tab: "tasks", taskAfter: view.tasks_next_after,
          taskThrough: view.through, taskCeiling: JSON.stringify(view.task_ceiling),
        }, "badge"));
      }
      if (markers.childElementCount) element.append(markers);
    }
  }
  function lifecycleControl(plan) {
    const closed = plan.lifecycle_state === "closed";
    const form = el("form", "plan-lifecycle-control");
    const note = field("Required note", "note", "", {
      multiline: true, required: true, maxLength: 32768,
      hint: `Explain why this plan should be ${closed ? "reopened" : "closed"}.`,
    });
    const submit = focusKey(button(closed ? "Reopen plan" : "Close plan"),
      `plan-lifecycle:${plan.id}:${closed ? "reopen" : "close"}`);
    submit.type = "submit";
    add(form, note.wrapper, submit);
    form.addEventListener("submit", event => {
      event.preventDefault();
      const reason = note.input.value.trim();
      if (!reason) {
        formStatus(form, "Enter a note to record this lifecycle change.");
        return;
      }
      void submitMutation(form, {
        op: closed ? "plan_reopen" : "plan_close", plan: plan.id, note: reason,
      }, (_, current) => {
        note.input.value = "";
        if (!current) return;
        notice(closed ? "Plan reopened." : "Plan closed.", "success");
        scheduleRefresh();
      });
    });
    return retainForm(form, `plan-lifecycle:${plan.id}`);
  }
  function renderPlan(view, rendered, extra, route, projects) {
    const plan = view.plan;
    const page = el("div");
    const actions = el("div", "actions");
    if (permitted(view, "can_edit")) {
      actions.append(link("Edit plan", "edit", { ref: view.revision.id }, "button compact"));
    }
    add(
      page,
      title(
        `${plan.id} · ${plan.title}`,
        `Revision ${plan.head_revision} · Owner ${plan.owner_user} · Plan ${plan.lifecycle_state}`,
        actions
      ),
      projectChips(view.repo_keys, projects)
    );
    const tab = route.tab || "ssot";
    const tabs = planTabs(plan.id, tab);
    const lifecycle = view.can_change_lifecycle === true
      ? panel("Plan lifecycle", lifecycleControl(plan), "plan-lifecycle-panel") : null;
    const grants = grantPanel(view);
    if (tab === "done") return add(page, tabs, doneTasks(extra, route), lifecycle, grants);
    add(page, lifecycle, tabs, grants);
    if (tab === "tasks") {
      const tasks = extra.tasks, claims = extra.claims;
      const details = taskDetails({
        ...view, tasks: tasks.tasks, claims: claims.claims.map(item => item.claim),
        tasks_omitted: tasks.omitted, claims_omitted: claims.omitted,
        claims_partial: Boolean(claims.after), claims_through: claims.through,
        task_view: extra.taskView, server_now: claims.server_now,
        claim_ttl_secs: claims.claim_ttl_secs,
        entries: [...(extra.taskView?.entries || []), ...(view.entries || [])],
      }, rendered.headings);
      if (tasks.next_after) {
        details.append(link("Next tasks", "plan", {
          ...route, focus: null, taskAfter: tasks.next_after, taskThrough: tasks.through,
          taskCeiling: JSON.stringify(tasks.ceiling),
        }, "button"));
      }
      page.append(panel("Tasks", details));
      const claimList = add(el("div", "working-strip"), claims.claims.map(item => workingCard(item.claim, null, {
        now: claims.server_now, ttlSecs: claims.claim_ttl_secs, entries: view.entries,
      })));
      if (claims.next_after) {
        claimList.append(link("Next claims", "plan",
          { ...route, focus: null, claimAfter: JSON.stringify(claims.next_after),
            claimThrough: claims.through }, "button"));
      }
      return add(page, panel("Claims", claimList));
    }
    if (tab === "entries") {
      const statusCards = view.tasks.slice(0, 8).map(task => taskCard(task, view.claims, {
        claimsOmitted: view.claims_omitted, claimAfter: view.claims_next_after, through: view.through,
        now: view.server_now, ttlSecs: view.claim_ttl_secs, entries: view.entries,
      }));
      const statusPanel = panel("Task status", add(el("div", "task-status-strip"), statusCards,
        link("Manage tasks", "plan", { ref: plan.id, tab: "tasks" }, "small")));
      return add(page, statusPanel, entriesPage(extra, { ...route, plan: plan.id }, false),
        panel("Post an entry", postForm(plan.id)));
    }
    if (tab === "history") return add(page, historyPage(extra, plan));
    if (tab === "commits") {
      const findCommit = route.oid && !view.commits.some(commit => commit.oid === route.oid)
        ? link("Find this commit entry", "search", { q: route.oid, plan: plan.id }, "button") : null;
      return add(page, commitsPage(view.commits, view.commits_omitted, plan.id),
        link("Browse all commit entries", "plan", { ref: plan.id, tab: "entries", kind: "commit" }, "button"),
        findCommit);
    }
    if (tab === "review") {
      const hint = add(el("p", "muted small"), el("span", "", "Assemble the stored evidence for a revision with "),
        el("code", "", `trufflepig board review ${plan.id}@N`), ".");
      return add(page, panel("Review", add(el("div"),
        el("p", "muted", "Review packets stay a CLI surface; the web board carries plans, entries, and history."),
        hint)));
    }
    const layout = el("div", "plan-layout");
    const markup = sanitizedMarkup(rendered); annotateHeadings(markup, rendered, view);
    const body = panel("", markup);
    const aside = el("aside");
    const toc = el("ol", "toc");
    for (const heading of rendered?.headings || []) {
      const item = el("li"); item.dataset.level = heading.level;
      const anchor = link(heading.title, "plan", { ref: plan.id, heading: heading.anchor });
      item.append(anchor); toc.append(item);
    }
    if (toc.childElementCount) aside.append(panel("On this page", toc, "toc-panel"));
    const asideCards = (view.tasks || []).slice(0, 8).map(task => taskCard(task, view.claims, {
      claimsOmitted: view.claims_omitted, claimAfter: view.claims_next_after, through: view.through,
      now: view.server_now, ttlSecs: view.claim_ttl_secs, entries: view.entries,
    }));
    const moreTasks = view.tasks_next_after ? link("More tasks", "plan", {
      ref: plan.id, tab: "tasks", taskAfter: view.tasks_next_after, taskThrough: view.through,
      taskCeiling: JSON.stringify(view.task_ceiling), claimThrough: view.through,
    }, "small") : null;
    const moreClaims = view.claims_next_after
      ? link("More claims", "claims",
        { plan: plan.id, after: JSON.stringify(view.claims_next_after), through: view.through }, "small")
      : null;
    aside.append(panel("Tasks", add(el("div"), asideCards,
      add(el("div", "entry-refs"),
        link("Manage tasks", "plan", { ref: plan.id, tab: "tasks", claimThrough: view.through }, "small"),
        moreTasks, moreClaims))));
    add(layout, body, aside); page.append(layout);
    const entries = view.entries || [];
    if (entries.length) {
      page.append(panel("Recent entries", add(el("div", "entry-list"), entries.map(record => entryCard(record)),
        omitted(view.entries_omitted, "entries"), link("All entries", "plan", { ref: plan.id, tab: "entries" }))));
    }
    return page;
  }
  function historyPage(data, plan) {
    const selector = el("form", "filters revision-filters");
    const from = field("From revision", "from", "1", { type: "number", required: true });
    const to = field("To revision", "to", String(plan.head_revision), { type: "number", required: true });
    for (const input of [from.input, to.input]) {
      input.min = "1"; input.max = String(plan.head_revision); input.step = "1";
    }
    const compare = focusKey(el("button", "primary", "Compare revisions"), `compare:${plan.id}`);
    compare.type = "submit";
    add(selector, from.wrapper, to.wrapper, compare);
    selector.addEventListener("submit", event => {
      event.preventDefault();
      const start = from.input.value, end = to.input.value;
      if (!/^[1-9]\d*$/.test(start) || !/^[1-9]\d*$/.test(end) || BigInt(start) > BigInt(end)
        || BigInt(end) > BigInt(plan.head_revision)) {
        formStatus(selector, "Choose revisions from 1 through the current head, with the earlier revision first.");
        return;
      }
      navigate("plan", { ref: `${plan.id}@${start}..${end}` });
    });
    const list = el("ol", "history-list");
    const revisions = collection(data, "revisions");
    for (const revision of revisions) {
      const item = el("li");
      const details = add(el("div"), refLink(revision.id),
        add(el("p"), actorMark({ ...revision, vendor: harnessVendor(revision.actor?.harness) }),
          el("span", "", actorName(revision.actor)), el("span", "", ` · ${revision.source}`)),
        dom.linkified("p", "", revision.summary, { plan: plan.id }));
      const number = Number(String(revision.id).split("@")[1]);
      add(item, details,
        number > 1 ? refLink(`${plan.id}@${number - 1}..${number}`, "View diff", "small") : null,
        timeNode(revision.created_at));
      list.append(item);
    }
    const page = panel("Revision history", add(el("div"), retainForm(selector, `diff-selector:${plan.id}`),
      list.childElementCount ? list : empty("No revisions.")));
    page.append(omitted(data?.omitted, "revisions") || el("span"));
    const cursor = nextAfter(data);
    if (cursor !== null) {
      page.append(link("Next revisions", "plan", pageParams({ ref: plan.id, tab: "history" }, data), "button compact"));
    }
    return page;
  }
  function commitsPage(commits, count, plan) {
    const list = el("ol", "commit-list");
    for (const commit of commits) {
      const item = el("li", "commit-row");
      item.id = commitAnchor(commit.oid); item.dataset.anchor = item.id;
      add(item,
        refLink(commit.oid, commit.oid, "mono", { plan: plan || commit.plans[0]?.plan_id, repo_key: commit.repo_key }),
        dom.linkified("p", "", commit.subject,
          { plan: plan || commit.plans[0]?.plan_id, repo_key: commit.repo_key }),
        add(el("p", "muted small"), el("span", "", `${commit.author} · `),
          timeNode(commit.committed_at),
          el("span", "", ` · ${commit.files} files · +${commit.insertions} −${commit.deletions}`)));
      if (commit.coauthors?.length) {
        item.append(add(el("p", "small coauthor-list"), commit.coauthors.map(author => {
          const label = `${author.model} · ${author.harness} · ${author.email}`;
          return add(el("span", "coauthor"), agentMark(harnessVendor(author.harness), label),
            el("span", "", `${author.harness} (${author.model})`));
        })));
      }
      if (commit.plans?.length) {
        const links = commit.plans.map(value => refLink(
          value.task_ordinal ? `${value.plan_id}.${value.task_ordinal}` : value.plan_id));
        item.append(add(el("div", "entry-refs"), links));
      }
      list.append(item);
    }
    return panel("Linked commits", add(el("div"),
      list.childElementCount ? list : empty("No linked commits."), omitted(count, "commits")));
  }

  return { planTabs, sanitizedMarkup, renderPlan, historyPage, commitsPage };
}
