//! Retry timing and failure classification for the push side (P3-14).
//!
//! Two kinds of trouble, handled differently:
//!
//! 1. A WHOLE CALL fails (no network, TLS error, timeout, server down). That says nothing
//!    about the entries, so it never charges their `attempts` (`mark::record_call_failure`
//!    only remembers the reason in `last_error`). The loop waits with an exponential
//!    backoff and tries again: 5 s, 10 s, 20 s ... capped at 5 minutes.
//! 2. The server REFUSES the whole batch with a code that retrying cannot fix
//!    (`invalid_batch`, `batch_too_large`, `device_belongs_to_other_restaurant`, ...). That is
//!    a bug or a wrong setup, so the loop STOPS (`RetryDecision::Stop`) instead of hammering
//!    the server; the reason is shown to the person (P3-15) and sync is retried only after a
//!    restart or a new configuration.
//!
//! Entries a rule rejects one by one are charged by `mark::record_push_result`
//! (`attempts + 1`, parked as `failed` after `MAX_ATTEMPTS` = 5, `last_error` kept); a cycle
//! that only produced such rejections counts as a failed cycle for the backoff, so a stuck
//! entry is not resent every few seconds.
//!
//! Everything here is pure: time is passed in as a `Duration` since the loop started, and the
//! jitter as a number in 0..=1, so the tests need no clock and no randomness.

use std::time::Duration;

use crate::errors::AppError;

use super::transport::refusal_code;

/// First wait after a failure.
pub const BASE_DELAY: Duration = Duration::from_secs(5);
/// The wait never grows beyond this.
pub const MAX_DELAY: Duration = Duration::from_secs(300);

/// Whole-batch refusals that retrying the same batch cannot fix.
pub const PERMANENT_REFUSALS: &[&str] = &[
    "invalid_batch",
    "invalid_restaurant_id",
    "invalid_device_id",
    "invalid_entries",
    "batch_too_large",
    "device_belongs_to_other_restaurant",
];

/// Wait after `failures` failures in a row: 0 -> none, 1 -> 5 s, 2 -> 10 s, 3 -> 20 s, ...
/// capped at `MAX_DELAY`.
pub fn backoff_delay(failures: u32) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let shift = (failures - 1).min(16); // 5 s * 2^16 is far above the cap; avoids overflow
    BASE_DELAY.saturating_mul(1u32 << shift).min(MAX_DELAY)
}

/// Spread the wait by up to +/-20% so devices that failed together do not all come back at
/// the same second. `unit` is any number in 0..=1 (values outside are clamped); the result
/// never exceeds `MAX_DELAY`.
pub fn jittered(delay: Duration, unit: f64) -> Duration {
    let unit = if unit.is_finite() { unit.clamp(0.0, 1.0) } else { 0.5 };
    // Percent arithmetic (80..=120) so round values stay exact: 100 s * 120 / 100 = 120 s.
    let percent = 80.0 + 40.0 * unit;
    Duration::from_secs_f64(delay.as_secs_f64() * percent / 100.0).min(MAX_DELAY)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureKind {
    /// Network, TLS, timeout, server trouble: try again later.
    Transient,
    /// The server refused the batch for a reason that will not change by itself.
    Permanent { code: String },
}

/// Sort an error from a whole push call. Only the known refusal codes are permanent; any other
/// text (including something that merely looks like `word: text`) is treated as transient, so
/// a strange error can delay sync but never switch it off.
pub fn classify(err: &AppError) -> FailureKind {
    match refusal_code(err) {
        Some(code) if PERMANENT_REFUSALS.contains(&code) => FailureKind::Permanent { code: code.to_string() },
        _ => FailureKind::Transient,
    }
}

/// What the loop should do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryDecision {
    /// Try again once the clock (time since the loop started) reaches this.
    RetryAt(Duration),
    /// Do not retry automatically; `code` says why.
    Stop { code: String },
}

/// The loop's memory between cycles. In memory only: a restart begins fresh (the outbox itself
/// is durable).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RetryState {
    failures: u32,
    retry_at: Option<Duration>,
    stopped: Option<String>,
}

