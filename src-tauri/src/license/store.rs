//! Where the activation key lives on disk (P4-10): `<app_data>/license.dat`, containing the text of the key and
//! nothing else (docs/LICENSE_FORMAT.md section 4). Editing or deleting the file cannot make a key valid: the
//! text is verified again whenever it is loaded (P4-12), and only a key whose signature checks counts.
//!
//! Saving is atomic: the text goes to `license.dat.tmp`, is flushed, and is renamed over the real file, so a
//! crash mid-write leaves the old file or the new one, never half a key. `save_key` refuses text that is not
//! even shaped like a key (the caller verifies first; this is only a last guard against writing junk).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::{clean_key, parse};

pub const LICENSE_FILE: &str = "license.dat";
/// A key is at most 4096 characters; a hand-edited file may add whitespace, but nothing near this much.
const MAX_FILE_BYTES: u64 = 64 * 1024;

pub fn license_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(LICENSE_FILE)
}

/// Write `bytes` to `<dir>/<name>` atomically (temp file in the same folder, flush, rename). Creates `dir`.
pub(crate) fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let target = dir.join(name);
    let temp = dir.join(format!("{}.tmp", name));
    {
        let mut file = fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&temp, &target).map_err(|e| {
        let _ = fs::remove_file(&temp);
        e
    })
}

/// Store the key text as `license.dat`. Whitespace is removed first (so the stored form never has any), and
/// text that is not shaped like a key is refused with `InvalidInput`, leaving any existing file untouched.
pub fn save_key(app_data_dir: &Path, key: &str) -> io::Result<()> {
    let cleaned = clean_key(key);
    if parse(&cleaned).is_err() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a well-formed activation key",
        ));
    }
    write_atomic(app_data_dir, LICENSE_FILE, cleaned.as_bytes())
}

/// The stored key text, whitespace removed, NOT verified. `Ok(None)` = nothing stored (no file, or only
/// whitespace in it). `Err` = the file exists but cannot be a key file (too big, not text, unreadable): the
/// caller treats that as a damaged license, not as "never activated".
pub fn load_key(app_data_dir: &Path) -> io::Result<Option<String>> {
    let path = license_path(app_data_dir);
    let size = match fs::metadata(&path) {
        Ok(meta) => meta.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if size > MAX_FILE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "license file is too large"));
    }
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let cleaned = clean_key(&text);
    Ok(if cleaned.is_empty() { None } else { Some(cleaned) })
}

/// Delete the stored key (nothing happens if there is none).
pub fn remove_key(app_data_dir: &Path) -> io::Result<()> {
    match fs::remove_file(license_path(app_data_dir)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::keys::verify_for_machine_at;
    use crate::license::payload::parse_time;
    use serde_json::Value;

    const VECTORS: &str = include_str!("../../../tests/license_vectors.json");

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("natra-license-{}-{}", tag, crate::ids::new_id()))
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
    fn saving_creates_license_dat_with_exactly_the_key() {
        let dir = temp_dir("create");
        let key = vector("valid");
        save_key(&dir, &key).unwrap();
        let path = dir.join("license.dat");
        assert!(path.is_file());
        assert_eq!(license_path(&dir), path);
        assert_eq!(fs::read_to_string(&path).unwrap(), key); // no newline, nothing else
        assert!(!dir.join("license.dat.tmp").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn load_returns_what_was_saved_and_it_still_verifies() {
        let dir = temp_dir("roundtrip");
        save_key(&dir, &vector("valid")).unwrap();
        let loaded = load_key(&dir).unwrap().expect("a stored key");
        assert_eq!(loaded, vector("valid"));
        let v: Value = serde_json::from_str(VECTORS).unwrap();
        let now = parse_time(v["now"].as_str().unwrap()).unwrap();
        assert!(verify_for_machine_at(&loaded, v["machine"].as_str().unwrap(), now).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_stored_is_none_not_an_error() {
        let dir = temp_dir("missing");
        assert_eq!(load_key(&dir).unwrap(), None); // folder does not even exist
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(load_key(&dir).unwrap(), None); // folder exists, no file
        fs::write(dir.join(LICENSE_FILE), "  \r\n\t ").unwrap();
        assert_eq!(load_key(&dir).unwrap(), None); // only whitespace
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn saving_again_replaces_the_old_key() {
        let dir = temp_dir("replace");
        save_key(&dir, &vector("expired")).unwrap();
        save_key(&dir, &vector("valid")).unwrap();
        assert_eq!(load_key(&dir).unwrap().unwrap(), vector("valid"));
        assert!(!dir.join("license.dat.tmp").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn whitespace_is_removed_when_saving_and_when_loading() {
        let dir = temp_dir("clean");
        let key = vector("valid");
        let wrapped = key
            .as_bytes()
            .chunks(60)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join("\r\n");
        save_key(&dir, &format!("  {}\n", wrapped)).unwrap();
        assert_eq!(fs::read_to_string(dir.join(LICENSE_FILE)).unwrap(), key);
        // a hand-edited file with line breaks is read back as the single-line key
        fs::write(dir.join(LICENSE_FILE), format!("{}\n", wrapped)).unwrap();
        assert_eq!(load_key(&dir).unwrap().unwrap(), key);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn text_that_is_not_a_key_is_refused_and_the_old_file_is_kept() {
        let dir = temp_dir("refuse");
        save_key(&dir, &vector("valid")).unwrap();
        for bad in ["", "   ", "abc", "a.b.c", "payload=.sig=", "hello world"] {
            let err = save_key(&dir, bad).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{:?}", bad);
        }
        assert_eq!(load_key(&dir).unwrap().unwrap(), vector("valid"));
        fs::remove_dir_all(&dir).unwrap();
        // and nothing is created when there was nothing before
        let empty = temp_dir("refuse-new");
        assert!(save_key(&empty, "abc").is_err());
        assert!(!empty.join(LICENSE_FILE).exists());
    }

    #[test]
    fn a_damaged_file_is_an_error_not_none() {
        let dir = temp_dir("damaged");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(LICENSE_FILE), vec![b'a'; (MAX_FILE_BYTES + 1) as usize]).unwrap();
        assert_eq!(load_key(&dir).unwrap_err().kind(), io::ErrorKind::InvalidData);
        fs::write(dir.join(LICENSE_FILE), [0xff, 0xfe, 0x00, 0x80]).unwrap();
        assert!(load_key(&dir).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remove_deletes_the_file_and_is_repeatable() {
        let dir = temp_dir("remove");
        save_key(&dir, &vector("valid")).unwrap();
        remove_key(&dir).unwrap();
        assert!(!dir.join(LICENSE_FILE).exists());
        remove_key(&dir).unwrap(); // already gone: fine
        assert_eq!(load_key(&dir).unwrap(), None);
        fs::remove_dir_all(&dir).unwrap();
    }
}
