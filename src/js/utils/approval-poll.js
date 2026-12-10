/**
 * Optional auto-check of a waiting license request (P4-28). Plain functions + a small scheduler with the
 * timer functions injected, so it runs in Node (scripts/test_approval_poll.mjs) with fake timers.
 *
 * Rules (so the website is never hammered and a stuck screen never loops):
 * - never faster than MIN_INTERVAL_MS (1 minute); default DEFAULT_INTERVAL_MS (5 minutes);
 * - the first check comes one interval after start (the person can press Check approval for an immediate one);
 * - still pending -> keep going at the normal interval;
 * - could not reach the website / answer unusable / too many tries -> keep going but WAIT LONGER each time
 *   (doubling, at most MAX_INTERVAL_MS), back to normal after the next answer;
 * - anything final (activated, approved-but-key-refused, rejected, unknown, no request, any other error) -> STOP;
 * - never two checks at once; stops by itself when `shouldRun()` turns false (screen left).
 */
import { onlineErrorCode, isNetworkCode } from "./license-online.js";

export const DEFAULT_INTERVAL_MS = 5 * 60 * 1000;
export const MIN_INTERVAL_MS = 60 * 1000;
export const MAX_INTERVAL_MS = 30 * 60 * 1000;

/** An interval inside [MIN, MAX]; anything that is not a number gets the default. */
export function clampInterval(ms) {
  const n = Number(ms);
  if (!Number.isFinite(n)) return DEFAULT_INTERVAL_MS;
  return Math.min(MAX_INTERVAL_MS, Math.max(MIN_INTERVAL_MS, Math.round(n)));
}

/** The wait before the next check after `failures` failed ones in a row. */
export function nextDelay(baseMs, failures) {
  const f = Math.max(0, Math.min(Number(failures) || 0, 10));
  return Math.min(MAX_INTERVAL_MS, clampInterval(baseMs) * 2 ** f);
}

/**
 * What to do after one check. `outcome` is `{result}` (the resolved `CheckResult`), `{error}` (the rejection
 * text) or `{skipped: true}` (a check was already running). Returns "continue", "backoff" or "stop".
 */
export function pollDecision(outcome) {
  if (!outcome || typeof outcome !== "object") return "stop";
  if (outcome.skipped) return "continue";
  if ("error" in outcome) {
    const code = onlineErrorCode(outcome.error).toLowerCase();
    return isNetworkCode(code) || code === "rate_limited" ? "backoff" : "stop";
  }
  const r = outcome.result;
  if (r && typeof r === "object" && r.activated !== true && r.status === "pending") return "continue";
  return "stop";
}

/**
 * @param {object} o
 * @param {() => Promise<object>} o.check          runs one check, resolves `{result}` | `{error}` | `{skipped}`
 * @param {() => boolean} [o.shouldRun]            false -> stop (e.g. the screen is no longer in the page)
 * @param {number} [o.intervalMs]                  clamped to [MIN, MAX]
 * @param {(fn: Function, ms: number) => any} [o.setTimer]
 * @param {(handle: any) => void} [o.clearTimer]
 * @param {(line: string) => void} [o.log]
 * @param {(reason: string) => void} [o.onStop]
 */
export function createApprovalPoller({
  check,
  shouldRun = () => true,
  intervalMs = DEFAULT_INTERVAL_MS,
  setTimer = (fn, ms) => setTimeout(fn, ms),
  clearTimer = (handle) => clearTimeout(handle),
  log = () => {},
  onStop = () => {},
}) {
  const base = clampInterval(intervalMs);
  let running = false;
  let handle = null;
  let failures = 0;
  let inFlight = false;

  function schedule(delay) {
    log(`next check in ${Math.round(delay / 1000)} s`);
    handle = setTimer(tick, delay);
  }

  function stop(reason) {
    if (!running) return;
    running = false;
    if (handle !== null) clearTimer(handle);
    handle = null;
    log(`stopped: ${reason}`);
    onStop(reason);
  }

  async function tick() {
    handle = null;
    if (!running) return;
    if (!shouldRun()) return stop("screen closed");
    if (inFlight) return schedule(base);
    inFlight = true;
    let outcome;
    try {
      outcome = await check();
    } catch (error) {
      outcome = { error };
    } finally {
      inFlight = false;
    }
    if (!running) return; // stopped while the check was running
    const decision = pollDecision(outcome);
    log(`check done: ${decision}`);
    if (decision === "continue") {
      failures = 0;
      schedule(base);
    } else if (decision === "backoff") {
      failures += 1;
      schedule(nextDelay(base, failures));
    } else {
      stop("final answer");
    }
  }

  return {
    start() {
      if (running) return;
      running = true;
      failures = 0;
      log("started");
      schedule(base);
    },
    stop,
    isRunning: () => running,
  };
}
