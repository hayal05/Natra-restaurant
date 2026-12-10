//! P5-15: panic policy for the background loops (see `docs/PANIC_POLICY.md`).
//!
//! The release build UNWINDS on a panic (it no longer aborts), so one bug in a background job can no longer kill the
//! whole app in the middle of a sale. The price is that the panicking job would simply stop, silently. This module
//! pays that price: every background loop (sync, daily backup, daily archive) runs under `spawn_supervised`, which
//! logs the panic and starts the loop again after a growing pause. Data is never at risk either way: every write is a
//! SQLite transaction, which rolls back when its guard is dropped during the unwind.
//!
//! `install_panic_hook` writes ONE log line with the file and line of the panic and deliberately NOT the panic
//! message: a message can carry a value (an `unwrap()` on an error prints it), and logs must never hold private data.

use std::future::Future;
use std::time::Duration;

/// Pause before restart number `restarts` (1 = first restart): 5 s, 10 s, 20 s ... never more than 5 minutes.
pub(crate) fn restart_delay(restarts: u32) -> Duration {
    let exp = restarts.saturating_sub(1).min(6); // 5 * 2^6 = 320 s, capped below
    Duration::from_secs((5u64 << exp).min(300))
}

/// Run `make()` as a task; when it PANICS, wait `delay(n)` and run a fresh one. A task that returns normally, or is
/// cancelled because the app is closing, ends the loop. Returns how many restarts were needed (used by the tests).
pub(crate) async fn run_supervised<F, Fut>(name: &str, make: F, delay: fn(u32) -> Duration) -> u32
where
    F: Fn() -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let mut restarts = 0u32;
    loop {
        match tokio::spawn(make()).await {
            Ok(()) => return restarts,
            Err(e) if e.is_panic() => {
                restarts = restarts.saturating_add(1);
                let wait = delay(restarts);
                eprintln!(
                    "[supervisor] background task `{name}` panicked; restart {restarts} in {} s",
                    wait.as_secs()
                );
                tokio::time::sleep(wait).await;
            }
            Err(_) => return restarts, // cancelled: the app is shutting down
        }
    }
}

/// Start a supervised background loop on Tauri's async runtime. `make` builds a new copy of the loop each time.
pub fn spawn_supervised<F, Fut>(name: &'static str, make: F)
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    tauri::async_runtime::spawn(async move {
        run_supervised(name, make, restart_delay).await;
    });
}

/// Replace the default panic hook (which prints the message) by one line with the place only.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let place = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown place".to_string());
        eprintln!("[panic] at {place} (message left out on purpose, it could hold private data)");
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    fn instant(_: u32) -> Duration {
        Duration::from_millis(1)
    }

    #[test]
    fn delays_grow_and_are_capped() {
        let secs: Vec<u64> = (1..=9).map(|n| restart_delay(n).as_secs()).collect();
        assert_eq!(secs, vec![5, 10, 20, 40, 80, 160, 300, 300, 300]);
        assert_eq!(restart_delay(0).as_secs(), 5);
        assert_eq!(restart_delay(u32::MAX).as_secs(), 300);
    }

    #[tokio::test]
    async fn a_panicking_loop_is_restarted_until_it_runs() {
        let runs = Arc::new(AtomicU32::new(0));
        let r = runs.clone();
        let restarts = run_supervised(
            "test",
            move || {
                let r = r.clone();
                async move {
                    if r.fetch_add(1, Ordering::SeqCst) < 2 {
                        panic!("boom");
                    }
                }
            },
            instant,
        )
        .await;
        assert_eq!(restarts, 2);
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_loop_that_ends_normally_is_not_restarted() {
        let runs = Arc::new(AtomicU32::new(0));
        let r = runs.clone();
        let restarts = run_supervised(
            "test",
            move || {
                let r = r.clone();
                async move {
                    r.fetch_add(1, Ordering::SeqCst);
                }
            },
            instant,
        )
        .await;
        assert_eq!(restarts, 0);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }
}
