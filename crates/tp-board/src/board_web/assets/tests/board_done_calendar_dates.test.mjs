import { it } from "node:test";
import assert from "node:assert/strict";
import { calendarMonth, dayKey, localDate, monthKey, parseCalendarDay, shiftMonth } from "../pages/done_calendar_dates.js";

it("calendar_month_defaults_and_recovers_invalid_values_to_the_supplied_local_now", () => {
  const now = new Date(2026, 9, 15, 13).getTime();
  assert.equal(monthKey(calendarMonth(undefined, now)), "2026-10");
  assert.equal(monthKey(calendarMonth("2026-13", now)), "2026-10");
  assert.equal(monthKey(calendarMonth("invalid", now)), "2026-10");
  assert.equal(monthKey(calendarMonth(new Date(Number.NaN), now)), "2026-10");
});

it("calendar_dates_keep_years_one_to_ninety_nine_and_reject_impossible_days", () => {
  const early = localDate(7, 3, 9);
  assert.equal(monthKey(early), "0007-04");
  assert.equal(dayKey(early), "0007-04-09");
  assert.equal(parseCalendarDay("2026-02-30"), null);
  assert.equal(parseCalendarDay("0000-01-01"), null);
  assert.equal(dayKey(parseCalendarDay("2026-04-03")), "2026-04-03");
  assert.throws(() => localDate(2026, 1, 30), RangeError);
});

it("month_navigation_clamps_at_the_supported_year_bounds", () => {
  const first = calendarMonth("0001-01"), last = calendarMonth("9999-12");
  assert.equal(monthKey(shiftMonth(first, -1)), "0001-01");
  assert.equal(monthKey(shiftMonth(first, 1)), "0001-02");
  assert.equal(monthKey(shiftMonth(last, 1)), "9999-12");
  assert.equal(monthKey(shiftMonth(last, -1)), "9999-11");
  assert.throws(() => shiftMonth(first, 0.5), RangeError);
});
