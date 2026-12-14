import { calendarMonth, dayKey, localDate, monthKey, parseCalendarDay, shiftMonth } from "./done_calendar_dates.js";
import { recipientMark } from "../marks/agent_marks.js";

const PREVIEW_LIMIT = 3;

export function createDonePage({ state, dom, navigate }) {
  const { el, add, empty, link, refLink, title, focusKey, retainForm, markFormSaved } = dom;

  function correctedNow() {
    return Date.now() + (Number.isFinite(state.clockOffsetMs) ? state.clockOffsetMs : 0);
  }

  function doneDate(task) {
    const value = task?.done_at;
    if ((typeof value !== "number" && typeof value !== "string")
      || (typeof value === "string" && !value.trim())) return null;
    const date = new Date(Number(value) * 1000);
    return Number.isFinite(date.getTime()) ? date : null;
  }

  function taskPreview(task) {
    const target = refLink(task.id, `${task.id} · ${task.title.trim()}`, "done-task-link");
    return task.assignee
      ? add(el("div", "done-assigned-task"), recipientMark(task.assignee), target)
      : target;
  }

  function routeLink(label, route, { month, day = null, before = null, focus = null } = {}, className = "") {
    return link(label, route.view, { ...route, month, day, before, focus }, className);
  }

  function monthControls(month, route, key) {
    const toolbar = el("div", "done-calendar-toolbar");
    const nav = el("nav", "done-calendar-nav");
    nav.setAttribute("aria-label", "Done calendar navigation");
    const todayKey = monthKey(calendarMonth(null, correctedNow()));
    const previous = monthKey(shiftMonth(month, -1));
    const next = monthKey(shiftMonth(month, 1));
    const previousControl = previous === key
      ? el("span", "button compact disabled", "Previous month")
      : routeLink("Previous month", route, { month: previous }, "button compact");
    const todayControl = routeLink("Today", route, { month: todayKey }, "button compact");
    if (todayKey === key) todayControl.setAttribute("aria-current", "date");
    const nextControl = next === key
      ? el("span", "button compact disabled", "Next month")
      : routeLink("Next month", route, { month: next }, "button compact");
    nav.append(previousControl, todayControl, nextControl);

    const jump = el("form", "done-calendar-jump");
    const label = el("label", "", "Jump to month");
    const input = el("input");
    input.type = "month";
    input.min = "0001-01";
    input.max = "9999-12";
    input.required = true;
    input.id = "done-calendar-month";
    input.name = "month";
    input.value = key;
    focusKey(input, "done-calendar-month");
    label.htmlFor = input.id;
    const submit = el("button", "compact", "Go");
    submit.type = "submit";
    jump.append(label, input, submit);
    jump.addEventListener("submit", event => {
      event.preventDefault();
      if (!/^\d{4}-(0[1-9]|1[0-2])$/.test(input.value)) return;
      markFormSaved(jump, toolbar);
      state.formDrafts.delete(jump.dataset.draftKey);
      navigate(route.view, { ...route, month: input.value, day: null, before: null, focus: null });
    });
    toolbar.append(nav, retainForm(jump,
      `done-calendar-month:${route.project || "all"}:${route.ref || route.view}:${key}`));
    return toolbar;
  }

  function dailyAgenda(data, route, month, key, selected) {
    const page = el("section", "done-day-agenda");
    page.id = "done-day-agenda";
    const label = selected.toLocaleDateString(undefined, {
      weekday: "long", month: "long", day: "numeric", year: "numeric",
    });
    const tasks = Array.isArray(data.tasks) ? data.tasks : [];
    const list = el("ul", "done-day-task-list");
    for (const task of tasks) list.append(add(el("li", "done-day-task"), taskPreview(task)));
    page.append(
      el("h2", "done-day-heading", `${label} · ${tasks.length} completed`),
      routeLink(`Back to ${month.toLocaleDateString(undefined, { month: "long", year: "numeric" })}`,
        route, { month: key }, "button"),
      tasks.length ? list : empty("No completed tasks on this date.")
    );
    return page;
  }

  function calendarDay(date, tasks, route, monthKeyValue, todayKey) {
    const key = dayKey(date);
    const dateLabel = date.toLocaleDateString(undefined, { weekday: "long", month: "long", day: "numeric" });
    const count = tasks.length;
    const cell = el("li", `done-calendar-day${count ? " has-completions" : " is-empty"}`);
    cell.dataset.day = key;
    if (key === todayKey) cell.classList.toggle("is-today", true);
    const heading = el("div", "done-calendar-day-heading");
    if (count) {
      const dateLink = routeLink(String(date.getDate()), route,
        { month: monthKeyValue, day: key, focus: "done-day-agenda" }, "done-calendar-date");
      dateLink.setAttribute("aria-label", `${dateLabel}, ${count} completed task${count === 1 ? "" : "s"}`);
      if (key === todayKey) dateLink.setAttribute("aria-current", "date");
      heading.append(dateLink);
    } else {
      heading.append(el("span", "done-calendar-date", String(date.getDate())));
    }
    const longDate = count
      ? routeLink(dateLabel, route, { month: monthKeyValue, day: key, focus: "done-day-agenda" },
        "done-calendar-long-date")
      : el("span", "done-calendar-long-date", dateLabel);
    if (count && key === todayKey) longDate.setAttribute("aria-current", "date");
    heading.append(longDate);
    if (count) {
      const countNode = el("span", "done-calendar-count", `${count} done`);
      countNode.setAttribute("aria-label", `${count} completed task${count === 1 ? "" : "s"}`);
      heading.append(countNode);
    }
    cell.append(heading);
    for (const task of tasks.slice(0, PREVIEW_LIMIT)) {
      const item = el("div", "done-calendar-preview");
      item.append(taskPreview(task));
      cell.append(item);
    }
    if (count > PREVIEW_LIMIT) {
      const more = routeLink(`View all ${count}`, route,
        { month: monthKeyValue, day: key, focus: "done-day-agenda" },
        "done-calendar-all button compact");
      more.setAttribute("aria-label", `View all ${count} completed tasks from ${dateLabel}`);
      cell.append(more);
    }
    return cell;
  }

  function monthCalendar(data, route) {
    const nowMs = correctedNow();
    const month = calendarMonth(data.month || route.month, nowMs);
    const key = data.month || monthKey(month);
    const year = month.getFullYear(), monthIndex = month.getMonth();
    const firstDay = localDate(year, monthIndex, 1);
    const weekdayOffset = (firstDay.getDay() + 6) % 7;
    const leapYear = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
    const daysInMonth = [31, leapYear ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][monthIndex];
    const weekCount = Math.ceil((weekdayOffset + daysInMonth) / 7);
    const currentDay = dayKey(new Date(nowMs));
    const byDay = new Map();
    for (const task of Array.isArray(data.tasks) ? data.tasks : []) {
      const date = doneDate(task);
      if (!date || date.getFullYear() !== month.getFullYear() || date.getMonth() !== month.getMonth()) continue;
      let taskDay;
      try { taskDay = dayKey(date); } catch (_) { continue; }
      if (!byDay.has(taskDay)) byDay.set(taskDay, []);
      byDay.get(taskDay).push(task);
    }

    const calendar = el("section", "done-calendar");
    const monthLabel = month.toLocaleDateString(undefined, { month: "long", year: "numeric" });
    calendar.append(el("h2", "done-calendar-heading", monthLabel), monthControls(month, route, monthKey(month)));
    const weekdays = el("div", "done-calendar-weekdays");
    weekdays.setAttribute("aria-hidden", "true");
    for (const day of ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"]) {
      const short = day.slice(0, 3);
      const heading = el("span", "done-calendar-weekday", short);
      heading.title = day;
      weekdays.append(heading);
    }
    const grid = el("ol", "done-calendar-grid");
    grid.setAttribute("aria-label", `${monthLabel} completed tasks, Monday first`);
    for (let index = 0; index < weekCount * 7; index++) {
      const dayNumber = index - weekdayOffset + 1;
      if (dayNumber < 1 || dayNumber > daysInMonth) {
        const outside = el("li", "done-calendar-day outside-month");
        outside.setAttribute("aria-hidden", "true");
        grid.append(outside);
        continue;
      }
      const date = localDate(year, monthIndex, dayNumber);
      grid.append(calendarDay(date, byDay.get(dayKey(date)) || [], route, key, currentDay));
    }
    calendar.append(weekdays, grid);
    if (!byDay.size) calendar.append(empty(`No completed tasks in ${monthLabel}.`));
    calendar.append(routeLink("Browse undated completions", route, { month: "undated" }, "done-calendar-undated small"));
    return calendar;
  }

  function undatedTasks(data, route) {
    const nowMonth = calendarMonth(null, correctedNow());
    const page = el("section", "done-undated");
    const tasks = Array.isArray(data.tasks) ? data.tasks : [];
    const list = el("ul", "done-undated-list");
    for (const task of tasks) list.append(add(el("li", "done-undated-task"), taskPreview(task)));
    page.append(
      el("h2", "", "Completed tasks without a completion date"),
      routeLink("Back to Done calendar", route, { month: monthKey(nowMonth) }, "button"),
      tasks.length ? list : empty("No completed tasks are missing a completion date.")
    );
    if (data.next_before) page.append(routeLink("Load older", route, {
      month: "undated", before: JSON.stringify(data.next_before),
    }, "button"));
    if (route.before) page.append(routeLink("Latest Done", route, { month: "undated" }, "button"));
    return page;
  }

  function doneTasks(data, route) {
    if (route.month === "undated" || data.month === "undated") return undatedTasks(data, route);
    const month = calendarMonth(data.month || route.month, correctedNow());
    const key = monthKey(month);
    const selected = parseCalendarDay(data.day);
    return selected ? dailyAgenda(data, route, month, key, selected) : monthCalendar(data, route);
  }

  function renderDone(data, route) {
    return add(el("div", "done-page"),
      title("Done", ""),
      doneTasks(data, route));
  }
  return { doneTasks, renderDone };
}
