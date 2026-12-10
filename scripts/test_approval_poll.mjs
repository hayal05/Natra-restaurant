// Run: node scripts/test_approval_poll.mjs   (no dependencies; fake timers, no waiting)
import assert from "node:assert/strict";
import {
  DEFAULT_INTERVAL_MS, MIN_INTERVAL_MS, MAX_INTERVAL_MS, clampInterval, nextDelay, pollDecision, createApprovalPoller,
} from "../src/js/utils/approval-poll.js";

let n = 0;
const t = async (name, fn) => { await fn(); n += 1; };
const MIN = 60 * 1000;
const err = (code) => `validation error: license request: ${code}`;

/** A scheduler that never waits: `fire()` runs the one pending timer and awaits it. */
function fakeClock() {
  const timers = new Map();
  let next = 1;
  return {
    setTimer: (fn, ms) => { const id = next++; timers.set(id, { fn, ms }); return id; },
    clearTimer: (id) => timers.delete(id),
    pending: () => [...timers.values()],
    async fire() {
      const [id, entry] = [...timers.entries()][0];
      timers.delete(id);
      await entry.fn();
    },
  };
}

function setup(outcomes, extra = {}) {
  const clock = fakeClock();
  const log = [];
  const delays = [];
  const calls = { n: 0 };
  const poller = createApprovalPoller({
    check: async () => { calls.n += 1; const o = outcomes.shift(); return typeof o === "function" ? o() : o; },
    setTimer: (fn, ms) => { delays.push(ms); return clock.setTimer(fn, ms); },
    clearTimer: clock.clearTimer,
    log: (line) => log.push(line),
    ...extra,
  });
  return { clock, log, delays, calls, poller };
}

await t("interval is clamped: never faster than a minute, default five", () => {
  assert.equal(DEFAULT_INTERVAL_MS, 5 * MIN);
  assert.equal(MIN_INTERVAL_MS, MIN);
  assert.equal(clampInterval(1000), MIN);
  assert.equal(clampInterval(0), MIN);
  assert.equal(clampInterval(-5), MIN);
  assert.equal(clampInterval(10 * MIN), 10 * MIN);
  assert.equal(clampInterval(10 * 60 * MIN), MAX_INTERVAL_MS);
  for (const bad of [NaN, undefined, "abc", Infinity]) assert.equal(clampInterval(bad), DEFAULT_INTERVAL_MS, String(bad));
});

await t("backoff doubles and is capped", () => {
  assert.equal(nextDelay(5 * MIN, 0), 5 * MIN);
  assert.equal(nextDelay(5 * MIN, 1), 10 * MIN);
  assert.equal(nextDelay(5 * MIN, 2), 20 * MIN);
  assert.equal(nextDelay(5 * MIN, 3), MAX_INTERVAL_MS);
  assert.equal(nextDelay(5 * MIN, 99), MAX_INTERVAL_MS);
  assert.equal(nextDelay(1, 0), MIN); // base is clamped first
});

await t("decisions", () => {
  assert.equal(pollDecision({ result: { status: "pending", activated: false } }), "continue");
  assert.equal(pollDecision({ skipped: true }), "continue");
  for (const code of ["offline", "timeout", "network", "too_big", "bad_response", "rate_limited"]) {
    assert.equal(pollDecision({ error: err(code) }), "backoff", code);
  }
  for (const code of ["no_request", "machine_id", "storage", "refused", "invalid: x"]) {
    assert.equal(pollDecision({ error: err(code) }), "stop", code);
  }
  assert.equal(pollDecision({ error: "something unexpected" }), "stop");
  for (const result of [
    { status: "approved", activated: true },
    { status: "approved", activated: false, key_error: "bad_signature" },
    { status: "rejected", reason: "" },
    { status: "unknown" },
    { status: "pending", activated: true }, // cannot happen, but never keep polling after an activation
  ]) assert.equal(pollDecision({ result }), "stop", JSON.stringify(result));
  for (const bad of [null, undefined, 5, {}, { result: null }]) assert.equal(pollDecision(bad), "stop", String(bad));
});

