//! "This license was revoked online" (P4-32). The optional online check (`postgres/025_license_status.sql`, called
//! after a clean sync cycle by `sync/license_check.rs`) can learn that the cloud has revoked THIS license id. The app
//! then locks at once, and this file makes the lock survive a restart and a re-login: `license.revoked` in the app
//! data folder holds the revoked license ids, one per line, and `state::check_startup` / `gate::verdict_from_files`
//! refuse a key whose id is listed.
//!
//! - A NEW key has a new license id, so it is not listed: handing the customer a fresh key is the way back.
//! - The marker is advisory, like the whole online check (docs/OFFLINE_SYNC_PLAN.md section 14): deleting the file
//!   brings the key back until the next online check finds the revocation again. The signed key, not this file, is
//!   what proves a license; this file can only take access away, never grant it.
//! - An unreadable file counts as "not revoked" (offline-first: a disk hiccup must not lock a restaurant out).
//!   A missing file is the normal case.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::store::write_atomic;

pub const REVOKED_FILE: &str = "license.revoked";
/// Only the newest ids are kept (a device sees a handful of keys in its life).
const MAX_IDS: usize = 20;
/// A file bigger than 20 ids of 36 characters is not ours; it is ignored.
const MAX_FILE_BYTES: u64 = 4096;

pub fn revoked_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(REVOKED_FILE)
}

fn normal(id: &str) -> String {
    id.trim().to_ascii_lowercase()
}

/// A license id as the payload carries it: 36 characters, hex digits and hyphens.
fn looks_like_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

fn read_ids(app_data_dir: &Path) -> Vec<String> {
    let path = revoked_path(app_data_dir);
    match fs::metadata(&path) {
        Ok(meta) if meta.len() <= MAX_FILE_BYTES => {}
        _ => return Vec::new(),
    }
    match fs::read_to_string(&path) {
        Ok(text) => text.lines().map(normal).filter(|l| looks_like_id(l)).collect(),
        Err(_) => Vec::new(),
    }
}

/// Is this license id listed as revoked on this computer?
pub fn is_revoked(app_data_dir: &Path, license_id: &str) -> bool {
    let wanted = normal(license_id);
    looks_like_id(&wanted) && read_ids(app_data_dir).iter().any(|id| *id == wanted)
}

/// Remember that `license_id` was revoked online. Idempotent. Refuses text that is not a license id.
pub fn mark_revoked(app_data_dir: &Path, license_id: &str) -> io::Result<()> {
    let id = normal(license_id);
    if !looks_like_id(&id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a license id"));
    }
    let mut ids = read_ids(app_data_dir);
    if ids.contains(&id) {
        return Ok(());
    }
    ids.push(id);
    if ids.len() > MAX_IDS {
        let drop = ids.len() - MAX_IDS;
        ids.drain(..drop);
    }
    let mut text = ids.join("\n");
    text.push('\n');
    write_atomic(app_data_dir, REVOKED_FILE, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "11111111-2222-4333-8444-555555555555";
    const B: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("natra-revoked-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn nothing_is_revoked_without_the_file() {
        let dir = temp_dir("none");
        assert!(!is_revoked(&dir, A));
        assert!(!is_revoked(&dir.join("missing-folder"), A));
    }

    #[test]
    fn a_marked_id_is_revoked_and_another_is_not() {
        let dir = temp_dir("mark");
        mark_revoked(&dir, A).unwrap();
        assert!(is_revoked(&dir, A));
        assert!(!is_revoked(&dir, B), "a new key has a new id and is not affected");
    }

    #[test]
    fn marking_twice_keeps_one_line_and_case_does_not_matter() {
        let dir = temp_dir("twice");
        mark_revoked(&dir, A).unwrap();
        mark_revoked(&dir, &A.to_uppercase()).unwrap();
        let text = fs::read_to_string(revoked_path(&dir)).unwrap();
        assert_eq!(text, format!("{A}\n"));
        assert!(is_revoked(&dir, &A.to_uppercase()));
    }

    #[test]
    fn several_ids_are_kept_and_only_the_newest_twenty_survive() {
        let dir = temp_dir("many");
        for n in 0..25 {
            mark_revoked(&dir, &format!("00000000-0000-4000-8000-{n:012}")).unwrap();
        }
        assert!(!is_revoked(&dir, "00000000-0000-4000-8000-000000000000"), "the oldest dropped out");
        assert!(is_revoked(&dir, "00000000-0000-4000-8000-000000000024"));
        assert_eq!(fs::read_to_string(revoked_path(&dir)).unwrap().lines().count(), 20);
    }

    #[test]
    fn text_that_is_not_an_id_is_refused_and_never_matches() {
        let dir = temp_dir("junk");
        for bad in ["", "not-an-id", "11111111-2222-4333-8444-55555555555", "11111111-2222-4333-8444-55555555555g"] {
            assert_eq!(mark_revoked(&dir, bad).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{bad}");
            assert!(!is_revoked(&dir, bad));
        }
        assert!(!revoked_path(&dir).exists(), "nothing was written");
    }

    #[test]
    fn a_hand_edited_or_oversized_file_cannot_revoke_by_accident() {
        let dir = temp_dir("edited");
        fs::write(revoked_path(&dir), format!("junk\n\n  {A}  \nmore junk\n")).unwrap();
        assert!(is_revoked(&dir, A), "padding and junk lines are ignored, the id still counts");
        fs::write(revoked_path(&dir), "x".repeat(5000) + "\n" + A).unwrap();
        assert!(!is_revoked(&dir, A), "a file over the size limit is not ours and is ignored");
    }

    #[test]
    fn an_unreadable_file_counts_as_not_revoked() {
        let dir = temp_dir("unreadable");
        fs::create_dir_all(revoked_path(&dir)).unwrap(); // a folder where the file should be
        assert!(!is_revoked(&dir, A));
    }
}
