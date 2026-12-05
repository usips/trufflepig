function validDate(value) {
  return value instanceof Date && Number.isFinite(value.getTime());
}

function supportedYear(year) {
  return year >= 1 && year <= 9999;
}

export function localDate(year, monthIndex, day = 1) {
  if (!Number.isInteger(year) || !supportedYear(year) || !Number.isInteger(monthIndex)
    || monthIndex < 0 || monthIndex > 11 || !Number.isInteger(day) || day < 1 || day > 31) {
    throw new RangeError("Choose a valid local calendar date.");
  }
  const date = new Date(0);
  date.setFullYear(year, monthIndex, day);
  date.setHours(0, 0, 0, 0);
  if (!validDate(date) || date.getFullYear() !== year
    || date.getMonth() !== monthIndex || date.getDate() !== day) {
    throw new RangeError("Choose a valid local calendar date.");
  }
  return date;
}

export function dayKey(date) {
  if (!validDate(date) || !supportedYear(date.getFullYear())) {
    throw new RangeError("Choose a valid calendar date.");
  }
  return `${String(date.getFullYear()).padStart(4, "0")}-${String(date.getMonth() + 1).padStart(2, "0")}-${String(date.getDate()).padStart(2, "0")}`;
}

export function parseCalendarDay(value) {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(String(value || ""));
  if (!match) return null;
  try {
    return localDate(Number(match[1]), Number(match[2]) - 1, Number(match[3]));
  } catch (_) {
    return null;
  }
}

export function calendarMonth(value, nowMs = Date.now()) {
  let selected = null;
  if (typeof value === "string") {
    const match = /^(\d{4})-(\d{2})$/.exec(value);
    if (match) {
      const year = Number(match[1]), month = Number(match[2]);
      if (supportedYear(year) && month >= 1 && month <= 12) selected = localDate(year, month - 1);
    }
  } else if (validDate(value) && supportedYear(value.getFullYear())) {
    selected = localDate(value.getFullYear(), value.getMonth());
  }
  if (selected) return selected;
  const now = new Date(nowMs);
  if (!validDate(now) || !supportedYear(now.getFullYear())) {
    throw new RangeError("The current calendar date is out of range.");
  }
  return localDate(now.getFullYear(), now.getMonth());
}

export function monthKey(date) {
  if (!validDate(date)) throw new RangeError("Choose a valid calendar date.");
  const year = date.getFullYear();
  if (!supportedYear(year)) throw new RangeError("Calendar year is out of range.");
  return `${String(year).padStart(4, "0")}-${String(date.getMonth() + 1).padStart(2, "0")}`;
}

export function shiftMonth(date, delta) {
  if (!validDate(date) || !supportedYear(date.getFullYear()) || !Number.isSafeInteger(delta)) {
    throw new RangeError("Choose a valid calendar month and offset.");
  }
  const absoluteMonth = (date.getFullYear() - 1) * 12 + date.getMonth();
  const lastMonth = 9999 * 12 - 1;
  const shiftedMonth = Math.max(0, Math.min(lastMonth, absoluteMonth + delta));
  return localDate(Math.floor(shiftedMonth / 12) + 1, shiftedMonth % 12);
}
