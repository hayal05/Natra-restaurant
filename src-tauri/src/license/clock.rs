//! Step 8 of the verification (P4-11): clock rollback. The app keeps the latest time it has ever seen in
//! `<app_data>/last_seen.dat`; if the computer's clock is later found to be EARLIER than that (beyond a small
//! tolerance), the license is refused as `clock_rolled_back`. This is what stops "set the clock back to keep an
//! expired key alive".
//!
//! Protection of the file: it holds `<unix_seconds>.<mac>` where `mac` is a SHA-256 over an app label, this
//! computer's machine code and the seconds. Editing the number, copying the file from another computer, or
//! writing garbage fails the check and is treated as tampering (`RolledBack`). HONEST LIMIT: the label is in
//! the binary, so a determined person who reverse-engineers the app can forge or delete the file (deleting it
//! looks like a first run). This stops casual clock changes, not an attacker; revocation and renewal checked
//! online during sync (docs/LICENSE_FORMAT.md section 7) are the stronger control.
//!
//! The stored time never goes down. A backwards step of up to `TOLERANCE_SECS` is accepted without being
//! recorded, so a time-sync correction does not lock out an honest computer.

use std::fs;
use std::io;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use sha2::{Digest, Sha256};

use super::keys::verify_for_machine_at;
use super::payload::Payload;
use super::store::write_atomic;
use super::LicenseError;

pub const CLOCK_FILE: &str = "last_seen.dat";
/// How far back the clock may step before it counts as rolled back (5 minutes).
pub const TOLERANCE_SECS: i64 = 300;
const MAX_FILE_BYTES: u64 = 256;

/// Why the clock check did not pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClockError {
    /// The clock is earlier than the latest time seen, or the record was tampered with.
    RolledBack,
    /// The record could not be read or written (disk problem). Not a verdict on the clock.
    Storage(String),
}

fn mac(machine: &str, seconds: i64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"NATRA-clock-v1");
    hasher.update([0u8]);
    hasher.update(machine.as_bytes());
    hasher.update([0u8]);
    hasher.update(seconds.to_string().as_bytes());
    let digest = hasher.finalize();
    digest[..16].iter().map(|b| format!("{:02x}", b)).collect()
}

fn encode(machine: &str, seconds: i64) -> String {
    format!("{}.{}", seconds, mac(machine, seconds))
}

fn decode(machine: &str, text: &str) -> Option<i64> {
    let (seconds_text, their_mac) = text.trim().split_once('.')?;
    let seconds: i64 = seconds_text.parse().ok()?;
    if their_mac == mac(machine, seconds) {
        Some(seconds)
    } else {
        None
    }
}

/// The pure rule. `last` = the latest time recorded, `now` = the clock. Returns the time to record
/// (`Some(now)` when the clock moved forward or nothing was recorded yet), `None` when nothing needs writing,
/// or `RolledBack` when `now` is more than `TOLERANCE_SECS` earlier than `last`.
pub fn evaluate(
    last: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, ClockError> {
    match last {
        None => Ok(Some(now)),
        Some(last) => {
            if now < last - Duration::seconds(TOLERANCE_SECS) {
                Err(ClockError::RolledBack)
            } else if now > last {
                Ok(Some(now))
            } else {
                Ok(None)
            }
        }
    }
}

/// The recorded latest time. `Ok(None)` = no record yet (first run). A record that fails its check is
/// `RolledBack` (tampered).
pub fn read_last_seen(app_data_dir: &Path, machine: &str) -> Result<Option<DateTime<Utc>>, ClockError> {
    let path = app_data_dir.join(CLOCK_FILE);
    let size = match fs::metadata(&path) {
        Ok(meta) => meta.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ClockError::Storage(e.to_string())),
    };
    if size > MAX_FILE_BYTES {
        return Err(ClockError::RolledBack);
    }
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => return Err(ClockError::RolledBack),
        Err(e) => return Err(ClockError::Storage(e.to_string())),
    };
    let seconds = decode(machine, &text).ok_or(ClockError::RolledBack)?;
    match Utc.timestamp_opt(seconds, 0).single() {
        Some(time) => Ok(Some(time)),
        None => Err(ClockError::RolledBack),
    }
}

