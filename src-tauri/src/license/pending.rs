//! The request ticket kept on this computer between "request sent" and "approved" (P4-22):
//! `<app_data>/license_request.json` = `{"request_id": "...", "status_token": "..."}`. The token only lets the
//! holder ASK the website for the status of that one request; it can not sign or approve anything, and the
//! status call also needs this computer's machine code. `activate::activate` deletes the file after a successful activation (P4-29).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::store::write_atomic;

pub const PENDING_FILE: &str = "license_request.json";
const MAX_FILE_BYTES: u64 = 4 * 1024;
const MIN_ID_CHARS: usize = 8;
const MAX_ID_CHARS: usize = 256;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub request_id: String,
    pub status_token: String,
}

// Manual `Debug` (P5-04): a stray `{:?}` / `dbg!` / assert message must never print the status token.
impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ticket")
            .field("request_id", &self.request_id)
            .field("status_token", &"<hidden>")
            .finish()
    }
}

pub fn pending_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(PENDING_FILE)
}

/// What an id or token must look like before it is stored or sent: 8 to 256 printable ASCII characters, no
/// spaces. (Both are long random values made by the website; this only keeps junk and pasted noise out.)
pub fn valid_id(text: &str) -> bool {
    (MIN_ID_CHARS..=MAX_ID_CHARS).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_graphic())
}

/// Whitespace around a pasted value is removed first.
pub fn clean_id(text: &str) -> String {
    text.trim().to_string()
}

pub fn save(app_data_dir: &Path, ticket: &Ticket) -> io::Result<()> {
    if !valid_id(&ticket.request_id) || !valid_id(&ticket.status_token) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a valid request id or token"));
    }
    let json = serde_json::to_vec(ticket).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_atomic(app_data_dir, PENDING_FILE, &json)
}

/// `Ok(None)` = no request pending. A damaged file is `Err`, the caller treats it as "no request" and the
/// person can send or link a new one (which overwrites it).
pub fn load(app_data_dir: &Path) -> io::Result<Option<Ticket>> {
    let path = pending_path(app_data_dir);
    match fs::metadata(&path) {
        Ok(meta) if meta.len() > MAX_FILE_BYTES => {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "request file too big"))
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let bytes = fs::read(&path)?;
    let ticket: Ticket = serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if !valid_id(&ticket.request_id) || !valid_id(&ticket.status_token) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "request file holds invalid values"));
    }
    Ok(Some(ticket))
}

/// Deleting nothing is fine.
pub fn remove(app_data_dir: &Path) -> io::Result<()> {
    match fs::remove_file(pending_path(app_data_dir)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_shows_the_status_token() {
        let t = Ticket { request_id: "req-12345678".into(), status_token: "SECRET-TOKEN-VALUE".into() };
        let text = format!("{t:?}");
        assert!(!text.contains("SECRET-TOKEN-VALUE"), "{text}");
        assert!(text.contains("req-12345678") && text.contains("<hidden>"), "{text}");
    }

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("natra-pending-{}-{}", tag, crate::ids::new_id()))
    }
    fn ticket() -> Ticket {
        Ticket { request_id: "req_0123456789".into(), status_token: "tok-ABCDEFGHIJKLMNOP".into() }
    }

    #[test]
    fn id_rules() {
        assert!(valid_id("abcdefgh"));
        assert!(valid_id(&"a".repeat(256)));
        assert!(!valid_id("abcdefg"));
        assert!(!valid_id(&"a".repeat(257)));
        assert!(!valid_id("abcd efgh"));
        assert!(!valid_id("abcdefgh\n"));
        assert!(!valid_id("abcdefgh\u{e9}"));
        assert_eq!(clean_id("  abcdefgh \r\n"), "abcdefgh");
    }

    #[test]
    fn round_trip_and_remove() {
        let dir = temp_dir("rt");
        assert_eq!(load(&dir).unwrap(), None);
        save(&dir, &ticket()).unwrap();
        assert_eq!(load(&dir).unwrap(), Some(ticket()));
        remove(&dir).unwrap();
        assert_eq!(load(&dir).unwrap(), None);
        remove(&dir).unwrap(); // removing nothing is fine
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_save_replaces_the_first() {
        let dir = temp_dir("replace");
        save(&dir, &ticket()).unwrap();
        let newer = Ticket { request_id: "req_999999999".into(), status_token: "tok-ZZZZZZZZZZZZ".into() };
        save(&dir, &newer).unwrap();
        assert_eq!(load(&dir).unwrap(), Some(newer));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn junk_is_not_saved_and_damage_is_an_error() {
        let dir = temp_dir("junk");
        let bad = Ticket { request_id: "short".into(), status_token: "tok-ABCDEFGHIJKLMNOP".into() };
        assert!(save(&dir, &bad).is_err());
        assert!(!pending_path(&dir).exists());
        fs::create_dir_all(&dir).unwrap();
        fs::write(pending_path(&dir), b"not json").unwrap();
        assert!(load(&dir).is_err());
        fs::write(pending_path(&dir), br#"{"request_id":"x","status_token":"y"}"#).unwrap();
        assert!(load(&dir).is_err());
        fs::write(pending_path(&dir), vec![b' '; 5000]).unwrap();
        assert!(load(&dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
