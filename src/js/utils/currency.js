/**
 * Integer money (see src-tauri/src/money.rs).
 *
 * The backend stores and calculates every amount as whole "minor units"
 * (19.99 is 1999 at the default scale of 100). The UI follows the same rule:
 * amounts that come from the backend are minor units, amounts sent to the
 * backend are minor units, and all adding/multiplying happens on integers.
 * Decimals appear only at the edges: `parseMoney` (what the user typed) and
 * `formatMoney` / `formatNumber` (what is shown).
 *
 * `scale` = minor units per major unit (1, 10, 100 or 1000). It comes from
 * `settings.currency_scale`; `state.js` keeps it in sync via
 * `setCurrencyScale`, so callers normally never pass it.
 */

export const DEFAULT_SCALE = 100;
const VALID_SCALES = [1, 10, 100, 1000];

let currentScale = DEFAULT_SCALE;

/** Sets the app-wide scale (ignored unless it is a supported value). */
export function setCurrencyScale(scale) {
  if (VALID_SCALES.includes(scale)) currentScale = scale;
}

export function getCurrencyScale() {
  return currentScale;
}

/** Decimal places for a scale: 1 -> 0, 10 -> 1, 100 -> 2, 1000 -> 3. */
export function scaleDecimals(scale = currentScale) {
  let d = 0;
  for (let s = scale; s > 1 && s % 10 === 0; s /= 10) d += 1;
  return d;
}

function isMinor(value) {
  return Number.isSafeInteger(value);
}

/**
 * Exact plain-text amount from minor units, e.g. 1999 -> "19.99",
 * -5 -> "-0.05", 2000 -> "20.00". Integer arithmetic only. For input
 * fields and exports (no currency symbol, no thousands separators).
 */
export function formatNumber(minor, scale = currentScale) {
  const value = minor ?? 0;
  const d = scaleDecimals(scale);
  if (!isMinor(value)) return d === 0 ? "0" : `0.${"0".repeat(d)}`;
  const abs = Math.abs(value);
  const whole = Math.floor(abs / scale);
  const frac = abs % scale;
  const sign = value < 0 ? "-" : "";
  return d === 0 ? `${sign}${whole}` : `${sign}${whole}.${String(frac).padStart(d, "0")}`;
}

/**
 * Amount with thousands separators and no currency symbol, always with the currency's decimals,
 * e.g. 14100000 -> "141,000.00". Used where the currency code is shown separately, such as the middle
 * of the sales mix donut.
 */
export function formatAmountGrouped(minor, scale = currentScale) {
  const value = minor ?? 0;
  const d = scaleDecimals(scale);
  if (!isMinor(value)) return formatNumber(0, scale);
  return new Intl.NumberFormat(undefined, { minimumFractionDigits: d, maximumFractionDigits: d }).format(value / scale);
}

/**
 * Formats minor units as currency for display, e.g. 1999 -> "$19.99".
 * The currency code comes from the settings store.
 */
export function formatMoney(minor, currency = "USD", scale = currentScale) {
  const value = minor ?? 0;
  const d = scaleDecimals(scale);
  if (!isMinor(value)) return formatNumber(0, scale);
  try {
    return new Intl.NumberFormat(undefined, {
      style: "currency",
      currency,
      minimumFractionDigits: d,
      maximumFractionDigits: d,
    }).format(value / scale);
  } catch {
    return formatNumber(value, scale);
  }
}

/**
 * Parses what a person typed into minor units, or `null` if it isn't a
 * valid amount. Accepts "19.99", ".5", "1,234.50" (a comma is only a
 * thousands separator, so "19,99" is refused). More decimals than the currency has are
 * rounded half away from zero ("1.005" -> 101), done on the digits so there
 * is no float error. Negative amounts are refused unless `allowNegative`.
 */
export function parseMoney(text, scale = currentScale, { allowNegative = false } = {}) {
  if (typeof text === "number") return toMinor(text, scale, { allowNegative });
  if (typeof text !== "string") return null;
  let t = text.trim().replace(/\s+/g, "");
  let negative = false;
  if (t.startsWith("-")) {
    negative = true;
    t = t.slice(1);
  }
  if (negative && !allowNegative) return null;
  if (t.includes(",")) {
    if (!/^\d{1,3}(,\d{3})+(\.\d*)?$/.test(t)) return null;
    t = t.replace(/,/g, "");
  }
  const m = /^(\d*)(?:\.(\d*))?$/.exec(t);
  if (!m || (m[1] === "" && (m[2] === undefined || m[2] === ""))) return null;
  const d = scaleDecimals(scale);
  const whole = m[1] === "" ? 0 : Number(m[1]);
  const fracDigits = m[2] ?? "";
  const frac = d === 0 ? 0 : Number((fracDigits + "0".repeat(d)).slice(0, d));
  const roundUp = fracDigits.length > d && fracDigits[d] >= "5" ? 1 : 0;
  const minor = whole * scale + frac + roundUp;
  if (!isMinor(minor)) return null;
  return negative ? (minor === 0 ? 0 : -minor) : minor;
}

/**
 * Converts a decimal number to minor units with the same rule as the
 * backend (`money::to_minor`): round half away from zero, with a tiny nudge
 * so float artifacts like 1.005 round to 101. `null` for NaN/Infinity/huge.
 */
export function toMinor(amount, scale = currentScale, { allowNegative = true } = {}) {
  if (typeof amount !== "number" || !Number.isFinite(amount)) return null;
  const scaled = amount * scale;
  const nudged = scaled + Math.sign(scaled) * 1e-9;
  const rounded = Math.sign(nudged) * Math.round(Math.abs(nudged));
  if (!isMinor(rounded)) return null;
  if (rounded < 0 && !allowNegative) return null;
  return rounded === 0 ? 0 : rounded;
}

/** Minor units as a plain decimal number (display math only, never stored). */
export function toMajor(minor, scale = currentScale) {
  return (minor ?? 0) / scale;
}

/**
 * `unitMinor * quantity` in minor units. Both must be whole numbers; an
 * amount too large to stay exact returns `null` instead of a wrong total.
 */
export function multiplyMinor(unitMinor, quantity) {
  const product = unitMinor * quantity;
  return isMinor(unitMinor) && Number.isInteger(quantity) && isMinor(product) ? product : null;
}

/** Sum of minor-unit amounts, or `null` if it would not stay exact. */
export function sumMinor(amounts) {
  let total = 0;
  for (const a of amounts) {
    if (!isMinor(a)) return null;
    total += a;
    if (!isMinor(total)) return null;
  }
  return total;
}
