// Run: node scripts/test_sync_status.mjs
import assert from "node:assert/strict";
import { indicatorState, badgeClass, POLL_MS, failureWording } from "../src/js/utils/sync-status.js";

const last = (o = {}) => ({ error: null, stop_code: null, offline: false, failed: 0, rejected: 0, pushed: 1, ...o });
const st = (o = {}) => ({ enabled: true, running: false, last: last(), ...o });

// 1. hidden when off or unknown
{
  assert.equal(indicatorState(null).kind, "hidden");
  assert.equal(indicatorState(undefined).kind, "hidden");
  assert.equal(indicatorState({ enabled: false, running: true, last: null }).kind, "hidden");
  console.log("ok 1 hidden");
}

// 2. running wins over everything (even an old error), starting before the first cycle
{
  assert.equal(indicatorState(st({ running: true, last: last({ error: "x" }) })).kind, "syncing");
  const first = indicatorState(st({ last: null }));
  assert.equal(first.kind, "syncing");
  assert.equal(first.label, "Starting");
  console.log("ok 2 syncing");
}

// 3. online, and the browser being offline shows at once
{
  assert.deepEqual(indicatorState(st()).kind, "online");
  assert.equal(indicatorState(st(), false).kind, "offline");
  assert.equal(indicatorState(st({ last: null }), false).kind, "offline");
  // running still shows syncing even if the browser flag is false (a cycle is really running)
  assert.equal(indicatorState(st({ running: true }), false).kind, "syncing");
  console.log("ok 3 online/offline");
}

// 4. errors: unreachable server = offline, anything else = error with the words as the tooltip
{
  assert.equal(indicatorState(st({ last: last({ error: "could not connect", offline: true }) })).kind, "offline");
  const e = indicatorState(st({ last: last({ error: "The cloud database is at version 20." }) }));
  assert.equal(e.kind, "error");
  assert.equal(e.title, "The cloud database is at version 20.");
  const stop = indicatorState(st({ last: last({ error: "not yours", stop_code: "device_belongs_to_other_restaurant" }) }));
  assert.equal(stop.kind, "error");
  console.log("ok 4 errors");
}

// 5. parked entries need attention even when the cycle itself completed
{
  const one = indicatorState(st({ last: last({ failed: 1 }) }));
  assert.equal(one.kind, "error");
  assert.equal(one.label, "Needs attention");
  assert.equal(one.title, "1 change could not be synced.");
  assert.equal(indicatorState(st({ last: last({ failed: 3 }) })).title, "3 changes could not be synced.");
  // a few rejected entries that are still retried are not an alarm by themselves
  assert.equal(indicatorState(st({ last: last({ rejected: 2, pushed: 5 }) })).kind, "online");
  console.log("ok 5 failed");
}

// 6. badge classes exist for every kind; poll interval sane
{
  for (const k of ["online", "syncing", "offline", "error", "hidden"]) assert.match(badgeClass(k), /^badge badge-/);
  assert.ok(POLL_MS >= 2000 && POLL_MS <= 15000);
  console.log("ok 6 badge");
}

