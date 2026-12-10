//! Saving the license request as a text file in Downloads (P4-20). The request is text the person already typed
//! on the activation screen (machine code, restaurant, contact); it holds no secret and no key. Never
//! overwrites an existing file: later copies get a numbered name.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use serde::Serialize;

use crate::errors::{AppError, AppResult};

/// A request is four short lines; anything bigger is not one.
pub const MAX_REQUEST_BYTES: usize = 4 * 1024;
const FILE_STEM: &str = "natra-license-request";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SavedRequest {
    pub path: String,
    pub filename: String,
}

fn check_text(text: &str) -> AppResult<()> {
    if text.trim().is_empty() {
        return Err(AppError::Validation("license request: empty".into()));
    }
    if text.len() > MAX_REQUEST_BYTES {
        return Err(AppError::Validation("license request: too big".into()));
    }
    if !text.starts_with("NATRA license request") {
        return Err(AppError::Validation("license request: not a request".into()));
    }
    if text.chars().any(|c| c == '\u{0}' || (c.is_control() && c != '\n' && c != '\r' && c != '\t')) {
        return Err(AppError::Validation("license request: control characters".into()));
    }
    Ok(())
}

/// Write `text` to `downloads/natra-license-request.txt` (or `-1`, `-2`, ... when that exists).
pub fn save_to_dir(downloads: &Path, text: &str) -> AppResult<SavedRequest> {
    check_text(text)?;
    fs::create_dir_all(downloads).map_err(|e| AppError::Internal(format!("cannot access Downloads: {e}")))?;
    for index in 0..1000 {
        let filename = if index == 0 { format!("{FILE_STEM}.txt") } else { format!("{FILE_STEM}-{index}.txt") };
        let target = downloads.join(&filename);
        let mut file = match OpenOptions::new().create_new(true).write(true).open(&target) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(AppError::Internal(format!("cannot create the request file: {e}"))),
        };
        let saved = file.write_all(text.as_bytes()).and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = saved {
            let _ = fs::remove_file(&target);
            return Err(AppError::Internal(format!("cannot save the request file: {e}")));
        }
        return Ok(SavedRequest { path: target.to_string_lossy().into_owned(), filename });
    }
    Err(AppError::Internal("too many request files in Downloads".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const GOOD: &str = "NATRA license request\r\nMachine code: ABCD-EFGH-JKLM-NP23\r\nRestaurant: Cafe\r\nContact: x\r\n";

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("natra-request-{}-{}", tag, crate::ids::new_id()))
    }

    #[test]
    fn saves_the_exact_text_in_downloads() {
        let dir = temp_dir("save");
        let saved = save_to_dir(&dir, GOOD).unwrap();
        assert_eq!(saved.filename, "natra-license-request.txt");
        assert_eq!(fs::read_to_string(&saved.path).unwrap(), GOOD);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn never_overwrites_an_existing_file() {
        let dir = temp_dir("again");
        let first = save_to_dir(&dir, GOOD).unwrap();
        let second = save_to_dir(&dir, GOOD).unwrap();
        let third = save_to_dir(&dir, GOOD).unwrap();
        assert_eq!(first.filename, "natra-license-request.txt");
        assert_eq!(second.filename, "natra-license-request-1.txt");
        assert_eq!(third.filename, "natra-license-request-2.txt");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_text_that_is_not_a_request() {
        let dir = temp_dir("refuse");
        let too_big = "NATRA license request".repeat(400);
        for bad in ["", "   \n", "hello", too_big.as_str(), "NATRA license request\u{0}x"] {
            assert!(matches!(save_to_dir(&dir, bad), Err(AppError::Validation(_))), "{bad:?}");
        }
        assert!(!dir.exists(), "a refused request creates nothing");
    }

    #[test]
    fn exactly_the_limit_is_fine() {
        let dir = temp_dir("limit");
        let mut text = String::from("NATRA license request\r\n");
        text.push_str(&"a".repeat(MAX_REQUEST_BYTES - text.len()));
        assert_eq!(text.len(), MAX_REQUEST_BYTES);
        assert!(save_to_dir(&dir, &text).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }
}
