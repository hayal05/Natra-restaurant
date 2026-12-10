/**
 * Header sync indicator (P3-34): a small badge in the top bar, "Online / Offline / Syncing /
 * Sync error", fed by the backend's `sync_status` and refreshed every few seconds while someone
 * is logged in. Hidden while sync is off. Clicking it opens Settings (the Sync card).
 *
 * Only text and a class are written (no innerHTML). The wording comes from
 * `utils/sync-status.js`. When the cloud database passes 70 % (and again at 90 %) of its size
 * limit, the badge says so and one toast is shown per climb (P5-11).
 */

import * as api from "../api.js";
import { store, pushToast } from "../state.js";
import { navigate } from "../router.js";
import { indicatorState, badgeClass, storageToast, POLL_MS } from "../utils/sync-status.js";

/** Other code (the Sync card) fires this after it changes the sync switch or runs a sync. */
export const SYNC_CHANGED_EVENT = "natra-sync-changed";

/**
 * Create the badge inside `headerEl` and start following the login state.
 * @param {HTMLElement} headerEl the `.header` element
 */
export function mountSyncIndicator(headerEl) {
  const badge = document.createElement("button");
  badge.type = "button";
  badge.id = "sync-indicator";
  badge.hidden = true;
  badge.setAttribute("aria-live", "polite");
  badge.style.cssText = "border: 0; cursor: pointer; margin-right: .55rem;";
  badge.addEventListener("click", () => navigate("/settings"));
  const actions = headerEl.querySelector("#header-actions");
  headerEl.insertBefore(badge, actions);

  let timer = null;
  let inFlight = false;
  // The cloud storage level already announced with a toast (P5-11): one toast per climb, not
  // one per poll. Reset at logout so the next login hears about a full database again.
  let storageNotified = "ok";

  const paint = (status) => {
    if (status && status.enabled === true) {
      const next = storageToast(status.storage, storageNotified);
      storageNotified = next.notified;
      if (next.toast) pushToast(next.toast.text, next.toast.variant, 10000);
    }
    const state = indicatorState(status, navigator.onLine);
    badge.hidden = state.kind === "hidden";
    if (badge.hidden) return;
    badge.className = badgeClass(state.kind);
    badge.textContent = state.label;
    badge.title = state.title;
    badge.dataset.state = state.kind;
  };

  const refresh = async () => {
    if (inFlight || !store.getState().user) return;
    inFlight = true;
    try {
      paint(await api.settings.syncStatus());
    } catch {
      /* keep what is shown; a lost session is handled by api.js */
    } finally {
      inFlight = false;
    }
  };

  const start = () => {
    if (timer !== null) return;
    refresh();
    timer = setInterval(refresh, POLL_MS);
  };
  const stop = () => {
    if (timer !== null) clearInterval(timer);
    timer = null;
    badge.hidden = true;
    storageNotified = "ok";
  };

  store.subscribe(({ user }) => (user ? start() : stop()));
  window.addEventListener(SYNC_CHANGED_EVENT, refresh);
  window.addEventListener("online", refresh);
  window.addEventListener("offline", refresh); // re-read the status; `paint` uses navigator.onLine
  if (store.getState().user) start();
}