// 7. Sync card summary (P3-35)
{
  const { changes, relativeTime, summarizeSync } = await import("../src/js/utils/sync-status.js");
  const now = 1_800_000_000_000; // ms
  const at = (secondsAgo) => now / 1000 - secondsAgo;

  assert.equal(changes(1), "1 change");
  assert.equal(changes(0), "0 changes");
  assert.equal(changes(7), "7 changes");

  assert.equal(relativeTime(at(5), now), "just now");
  assert.equal(relativeTime(at(-30), now), "just now", "future time");
  assert.equal(relativeTime(at(60), now), "1 minute ago");
  assert.equal(relativeTime(at(5 * 60 + 20), now), "5 minutes ago");
  assert.equal(relativeTime(at(3600), now), "1 hour ago");
  assert.equal(relativeTime(at(3 * 3600), now), "3 hours ago");
  assert.equal(relativeTime(at(24 * 3600), now), null);

  // nothing yet
  const none = summarizeSync({ enabled: true, running: false, last: null }, { pending: 0, failed: 0 }, now);
  assert.equal(none.lastLine, "No sync has finished since the app started.");
  assert.equal(none.lastAtUnix, null);
  assert.equal(none.pendingLine, "Nothing is waiting to be sent.");
  assert.equal(none.failedLine, null);
  assert.equal(none.errorLine, null);

  // a good cycle, with live counts that differ from the cycle's own (live wins)
  const good = summarizeSync(
    { enabled: true, running: false, last: { at_unix: at(120), error: null, pending: 0, failed: 0 } },
    { pending: 3, failed: 1 }, now);
  assert.equal(good.lastLine, "Last sync: 2 minutes ago.");
  assert.equal(good.lastAtUnix, at(120));
  assert.equal(good.pendingLine, "3 changes waiting to be sent.");
  assert.equal(good.failedLine, "1 change could not be synced.");

  // a failed cycle shows its words; falls back to the cycle's counts when live ones are missing
  const bad = summarizeSync(
    { enabled: true, running: false, last: { at_unix: at(10), error: "could not connect", pending: 4, failed: 0 } },
    null, now);
  assert.equal(bad.lastLine, "The last attempt did not finish.");
  assert.equal(bad.errorLine, "could not connect");
  assert.equal(bad.pendingLine, "4 changes waiting to be sent.");

  // very old success
  const old = summarizeSync({ enabled: true, running: false, last: { at_unix: at(5 * 86400), error: null } }, { pending: 0, failed: 0 }, now);
  assert.equal(old.lastLine, "Last sync: more than a day ago.");

  // no status at all (call failed): still a sentence, never a throw
  assert.equal(summarizeSync(null, null, now).pendingLine, "Nothing is waiting to be sent.");
  console.log("ok 7 summary");
}

// 8. failure wording by kind (P3-36)
{
  const cred = indicatorState(st({ last: last({ error: "could not connect: password was refused", kind: "credentials" }) }));
  assert.equal(cred.kind, "error");
  assert.equal(cred.label, "Password rejected");
  assert.match(cred.title, /user name or password/);
  assert.match(cred.title, /Settings > Sync/);

  const upd = indicatorState(st({ last: last({ error: "table x is not synced (update the app?)", kind: "app_update" }) }));
  assert.equal(upd.label, "Update the app");
  assert.match(upd.title, /Update NATRA/);

  const cert = indicatorState(st({ last: last({ error: "x", kind: "certificate" }) }));
  assert.equal(cert.label, "Certificate problem");

  // the database sentence from the backend is shown as it is (it names the versions)
  const db = indicatorState(st({ last: last({ error: "The cloud database is at version 20 but this app needs version 25.", kind: "database_update" }) }));
  assert.equal(db.label, "Database out of date");
  assert.equal(db.title, "The cloud database is at version 20 but this app needs version 25.");

  // P5-08: wrong database name, no TLS on the port, account without permission
  const dbName = indicatorState(st({ last: last({ error: "x", kind: "database_name" }) }));
  assert.equal(dbName.label, "Database not found");
  assert.match(dbName.title, /database name/);
  const tls = failureWording("tls", "x");
  assert.equal(tls.label, "Secure connection failed");
  assert.match(tls.sentence, /host and the port/);
  const perm = failureWording("permission", "x");
  assert.equal(perm.label, "Account not allowed");
  assert.match(perm.sentence, /administrator/);
  // every kind the backend can send has its own label except offline/other
  for (const k of ["credentials", "certificate", "database_name", "tls", "permission", "app_update", "database_update", "disk_full", "database_busy"]) {
    assert.notEqual(failureWording(k, "raw words").label, "Sync error", k);
  }

  const full = failureWording("disk_full", "disk full: x");
  assert.equal(full.label, "Disk full");
  assert.match(full.sentence, /free space/i);
  const busy = failureWording("database_busy", "database busy: x");
  assert.equal(busy.label, "Data file in use");
  assert.match(busy.sentence, /try again by itself/);

  // unknown / missing kind: the words themselves
  assert.deepEqual(failureWording("other", "server said no"), { label: "Sync error", sentence: "server said no" });
  assert.deepEqual(failureWording(undefined, "x"), { label: "Sync error", sentence: "x" });
  assert.equal(failureWording(null, null).sentence, "Something went wrong while syncing.");

  // an offline kind never reaches failureWording: the header says Offline
  assert.equal(indicatorState(st({ last: last({ error: "x", kind: "offline", offline: true }) })).kind, "offline");

  // Sync card: friendly sentence on the screen, technical words kept for the tooltip
  const { summarizeSync } = await import("../src/js/utils/sync-status.js");
  const sum = summarizeSync(
    { enabled: true, running: false, last: { at_unix: 1, error: "password was refused (x)", kind: "credentials", pending: 0, failed: 0 } },
    { pending: 0, failed: 0 }, 2000);
  assert.match(sum.errorLine, /refused the user name or password/);
  assert.equal(sum.errorTechnical, "password was refused (x)");
  console.log("ok 8 wording");
}

