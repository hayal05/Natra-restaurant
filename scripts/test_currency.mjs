// Run: node scripts/test_currency.mjs   (no dependencies)
import assert from "node:assert/strict";
import {
  setCurrencyScale, getCurrencyScale, scaleDecimals, formatNumber, formatMoney,
  parseMoney, toMinor, toMajor, multiplyMinor, sumMinor,
} from "../src/js/utils/currency.js";

let n = 0;
const t = (name, fn) => { fn(); n += 1; };

t("scale decimals", () => {
  assert.deepEqual([1, 10, 100, 1000].map(scaleDecimals), [0, 1, 2, 3]);
});
t("formatNumber is exact", () => {
  assert.equal(formatNumber(1999), "19.99");
  assert.equal(formatNumber(2000), "20.00");
  assert.equal(formatNumber(5), "0.05");
  assert.equal(formatNumber(-5), "-0.05");
  assert.equal(formatNumber(0), "0.00");
  assert.equal(formatNumber(null), "0.00");
  assert.equal(formatNumber(undefined), "0.00");
  assert.equal(formatNumber(12345678912), "123456789.12");
  assert.equal(formatNumber(1999, 1), "1999");
  assert.equal(formatNumber(1999, 10), "199.9");
  assert.equal(formatNumber(1999, 1000), "1.999");
  assert.equal(formatNumber(1.5), "0.00"); // not a whole number of minor units: refused
});
t("formatMoney shows currency with the scale's decimals", () => {
  const s = formatMoney(1999, "USD");
  assert.ok(s.includes("19.99"), s);
  assert.ok(formatMoney(2000, "USD").includes("20.00"));
  assert.ok(formatMoney(null, "USD").includes("0.00"));
  assert.ok(formatMoney(1999, "USD", 1).includes("1,999") && !formatMoney(1999, "USD", 1).includes("."));
  assert.equal(formatMoney(150, "NOT-A-CODE"), "1.50"); // bad code falls back to the plain number
});
t("parseMoney valid input", () => {
  assert.equal(parseMoney("19.99"), 1999);
  assert.equal(parseMoney("20"), 2000);
  assert.equal(parseMoney(" 2.5 "), 250);
  assert.equal(parseMoney(".5"), 50);
  assert.equal(parseMoney("5."), 500);
  assert.equal(parseMoney("0"), 0);
  assert.equal(parseMoney("0.01"), 1);
  assert.equal(parseMoney("1,234.50"), 123450);
  assert.equal(parseMoney("1 234.50"), 123450);
  assert.equal(parseMoney("123456789.12"), 12345678912);
});
t("parseMoney rounds half away from zero on the digits", () => {
  assert.equal(parseMoney("1.005"), 101);
  assert.equal(parseMoney("2.675"), 268);
  assert.equal(parseMoney("1.004"), 100);
  assert.equal(parseMoney("0.995"), 100);
  assert.equal(parseMoney("0.994999"), 99);
  assert.equal(parseMoney("-1.005", 100, { allowNegative: true }), -101);
});
t("parseMoney invalid input", () => {
  for (const bad of ["", "   ", ".", "abc", "1.2.3", "19,99", "1,23", "12,34,567", "-5", "1e3", "$5", "5 USD", null, undefined, {}, "9".repeat(20)]) {
    assert.equal(parseMoney(bad), null, String(bad));
  }
  assert.equal(parseMoney("-0", 100, { allowNegative: true }), 0);
});
t("parseMoney with other scales", () => {
  assert.equal(parseMoney("19", 1), 19);
  assert.equal(parseMoney("19.5", 1), 20);
  assert.equal(parseMoney("19.4", 1), 19);
  assert.equal(parseMoney("1.2345", 1000), 1235);
  assert.equal(parseMoney("1.5", 10), 15);
});
t("round trip text -> minor -> text", () => {
  for (const s of ["0.00", "0.01", "0.10", "19.99", "100.00", "99999.99", "1234567.89"]) {
    assert.equal(formatNumber(parseMoney(s)), s);
  }
  for (let i = 0; i < 5000; i++) assert.equal(parseMoney(formatNumber(i)), i);
});
t("toMinor matches the backend rule", () => {
  assert.equal(toMinor(0.1 + 0.2), 30);
  assert.equal(toMinor(19.99), 1999);
  assert.equal(toMinor(1.005), 101);
  assert.equal(toMinor(2.675), 268);
  assert.equal(toMinor(0.005), 1);
  assert.equal(toMinor(-0.005), -1);
  assert.equal(toMinor(-0.0), 0);
  assert.equal(toMinor(123456789.12), 12345678912);
  assert.equal(toMinor(NaN), null);
  assert.equal(toMinor(Infinity), null);
  assert.equal(toMinor(1e18), null);
  assert.equal(toMinor("5"), null);
  assert.equal(toMinor(-1, 100, { allowNegative: false }), null);
  assert.equal(parseMoney(19.99), 1999); // numbers go through toMinor
});
t("toMajor, multiplyMinor, sumMinor are exact", () => {
  assert.equal(toMajor(1999), 19.99);
  assert.equal(toMajor(null), 0);
  assert.equal(multiplyMinor(1999, 3), 5997);
  assert.equal(multiplyMinor(10, 1000) , 10000);
  assert.equal(multiplyMinor(1999, 1.5), null);
  assert.equal(multiplyMinor(Number.MAX_SAFE_INTEGER, 2), null);
  // 1000 lines of 0.10 add to exactly 100.00 (floats give 99.9999999999986)
  assert.equal(sumMinor(Array(1000).fill(10)), 10000);
  assert.equal(formatNumber(sumMinor(Array(1000).fill(10))), "100.00");
  assert.equal(sumMinor([]), 0);
  assert.equal(sumMinor([1, 2.5]), null);
  assert.equal(sumMinor([Number.MAX_SAFE_INTEGER, 1]), null);
});
t("cart math as used by pos.js is exact (P1-66)", () => {
  const cart = [{ price: 1999, quantity: 3 }, { price: 5, quantity: 7 }, { price: 10, quantity: 1000 }];
  const lines = cart.map((l) => multiplyMinor(l.price, l.quantity));
  assert.deepEqual(lines, [5997, 35, 10000]);
  const total = sumMinor(lines);
  assert.equal(total, 16032);
  assert.equal(formatNumber(total), "160.32");
  // a runaway quantity makes the line (and the cart) null instead of a wrong number
  assert.equal(sumMinor([multiplyMinor(1999, 1e15), 100]), null);
  assert.equal(formatNumber(parseMoney("19.99") * 3), "59.97");
});
t("setCurrencyScale only accepts supported values", () => {
  assert.equal(getCurrencyScale(), 100);
  setCurrencyScale(1000);
  assert.equal(formatNumber(1999), "1.999");
  assert.equal(parseMoney("1.5"), 1500);
  setCurrencyScale(7); setCurrencyScale(undefined); setCurrencyScale(null);
  assert.equal(getCurrencyScale(), 1000);
  setCurrencyScale(100);
  assert.equal(formatNumber(1999), "19.99");
});

console.log(`currency.js: ${n} test groups passed`);