impl RetryState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Failed cycles in a row.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// The code that stopped the loop, if it is stopped.
    pub fn stopped_by(&self) -> Option<&str> {
        self.stopped.as_deref()
    }

    /// May a cycle run at `now`? Never while stopped.
    pub fn is_due(&self, now: Duration) -> bool {
        self.stopped.is_none() && self.retry_at.map_or(true, |at| now >= at)
    }

    /// A cycle made progress (or had nothing to do): forget the failures. A stop stays.
    pub fn on_success(&mut self) {
        self.failures = 0;
        self.retry_at = None;
    }

    /// A cycle failed (whole call, or only rejections): schedule the next try.
    pub fn on_failure(&mut self, now: Duration, jitter_unit: f64) -> RetryDecision {
        self.failures = self.failures.saturating_add(1);
        let at = now + jittered(backoff_delay(self.failures), jitter_unit);
        self.retry_at = Some(at);
        RetryDecision::RetryAt(at)
    }

    /// A whole push call returned `err`: transient -> backoff, permanent -> stop.
    pub fn on_call_error(&mut self, err: &AppError, now: Duration, jitter_unit: f64) -> RetryDecision {
        match classify(err) {
            FailureKind::Transient => self.on_failure(now, jitter_unit),
            FailureKind::Permanent { code } => {
                self.stopped = Some(code.clone());
                self.retry_at = None;
                RetryDecision::Stop { code }
            }
        }
    }

    /// Start again after the person fixed the setup (new connection saved, restart).
    pub fn resume(&mut self) {
        *self = RetryState::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn the_delay_doubles_and_stops_at_the_cap() {
        let seq: Vec<u64> = (0..=9).map(|n| backoff_delay(n).as_secs()).collect();
        assert_eq!(seq, vec![0, 5, 10, 20, 40, 80, 160, 300, 300, 300]);
        assert_eq!(backoff_delay(u32::MAX), MAX_DELAY, "no overflow for absurd counts");
    }

    #[test]
    fn jitter_stays_within_20_percent_and_under_the_cap() {
        let d = secs(100);
        assert_eq!(jittered(d, 0.0), secs(80));
        assert_eq!(jittered(d, 0.5), secs(100));
        assert_eq!(jittered(d, 1.0), secs(120));
        assert_eq!(jittered(d, -3.0), secs(80));
        assert_eq!(jittered(d, 9.0), secs(120));
        assert_eq!(jittered(d, f64::NAN), secs(100));
        assert_eq!(jittered(MAX_DELAY, 1.0), MAX_DELAY);
        assert_eq!(jittered(Duration::ZERO, 1.0), Duration::ZERO);
    }

    #[test]
    fn only_the_known_refusals_are_permanent() {
        for code in PERMANENT_REFUSALS {
            let e = AppError::Sync(format!("{code}: some words"));
            assert_eq!(classify(&e), FailureKind::Permanent { code: code.to_string() }, "{code}");
        }
        let transient = [
            AppError::Sync("could not connect to db.example:5432: connection refused".into()),
            AppError::Sync("server error: canceling statement due to statement timeout".into()),
            AppError::Sync("unknown_error: whatever".into()),
            AppError::Sync("unexpected_thing: x".into()),
            AppError::Sync("".into()),
            AppError::Internal("batch_too_large: not a sync error".into()),
            AppError::Validation("invalid_batch: also not".into()),
        ];
        for e in transient {
            assert_eq!(classify(&e), FailureKind::Transient, "{e}");
        }
    }

    #[test]
    fn failures_back_off_and_a_success_resets() {
        let mut s = RetryState::new();
        assert!(s.is_due(secs(0)));
        let mut now = secs(100);
        let mut waits = Vec::new();
        for _ in 0..4 {
            let RetryDecision::RetryAt(at) = s.on_failure(now, 0.5) else { panic!() };
            assert!(!s.is_due(now) && !s.is_due(at - Duration::from_millis(1)));
            assert!(s.is_due(at));
            waits.push((at - now).as_secs());
            now = at;
        }
        assert_eq!(waits, vec![5, 10, 20, 40]);
        assert_eq!(s.failures(), 4);

        s.on_success();
        assert_eq!(s.failures(), 0);
        assert!(s.is_due(now));
        let RetryDecision::RetryAt(at) = s.on_failure(now, 0.5) else { panic!() };
        assert_eq!((at - now).as_secs(), 5, "starts from the first step again");
    }

    #[test]
    fn a_transient_call_error_is_a_backoff_and_a_permanent_one_stops_the_loop() {
        let mut s = RetryState::new();
        let net = AppError::Sync("could not connect to h:1: timed out".into());
        assert!(matches!(s.on_call_error(&net, secs(0), 0.5), RetryDecision::RetryAt(_)));
        assert_eq!(s.stopped_by(), None);

        let refused = AppError::Sync("device_belongs_to_other_restaurant: not yours".into());
        assert_eq!(
            s.on_call_error(&refused, secs(50), 0.5),
            RetryDecision::Stop { code: "device_belongs_to_other_restaurant".into() }
        );
        assert_eq!(s.stopped_by(), Some("device_belongs_to_other_restaurant"));
        assert!(!s.is_due(secs(1_000_000)), "never due again by itself");
        s.on_success();
        assert!(!s.is_due(secs(1_000_000)), "a success elsewhere does not lift a stop");

        s.resume();
        assert!(s.is_due(secs(0)) && s.failures() == 0 && s.stopped_by().is_none());
    }

    #[test]
    fn the_clock_can_be_any_value_without_panics() {
        let mut s = RetryState::new();
        let huge = Duration::from_secs(u64::MAX / 4);
        for _ in 0..100 {
            s.on_failure(huge, 1.0);
        }
        assert_eq!(s.failures(), 100);
    }
}