// ---- 9. "Sync now" outcome sentence (P3-37)
{
  const { syncNowOutcome } = await import("../src/js/utils/sync-status.js");
  const rep = (o = {}) => ({ ran: true, busy: false, pushed: 0, rejected: 0, pulled: 0, error: null, stop_code: null, pending: 0, failed: 0, ...o });

  // nothing to do
  let o = syncNowOutcome(rep());
  assert.equal(o.variant, "success");
  assert.match(o.text, /Everything is up to date/);

  // counts, singular and plural
  o = syncNowOutcome(rep({ pushed: 1, pulled: 3 }));
  assert.equal(o.text, "Sync finished: 1 change sent, 3 changes received.");

  // still waiting / refused
  assert.match(syncNowOutcome(rep({ pushed: 2, pending: 4 })).text, /4 changes still waiting/);
  o = syncNowOutcome(rep({ rejected: 1, failed: 1 }));
  assert.equal(o.variant, "info");
  assert.match(o.text, /1 change could not be synced/);

  // busy, off, no answer
  assert.equal(syncNowOutcome(rep({ ran: false, busy: true })).variant, "info");
  assert.match(syncNowOutcome(rep({ ran: false, busy: true })).text, /already running/);
  assert.equal(syncNowOutcome(rep({ ran: false })).text, "Sync is turned off.");
  assert.equal(syncNowOutcome(null).variant, "error");

  // failures: wording by kind, work done before the stop is still reported
  o = syncNowOutcome(rep({ error: "password was refused (x)" }), "credentials");
  assert.equal(o.variant, "error");
  assert.match(o.text, /refused the user name or password/);
  o = syncNowOutcome(rep({ error: "could not connect to h", pushed: 2 }), "offline");
  assert.match(o.text, /cannot be reached/);
  assert.match(o.text, /Before that: 2 changes sent\./);
  o = syncNowOutcome(rep({ error: "odd" }));
  assert.match(o.text, /^odd/);
  console.log("ok 9 sync now");
}

