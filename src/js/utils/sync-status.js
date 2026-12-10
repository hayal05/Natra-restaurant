/**
 * Header sync indicator (P3-34): turns the backend's `sync_status` answer into one of five
 * looks. A plain function so it runs in Node (scripts/test_sync_status.mjs).
 *
 *   hidden   sync is off, or nothing is known yet
 *   syncing  a cycle is running, or sync just started and the first cycle has not finished
 *   online   the last cycle completed and nothing needs attention
 *   offline  the computer has no network, or the last cycle could not reach the server
 *   error    the server was reached but something is wrong (or entries are parked as failed, or
 *            the cloud storage is 90 % full)
 *   warning  everything syncs, but the cloud storage is 70 % full (P5-11)
 *
 * @typedef {{level: "ok"|"warning"|"critical", used_bytes: number, limit_bytes: number, percent: number,
 *   change_log_bytes: number, checked_at_unix: number}} StorageStatus
 * @typedef {{enabled: boolean, running: boolean, storage?: StorageStatus | null,
 *   last: null | {error: string|null, stop_code: string|null,
 *   offline: boolean, failed: number, rejected: number, pushed: number}}} SyncStatus
 */

export const POLL_MS = 5000;

/**
 * @param {SyncStatus | null | undefined} status
 * @param {boolean} [browserOnline] `navigator.onLine`; false is shown at once, without waiting
 *   for the next cycle to fail.
 * @returns {{kind: "hidden"|"syncing"|"online"|"offline"|"error"|"warning", label: string, title: string}}
 */
export function indicatorState(status, browserOnline = true) {
  if (!status || status.enabled !== true) return { kind: "hidden", label: "", title: "" };

  if (status.running) {
    return { kind: "syncing", label: "Syncing", title: "Sending and receiving changes now." };
  }
  if (browserOnline === false) {
    return {
      kind: "offline",
      label: "Offline",
      title: "This computer has no internet connection. Everything keeps working and is sent later.",
    };
  }

  const last = status.last;
  if (!last) {
    return { kind: "syncing", label: "Starting", title: "Waiting for the first sync to finish." };
  }
  if (last.error) {
    if (last.offline) {
      return {
        kind: "offline",
        label: "Offline",
        title: "The cloud database cannot be reached. Everything keeps working and is sent later.",
      };
    }
    const f = failureWording(last.kind, last.error);
    return { kind: "error", label: f.label, title: f.sentence };
  }
  if (last.failed > 0) {
    return {
      kind: "error",
      label: "Needs attention",
      title: last.failed === 1 ? "1 change could not be synced." : `${last.failed} changes could not be synced.`,
    };
  }
  // Everything syncs; the only thing left to say is a full cloud database (P5-11).
  const storage = storageWording(status.storage);
  if (storage) {
    return { kind: storage.level === "critical" ? "error" : "warning", label: storage.label, title: storage.sentence };
  }
  return { kind: "online", label: "Online", title: "Synced." };
}

/**
 * Words for a failed cycle by `kind` (from the backend's `error_kind`, P3-36): a short badge
 * label and a sentence that says what to do. Unknown or missing kinds show the error text itself.
 * @param {string|null|undefined} kind "credentials" | "certificate" | "app_update" |
 *   "database_update" | "disk_full" | "database_busy" | "database_name" | "tls" | "permission" | "offline" | "other"
 * @param {string|null|undefined} error the technical words from the backend
 * @returns {{label: string, sentence: string}}
 */
export function failureWording(kind, error) {
  const raw = error || "Something went wrong while syncing.";
  switch (kind) {
    case "credentials":
      return {
        label: "Password rejected",
        sentence:
          "The cloud database refused the user name or password. Check them in Settings > Sync and save again.",
      };
    case "certificate":
      return {
        label: "Certificate problem",
        sentence:
          "The database certificate does not match this server. Import the right certificate in Settings > Sync, and check the host name.",
      };
    case "database_name":
      return {
        label: "Database not found",
        sentence:
          "The server answered, but it has no database with that name. Check the database name in Settings > Sync and save again.",
      };
    case "tls":
      return {
        label: "Secure connection failed",
        sentence:
          "The server did not accept a secure (TLS) connection on that port. Check the host and the port in Settings > Sync.",
      };
    case "permission":
      return {
        label: "Account not allowed",
        sentence:
          "The cloud database account may not use the NATRA functions. Ask your administrator to check the account's permissions (the postgres/*.sql files).",
      };
    case "app_update":
      return {
        label: "Update the app",
        sentence:
          "Another computer sent changes that this version of NATRA does not understand. Update NATRA on this computer, then sync again.",
      };
    case "disk_full":
      return {
        label: "Disk full",
        sentence:
          "This computer has no free space left, so sync could not save what it received. Free some space (delete old files or move backups to another drive); sync continues by itself.",
      };
    case "database_busy":
      return {
        label: "Data file in use",
        sentence:
          "Another program (a backup tool or an antivirus) is using the NATRA data file. Sync will try again by itself in a moment.",
      };
    case "database_update":
      // The backend sentence already names both versions and who must act.
      return { label: "Database out of date", sentence: raw };
    default:
      return { label: "Sync error", sentence: raw };
  }
}