await t("keeps asking while pending, at the normal interval, until approved", async () => {
  const pending = { result: { status: "pending", activated: false } };
  const done = { result: { status: "approved", activated: true } };
  const { clock, log, delays, calls, poller } = setup([pending, pending, done]);
  poller.start();
  assert.equal(poller.isRunning(), true);
  assert.deepEqual(delays, [5 * MIN]);
  assert.equal(calls.n, 0, "nothing is sent at start");
  await clock.fire();
  await clock.fire();
  assert.equal(poller.isRunning(), true);
  await clock.fire();
  assert.equal(poller.isRunning(), false);
  assert.equal(calls.n, 3);
  assert.deepEqual(delays, [5 * MIN, 5 * MIN, 5 * MIN]);
  assert.equal(clock.pending().length, 0);
  assert.deepEqual(log, [
    "started", "next check in 300 s",
    "check done: continue", "next check in 300 s",
    "check done: continue", "next check in 300 s",
    "check done: stop", "stopped: final answer",
  ]);
});

await t("waits longer after each failure, resets after an answer", async () => {
  const off = { error: err("offline") };
  const pending = { result: { status: "pending", activated: false } };
  const { clock, delays, poller } = setup([off, off, off, pending, off, pending]);
  poller.start();
  for (let i = 0; i < 6; i += 1) await clock.fire();
  assert.deepEqual(delays.map((d) => d / MIN), [5, 10, 20, 30, 5, 10, 5]);
  poller.stop("test");
});

await t("a check that throws is a failure, not a crash", async () => {
  const { clock, delays, poller } = setup([() => { throw new Error("boom"); }]);
  poller.start();
  await clock.fire();
  assert.equal(poller.isRunning(), false); // a plain Error is not a network code: stop
  assert.deepEqual(delays, [5 * MIN]);
});

await t("final answers stop it: rejected, unknown, no request, refused key", async () => {
  for (const outcome of [
    { result: { status: "rejected", reason: "no" } },
    { result: { status: "unknown" } },
    { error: err("no_request") },
    { result: { status: "approved", activated: false, key_error: "expired" } },
  ]) {
    const { clock, calls, poller } = setup([outcome]);
    poller.start();
    await clock.fire();
    assert.equal(poller.isRunning(), false);
    assert.equal(calls.n, 1);
    assert.equal(clock.pending().length, 0);
  }
});

await t("an interval below the minimum is raised to it", () => {
  const { delays, poller } = setup([], { intervalMs: 1000 });
  poller.start();
  assert.deepEqual(delays, [MIN]);
  poller.stop("test");
});

await t("leaving the screen stops it without sending anything", async () => {
  let open = true;
  const { clock, calls, log, poller } = setup([], { shouldRun: () => open });
  poller.start();
  open = false;
  await clock.fire();
  assert.equal(calls.n, 0);
  assert.equal(poller.isRunning(), false);
  assert.ok(log.includes("stopped: screen closed"));
});

await t("stop() clears the timer, and start twice is one loop", () => {
  const stops = [];
  const { clock, delays, poller } = setup([], { onStop: (r) => stops.push(r) });
  poller.start();
  poller.start();
  assert.equal(delays.length, 1);
  assert.equal(clock.pending().length, 1);
  poller.stop("user turned it off");
  poller.stop("again"); // second stop does nothing
  assert.equal(clock.pending().length, 0);
  assert.deepEqual(stops, ["user turned it off"]);
  poller.start(); // can be started again
  assert.equal(poller.isRunning(), true);
  poller.stop("end");
});

await t("never two checks at once: a tick during a running check does not start another", async () => {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const fns = [];
  const delays = [];
  let calls = 0;
  const poller = createApprovalPoller({
    check: async () => { calls += 1; return gate; },
    setTimer: (fn, ms) => { fns.push(fn); delays.push(ms); return fns.length; },
    clearTimer: () => {},
  });
  poller.start();
  const first = fns[0](); // check #1 starts and waits on the gate
  await fns[0](); // the same tick fires again while #1 is still running
  assert.equal(calls, 1, "no second check while one is running");
  assert.equal(delays.length, 2, "the overlapping tick only rescheduled");
  release({ result: { status: "pending", activated: false } });
  await first;
  assert.equal(calls, 1);
  poller.stop("test");
});

await t("stopping while a check runs: its answer is ignored", async () => {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const { clock, delays, poller } = setup([() => gate]);
  poller.start();
  const running = clock.fire();
  poller.stop("user turned it off");
  release({ result: { status: "pending", activated: false } });
  await running;
  assert.equal(delays.length, 1, "nothing was scheduled after stop");
  assert.equal(clock.pending().length, 0);
});

console.log(`approval poll tests: ${n} groups passed`);
