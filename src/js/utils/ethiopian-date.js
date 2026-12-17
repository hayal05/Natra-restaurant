/**
 * Ethiopian calendar date, for the cashier's reminder in the top bar only.
 * It is display-only: nothing in the app stores or calculates with it. Every operational date
 * (sales, expenses, reports, month closing) stays on the normal calendar.
 */

// Amharic month names (the 13th, ጳጉሜን, has 5 days, or 6 in a leap year).
const MONTHS = ["መስከረም", "ጥቅምት", "ህዳር", "ታህሳስ", "ጥር", "የካቲት", "መጋቢት", "ሚያዝያ", "ግንቦት", "ሰኔ", "ሐምሌ", "ነሐሴ", "ጳጉሜን"];

// Julian day number of a Gregorian calendar day.
function gregorianToJdn(year, month, day) {
  const a = Math.floor((14 - month) / 12);
  const y = year + 4800 - a;
  const m = month + 12 * a - 3;
  return day + Math.floor((153 * m + 2) / 5) + 365 * y + Math.floor(y / 4) - Math.floor(y / 100) + Math.floor(y / 400) - 32045;
}

/** The Ethiopian year, month (1-13) and day for a JavaScript Date (its local calendar day). */
export function toEthiopian(date = new Date()) {
  const jdn = gregorianToJdn(date.getFullYear(), date.getMonth() + 1, date.getDate());
  const since = jdn - 1723856;
  const r = since % 1461;
  const n = (r % 365) + 365 * Math.floor(r / 1460);
  return {
    year: 4 * Math.floor(since / 1461) + Math.floor(r / 365) - Math.floor(r / 1460),
    month: Math.floor(n / 30) + 1,
    day: (n % 30) + 1,
  };
}

/** For example "ታህሳስ 08 2019 ዓ.ም". */
export function formatEthiopianDate(date = new Date()) {
  const { year, month, day } = toEthiopian(date);
  return `${MONTHS[month - 1]} ${String(day).padStart(2, "0")} ${year} ዓ.ም`;
}

/**
 * Fills `el` with today's Ethiopian date and keeps it right: it repaints just after local midnight and when the
 * window becomes visible again (a computer left running overnight or woken from sleep).
 */
export function mountEthiopianDate(el) {
  const paint = () => { el.textContent = formatEthiopianDate(new Date()); };
  const scheduleNextMidnight = () => {
    const now = new Date();
    const next = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1, 0, 0, 1);
    setTimeout(() => { paint(); scheduleNextMidnight(); }, next - now);
  };
  paint();
  scheduleNextMidnight();
  document.addEventListener("visibilitychange", () => { if (!document.hidden) paint(); });
}