/** CSS class for the badge of each kind (classes already in components.css). */
export function badgeClass(kind) {
  switch (kind) {
    case "online":
      return "badge badge-sage";
    case "syncing":
      return "badge badge-navy";
    case "offline":
    case "warning":
      return "badge badge-amber";
    case "error":
      return "badge badge-rust";
    default:
      return "badge badge-neutral";
  }
}

// ---------------------------------------------------------------- Sync card summary (P3-35)

/** "1 change" / "3 changes". */
export function changes(n) {
  return n === 1 ? "1 change" : `${n} changes`;
}

/**
 * "just now", "5 minutes ago", "3 hours ago", or `null` when it is a day or more ago (the caller
 * then shows the date). A time in the future (clock changed) counts as "just now".
 * @param {number} atUnix seconds since 1970
 * @param {number} nowMs `Date.now()`
 */
export function relativeTime(atUnix, nowMs) {
  const seconds = Math.max(0, Math.floor(nowMs / 1000 - atUnix));
  if (seconds < 60) return "just now";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return minutes === 1 ? "1 minute ago" : `${minutes} minutes ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return hours === 1 ? "1 hour ago" : `${hours} hours ago`;
  return null;
}

/**
 * The lines of the status block on the Sync card.
 * @param {SyncStatus | null} status  from `sync_status`
 * @param {{pending: number, failed: number} | null} counts  from `sync_queue_status` (live;
 *   preferred over the counts of the last cycle, which can be old)
 * @param {number} nowMs
 * @returns {{lastLine: string, lastAtUnix: number|null, errorLine: string|null,
 *   errorTechnical: string|null, pendingLine: string, failedLine: string|null,
 *   storageLine: string|null, storageLevel: "warning"|"critical"|null}}
 */
export function summarizeSync(status, counts, nowMs) {
  const last = status ? status.last : null;
  const storage = storageWording(status ? status.storage : null);
  let lastLine;
  if (!last) {
    lastLine = "No sync has finished since the app started.";
  } else if (last.error) {
    lastLine = "The last attempt did not finish.";
  } else {
    const rel = relativeTime(last.at_unix, nowMs);
    lastLine = rel ? `Last sync: ${rel}.` : "Last sync: more than a day ago.";
  }

  const pending = counts ? counts.pending : last ? last.pending : 0;
  const failed = counts ? counts.failed : last ? last.failed : 0;

  return {
    lastLine,
    lastAtUnix: last ? last.at_unix : null,
    errorLine: last && last.error ? failureWording(last.kind, last.error).sentence : null,
    errorTechnical: last && last.error ? last.error : null,
    pendingLine: pending === 0 ? "Nothing is waiting to be sent." : `${changes(pending)} waiting to be sent.`,
    failedLine: failed === 0 ? null : `${changes(failed)} could not be synced.`,
    storageLine: storage ? storage.sentence : null,
    storageLevel: storage ? storage.level : null,
  };
}

// ---------------------------------------------------------------- cloud storage (P5-11)

/**
 * "1.4 GB", "350.0 MB", "12.0 KB", "900 B" (1024-based, one decimal; same as the backend's log).
 * Anything that is not a number counts as 0.
 */
export function formatBytes(n) {
  let value = Number.isFinite(n) && n > 0 ? n : 0;
  const units = ["B", "KB", "MB", "GB"];
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return unit === 0 ? `${Math.floor(value)} B` : `${value.toFixed(1)} ${units[unit]}`;
}

const LEVEL_RANK = { ok: 0, warning: 1, critical: 2 };

/**
 * The words for a cloud storage answer, or `null` when there is nothing to say (no answer yet,
 * sync off, or less than 70 % used). The backend decides the level (70 % / 90 %); this only words it.
 * @param {StorageStatus | null | undefined} storage `sync_status().storage`
 * @returns {{level: "warning"|"critical", label: string, sentence: string} | null}
 */
export function storageWording(storage) {
  if (!storage || (storage.level !== "warning" && storage.level !== "critical")) return null;
  const percent = Number.isFinite(storage.percent) ? Math.max(0, Math.floor(storage.percent)) : 0;
  const sizes = `${formatBytes(storage.used_bytes)} of ${formatBytes(storage.limit_bytes)}`;
  const label = `Storage ${percent}%`;
  if (storage.level === "warning") {
    return {
      level: "warning",
      label,
      sentence:
        `The cloud storage is ${percent}% full (${sizes}). Ask your administrator to free some space ` +
        `or move to a bigger plan before it fills up.`,
    };
  }
  const head =
    percent >= 100
      ? `The cloud storage has reached its limit (${sizes}).`
      : `The cloud storage is almost full: ${percent}% (${sizes}).`;
  return {
    level: "critical",
    label,
    sentence: `${head} When it is full, changes can no longer be sent. Free some space or move to a bigger plan now.`,
  };
}

/**
 * One toast per climb: when the storage level rises above what was already announced in this
 * session, say it once; it does not repeat on every poll. Falling back and rising again says it
 * again. No answer (`storage` null: sync off, nothing checked yet) changes nothing.
 * @param {StorageStatus | null | undefined} storage
 * @param {"ok"|"warning"|"critical"} notified the level already announced
 * @returns {{toast: {text: string, variant: "info"|"error"} | null, notified: "ok"|"warning"|"critical"}}
 */
export function storageToast(storage, notified = "ok") {
  if (!storage || !(storage.level in LEVEL_RANK)) return { toast: null, notified };
  const level = storage.level;
  const wording = storageWording(storage);
  if (wording && LEVEL_RANK[level] > LEVEL_RANK[notified]) {
    return { toast: { text: wording.sentence, variant: level === "critical" ? "error" : "info" }, notified: level };
  }
  return { toast: null, notified: level };
}

// ---------------------------------------------------------------- "Sync now" (P3-37)

/**
 * What to tell the person after they press "Sync now": one sentence and a toast variant.
 * @param {{ran: boolean, busy: boolean, pushed: number, rejected: number, pulled: number,
 *   error: string|null, pending: number, failed: number} | null | undefined} report  the answer
 *   of `sync_now`
 * @param {string|null} [kind]  `last.kind` from `sync_status` read right after the cycle (the
 *   report itself has no kind); only used to word a failure
 * @returns {{text: string, variant: "success"|"info"|"error"}}
 */
export function syncNowOutcome(report, kind = null) {
  if (!report) return { text: "Sync did not answer. Try again in a moment.", variant: "error" };
  if (report.busy) {
    return { text: "A sync is already running. Wait a moment and look at the status again.", variant: "info" };
  }
  if (!report.ran) return { text: "Sync is turned off.", variant: "info" };

  if (report.error) {
    const f = kind === "offline" ? null : failureWording(kind, report.error);
    const sentence = f
      ? f.sentence
      : "The cloud database cannot be reached. Everything keeps working and is sent later.";
    const done = [];
    if (report.pushed > 0) done.push(`${changes(report.pushed)} sent`);
    if (report.pulled > 0) done.push(`${changes(report.pulled)} received`);
    return {
      text: done.length ? `${sentence} Before that: ${done.join(", ")}.` : sentence,
      variant: "error",
    };
  }

  const parts = [];
  if (report.pushed > 0) parts.push(`${changes(report.pushed)} sent`);
  if (report.pulled > 0) parts.push(`${changes(report.pulled)} received`);
  let text = parts.length ? `Sync finished: ${parts.join(", ")}.` : "Sync finished. Everything is up to date.";
  if (report.rejected > 0) {
    text += ` ${changes(report.rejected)} could not be synced (see the list).`;
  } else if (report.pending > 0) {
    text += ` ${changes(report.pending)} still waiting to be sent.`;
  }
  return { text, variant: report.rejected > 0 || report.failed > 0 ? "info" : "success" };
}