// 10. cloud storage (P5-11): wording, header badge, one toast per climb
{
  const { formatBytes, storageWording, storageToast, summarizeSync } = await import("../src/js/utils/sync-status.js");
  const GB = 1024 ** 3;
  const stor = (level, percent, used) => ({
    level,
    percent,
    used_bytes: used ?? Math.floor((GB * 2 * percent) / 100),
    limit_bytes: 2 * GB,
    change_log_bytes: 1000,
    checked_at_unix: 1_800_000_000,
  });

  // sizes
  assert.equal(formatBytes(0), "0 B");
  assert.equal(formatBytes(900), "900 B");
  assert.equal(formatBytes(12 * 1024), "12.0 KB");
  assert.equal(formatBytes(350 * 1024 * 1024), "350.0 MB");
  assert.equal(formatBytes(2 * GB), "2.0 GB");
  assert.equal(formatBytes(1.4 * GB), "1.4 GB");
  assert.equal(formatBytes(-5), "0 B");
  assert.equal(formatBytes(NaN), "0 B");
  assert.equal(formatBytes(undefined), "0 B");

  // nothing to say below 70 % or without an answer
  assert.equal(storageWording(null), null);
  assert.equal(storageWording(undefined), null);
  assert.equal(storageWording(stor("ok", 40)), null);
  assert.equal(storageWording({ level: "weird", percent: 99 }), null);

  // warning and critical
  const w = storageWording(stor("warning", 74));
  assert.equal(w.level, "warning");
  assert.equal(w.label, "Storage 74%");
  assert.match(w.sentence, /74% full \(1\.5 GB of 2\.0 GB\)/);
  assert.match(w.sentence, /free some space or move to a bigger plan/);
  const c = storageWording(stor("critical", 93));
  assert.equal(c.level, "critical");
  assert.match(c.sentence, /almost full: 93%/);
  assert.match(c.sentence, /can no longer be sent/);
  assert.match(storageWording(stor("critical", 104)).sentence, /reached its limit/);
  assert.equal(storageWording(stor("warning", 70.9)).label, "Storage 70%", "whole percent, rounded down");

  // header badge: storage shows only when everything else is fine
  const ok = { enabled: true, running: false, last: last() };
  assert.equal(indicatorState({ ...ok, storage: stor("ok", 10) }).kind, "online");
  assert.equal(indicatorState({ ...ok }).kind, "online", "no storage field at all (old backend)");
  assert.equal(indicatorState({ ...ok, storage: null }).kind, "online");
  let s = indicatorState({ ...ok, storage: stor("warning", 72) });
  assert.deepEqual([s.kind, s.label], ["warning", "Storage 72%"]);
  assert.match(s.title, /72% full/);
  s = indicatorState({ ...ok, storage: stor("critical", 95) });
  assert.deepEqual([s.kind, s.label], ["error", "Storage 95%"]);
  // more urgent things win: an error, parked entries, offline, running
  assert.equal(indicatorState({ ...ok, last: last({ error: "x", kind: "credentials" }), storage: stor("critical", 95) }).label, "Password rejected");
  assert.equal(indicatorState({ ...ok, last: last({ failed: 2 }), storage: stor("warning", 72) }).label, "Needs attention");
  assert.equal(indicatorState({ ...ok, last: last({ error: "x", offline: true }), storage: stor("warning", 72) }).kind, "offline");
  assert.equal(indicatorState({ ...ok, running: true, storage: stor("warning", 72) }).kind, "syncing");
  assert.equal(indicatorState({ enabled: false, running: false, last: last(), storage: stor("critical", 99) }).kind, "hidden");
  assert.equal(badgeClass("warning"), "badge badge-amber");

  // Sync card lines
  const sum = summarizeSync({ ...ok, storage: stor("warning", 72) }, { pending: 0, failed: 0 }, Date.now());
  assert.equal(sum.storageLevel, "warning");
  assert.match(sum.storageLine, /72% full/);
  const none = summarizeSync(ok, { pending: 0, failed: 0 }, Date.now());
  assert.equal(none.storageLine, null);
  assert.equal(none.storageLevel, null);
  assert.equal(summarizeSync(null, null, Date.now()).storageLine, null);

  // one toast per climb
  let t = storageToast(stor("ok", 10), "ok");
  assert.deepEqual(t, { toast: null, notified: "ok" });
  t = storageToast(stor("warning", 72), "ok");
  assert.equal(t.toast.variant, "info");
  assert.match(t.toast.text, /72% full/);
  assert.equal(t.notified, "warning");
  t = storageToast(stor("warning", 73), "warning");
  assert.equal(t.toast, null, "same level: no repeat on every poll");
  t = storageToast(stor("critical", 91), "warning");
  assert.equal(t.toast.variant, "error", "climbing to critical speaks again");
  assert.equal(t.notified, "critical");
  t = storageToast(stor("critical", 92), "critical");
  assert.equal(t.toast, null);
  t = storageToast(stor("warning", 80), "critical");
  assert.deepEqual([t.toast, t.notified], [null, "warning"], "falling from critical is quiet and remembered");
  t = storageToast(stor("critical", 95), t.notified);
  assert.ok(t.toast, "rising again after a fall speaks again");
  t = storageToast(stor("ok", 30), "critical");
  assert.deepEqual([t.toast, t.notified], [null, "ok"], "back to healthy resets");
  t = storageToast(stor("warning", 71), t.notified);
  assert.ok(t.toast, "and a later climb is announced again");
  assert.deepEqual(storageToast(null, "warning"), { toast: null, notified: "warning" }, "no answer changes nothing");
  assert.deepEqual(storageToast(undefined, "critical"), { toast: null, notified: "critical" });
  console.log("ok 10 cloud storage");
}