/// Step 8: compare `now` with the recorded latest time and record `now` if it is later. On `RolledBack` the
/// record is left as it is.
pub fn check_and_record(
    app_data_dir: &Path,
    machine: &str,
    now: DateTime<Utc>,
) -> Result<(), ClockError> {
    let last = read_last_seen(app_data_dir, machine)?;
    if let Some(new_last) = evaluate(last, now)? {
        write_atomic(
            app_data_dir,
            CLOCK_FILE,
            encode(machine, new_last.timestamp()).as_bytes(),
        )
        .map_err(|e| ClockError::Storage(e.to_string()))?;
    }
    Ok(())
}

/// Why the full check (steps 1 to 8) failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FullError {
    License(LicenseError),
    Storage(String),
}

impl FullError {
    /// The stable code for the screen; a disk problem is `storage`.
    pub fn code(&self) -> &str {
        match self {
            FullError::License(e) => e.code(),
            FullError::Storage(_) => "storage",
        }
    }
}

/// Steps 1 to 8 in the order of the spec: signature chain, fields, machine, expiry, then the clock. The clock
/// record is touched only for a key that passed steps 1 to 7, so a bad key never moves it.
pub fn verify_full(
    app_data_dir: &Path,
    key: &str,
    this_machine: &str,
    now: DateTime<Utc>,
) -> Result<Payload, FullError> {
    let payload = verify_for_machine_at(key, this_machine, now).map_err(FullError::License)?;
    match check_and_record(app_data_dir, this_machine, now) {
        Ok(()) => Ok(payload),
        Err(ClockError::RolledBack) => Err(FullError::License(LicenseError::ClockRolledBack)),
        Err(ClockError::Storage(e)) => Err(FullError::Storage(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::path::PathBuf;

    const VECTORS: &str = include_str!("../../../tests/license_vectors.json");
    const MACHINE: &str = "7K2M-9QXD-4TPA-H3WZ";

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("natra-clock-{}-{}", tag, crate::ids::new_id()))
    }

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
    }

    fn vector(name: &str) -> String {
        let v: Value = serde_json::from_str(VECTORS).unwrap();
        v["vectors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["name"] == name)
            .unwrap()["key"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn rule_first_run_forward_same_and_small_step_back() {
        let t = at(2026, 12, 9, 9, 0, 0);
        assert_eq!(evaluate(None, t), Ok(Some(t)));
        assert_eq!(evaluate(Some(t), t), Ok(None));
        let later = t + Duration::seconds(1);
        assert_eq!(evaluate(Some(t), later), Ok(Some(later)));
        // back by less than, and exactly, the tolerance: accepted, nothing recorded
        assert_eq!(evaluate(Some(t), t - Duration::seconds(299)), Ok(None));
        assert_eq!(evaluate(Some(t), t - Duration::seconds(TOLERANCE_SECS)), Ok(None));
    }

    #[test]
    fn rule_rejects_a_clock_set_back_beyond_the_tolerance() {
        let t = at(2026, 12, 9, 9, 0, 0);
        assert_eq!(
            evaluate(Some(t), t - Duration::seconds(TOLERANCE_SECS + 1)),
            Err(ClockError::RolledBack)
        );
        assert_eq!(evaluate(Some(t), t - Duration::days(1)), Err(ClockError::RolledBack));
        assert_eq!(evaluate(Some(t), t - Duration::days(400)), Err(ClockError::RolledBack));
    }

    #[test]
    fn first_check_creates_the_record_in_the_expected_form() {
        let dir = temp_dir("create");
        let now = at(2026, 12, 9, 9, 0, 0);
        check_and_record(&dir, MACHINE, now).unwrap();
        let text = fs::read_to_string(dir.join(CLOCK_FILE)).unwrap();
        let (seconds, mac_text) = text.split_once('.').unwrap();
        assert_eq!(seconds, now.timestamp().to_string());
        assert_eq!(mac_text.len(), 32);
        assert!(mac_text.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(read_last_seen(&dir, MACHINE).unwrap(), Some(now));
        assert!(!dir.join("last_seen.dat.tmp").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_record_follows_the_clock_forward_and_never_goes_back() {
        let dir = temp_dir("forward");
        let t0 = at(2026, 12, 9, 9, 0, 0);
        check_and_record(&dir, MACHINE, t0).unwrap();
        let t1 = t0 + Duration::hours(5);
        check_and_record(&dir, MACHINE, t1).unwrap();
        assert_eq!(read_last_seen(&dir, MACHINE).unwrap(), Some(t1));
        // a 2-minute step back is tolerated and does NOT lower the record
        check_and_record(&dir, MACHINE, t1 - Duration::minutes(2)).unwrap();
        assert_eq!(read_last_seen(&dir, MACHINE).unwrap(), Some(t1));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_clock_rolled_back_a_day_is_rejected_and_the_record_is_kept() {
        let dir = temp_dir("rollback");
        let t0 = at(2026, 12, 9, 9, 0, 0);
        check_and_record(&dir, MACHINE, t0).unwrap();
        let before = fs::read_to_string(dir.join(CLOCK_FILE)).unwrap();
        let err = check_and_record(&dir, MACHINE, t0 - Duration::days(1)).unwrap_err();
        assert_eq!(err, ClockError::RolledBack);
        assert_eq!(fs::read_to_string(dir.join(CLOCK_FILE)).unwrap(), before);
        // once the clock is right again everything works
        check_and_record(&dir, MACHINE, t0 + Duration::minutes(1)).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_edited_or_foreign_or_garbage_record_is_tampering() {
        let dir = temp_dir("tamper");
        let t0 = at(2026, 12, 9, 9, 0, 0);
        check_and_record(&dir, MACHINE, t0).unwrap();
        let path = dir.join(CLOCK_FILE);
        let good = fs::read_to_string(&path).unwrap();
        let (_, mac_text) = good.split_once('.').unwrap();

        // someone edits the time to something earlier, keeping the old mac
        fs::write(&path, format!("{}.{}", t0.timestamp() - 86_400, mac_text)).unwrap();
        assert_eq!(read_last_seen(&dir, MACHINE), Err(ClockError::RolledBack));
        // plain number, no mac
        fs::write(&path, t0.timestamp().to_string()).unwrap();
        assert_eq!(check_and_record(&dir, MACHINE, t0), Err(ClockError::RolledBack));
        // garbage, empty, huge, not text
        for bad in [&b"hello"[..], b"", b".", b"a.b", &[0xff, 0xfe, 0x00][..]] {
            fs::write(&path, bad).unwrap();
            assert_eq!(read_last_seen(&dir, MACHINE), Err(ClockError::RolledBack), "{:?}", bad);
        }
        fs::write(&path, vec![b'1'; 1000]).unwrap();
        assert_eq!(read_last_seen(&dir, MACHINE), Err(ClockError::RolledBack));
        // a record written for another computer does not count on this one
        fs::write(&path, &good).unwrap();
        assert_eq!(read_last_seen(&dir, "AAAA-BBBB-CCCC-DDDD"), Err(ClockError::RolledBack));
        assert_eq!(read_last_seen(&dir, MACHINE).unwrap(), Some(t0)); // the genuine file still reads
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_record_is_a_first_run() {
        // Documented limit: deleting the file resets it (see the module comment).
        let dir = temp_dir("missing");
        assert_eq!(read_last_seen(&dir, MACHINE).unwrap(), None);
        check_and_record(&dir, MACHINE, at(2026, 1, 1, 0, 0, 0)).unwrap();
        fs::remove_file(dir.join(CLOCK_FILE)).unwrap();
        assert_eq!(read_last_seen(&dir, MACHINE).unwrap(), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mac_depends_on_machine_and_time() {
        assert_ne!(mac("A", 1), mac("B", 1));
        assert_ne!(mac("A", 1), mac("A", 2));
        assert_eq!(decode("A", &encode("A", 1_800_000_000)), Some(1_800_000_000));
        assert_eq!(decode("B", &encode("A", 1_800_000_000)), None);
    }

    #[test]
    fn full_chain_accepts_the_valid_vector_and_records_the_time() {
        let dir = temp_dir("full-ok");
        let now = at(2026, 12, 9, 9, 0, 0);
        let p = verify_full(&dir, &vector("valid"), MACHINE, now).unwrap();
        assert_eq!(p.customer, "Natra Grill");
        assert_eq!(read_last_seen(&dir, MACHINE).unwrap(), Some(now));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn full_chain_rejects_a_rolled_back_clock_with_the_spec_code() {
        let dir = temp_dir("full-rollback");
        let now = at(2026, 12, 9, 9, 0, 0);
        verify_full(&dir, &vector("valid"), MACHINE, now).unwrap();
        // the same valid key an hour earlier on the clock: clock_rolled_back
        let err = verify_full(&dir, &vector("valid"), MACHINE, now - Duration::hours(1)).unwrap_err();
        assert_eq!(err, FullError::License(LicenseError::ClockRolledBack));
        assert_eq!(err.code(), "clock_rolled_back");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn expiry_wins_over_the_clock_and_bad_keys_never_touch_the_record() {
        let dir = temp_dir("full-order");
        let now = at(2026, 12, 9, 9, 0, 0);
        // expired key: step 7 fails, the clock record is not even created
        let err = verify_full(&dir, &vector("expired"), MACHINE, now).unwrap_err();
        assert_eq!(err, FullError::License(LicenseError::Expired));
        assert!(!dir.join(CLOCK_FILE).exists());
        // tampered key, wrong machine: same
        assert_eq!(
            verify_full(&dir, &vector("tampered"), MACHINE, now).unwrap_err(),
            FullError::License(LicenseError::BadSignature)
        );
        assert_eq!(
            verify_full(&dir, &vector("valid"), "AAAA-BBBB-CCCC-DDDD", now).unwrap_err(),
            FullError::License(LicenseError::WrongMachine)
        );
        assert!(!dir.join(CLOCK_FILE).exists());
        // an expired key with a rolled-back clock is "expired" (step 7 before step 8)
        verify_full(&dir, &vector("valid"), MACHINE, now).unwrap();
        let err = verify_full(&dir, &vector("expired"), MACHINE, now - Duration::days(30)).unwrap_err();
        assert_eq!(err, FullError::License(LicenseError::Expired));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn full_chain_runs_the_shared_vectors_with_a_fresh_record_each() {
        let v: Value = serde_json::from_str(VECTORS).unwrap();
        let machine = v["machine"].as_str().unwrap();
        let now = crate::license::payload::parse_time(v["now"].as_str().unwrap()).unwrap();
        for item in v["vectors"].as_array().unwrap() {
            let dir = temp_dir("full-vectors");
            let got = match verify_full(&dir, item["key"].as_str().unwrap(), machine, now) {
                Ok(_) => "valid".to_string(),
                Err(e) => e.code().to_string(),
            };
            assert_eq!(got, item["expect"].as_str().unwrap(), "vector {}", item["name"]);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn an_unwritable_folder_is_a_storage_error_not_a_rollback() {
        // a FILE where the folder should be: create_dir_all / create fails
        let base = temp_dir("storage");
        fs::create_dir_all(&base).unwrap();
        let blocker = base.join("blocker");
        fs::write(&blocker, "x").unwrap();
        let err = check_and_record(&blocker, MACHINE, at(2026, 12, 9, 9, 0, 0)).unwrap_err();
        assert!(matches!(err, ClockError::Storage(_)), "{:?}", err);
        fs::remove_dir_all(&base).unwrap();
    }
}
