//! The public keys this app trusts (P4-05): a compile-time `kid -> 32-byte Ed25519 public key` table
//! (docs/LICENSE_FORMAT.md, sections 2 and 6). Public keys only; the private key never enters the repo.
//!
//! `TRUSTED_KEYS` holds the production public key `k1` (32 bytes, public half only). In `cargo test` builds (and only there) the throwaway key `test-1` of
//! `tests/license_vectors.json` is trusted too, so the shared vectors can be checked; a normal build has no
//! test key at all (a test below guards that).

use chrono::{DateTime, Utc};

use super::payload::{check_expiry, check_machine, parse_payload, Payload};
use super::{verify_with, LicenseError, VerifiedKey};

pub type PublicKey = [u8; 32];

/// Production keys, e.g. `("k1", [0x12, 0x34, ... 32 bytes ...])`. Each `kid` follows the `a-z 0-9 - _`
/// rule (1 to 32 characters) and appears once. A rotation adds a new entry in a release and drops the old
/// one in a later release (spec section 6).
pub const TRUSTED_KEYS: &[(&str, PublicKey)] = &[
    (
        "k1",
        [
            0xe7, 0x05, 0xeb, 0x8e, 0x63, 0x56, 0x54, 0xf1, 0xff, 0x5d, 0x8b, 0x4d, 0x0a, 0x25, 0xf5, 0xf8,
            0xd3, 0x9d, 0x3d, 0x8e, 0xc5, 0xaf, 0x56, 0x47, 0x71, 0xf8, 0x3a, 0x36, 0xe5, 0x86, 0x82, 0xaa,
        ],
    ),
];

fn lookup(table: &[(&str, PublicKey)], kid: &str) -> Option<PublicKey> {
    table.iter().find(|(k, _)| *k == kid).map(|(_, key)| *key)
}

#[cfg(test)]
fn test_key(kid: &str) -> Option<PublicKey> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    if kid != "test-1" {
        return None;
    }
    let vectors: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/license_vectors.json")).ok()?;
    let text = vectors["public_keys"]["test-1"].as_str()?;
    URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok()
}

#[cfg(not(test))]
fn test_key(_kid: &str) -> Option<PublicKey> {
    None
}

/// The public key for a `kid`, or `None` (the key is then refused as `unknown_kid`).
pub fn find_public_key(kid: &str) -> Option<PublicKey> {
    lookup(TRUSTED_KEYS, kid).or_else(|| test_key(kid))
}

/// Steps 1 to 4 of the spec against the app's own key table.
pub fn verify(key: &str) -> Result<VerifiedKey, LicenseError> {
    verify_with(key, find_public_key)
}

/// Steps 1 to 7: `verify_for_machine`, then the expiry against `now` (P4-09). `now` is passed in (the caller
/// reads the clock once) so tests and the shared vectors can use a fixed time. The clock-rollback check
/// (step 8) needs stored state and lives in `clock.rs` (P4-11).
pub fn verify_for_machine_at(
    key: &str,
    this_machine: &str,
    now: DateTime<Utc>,
) -> Result<Payload, LicenseError> {
    let payload = verify_for_machine(key, this_machine)?;
    check_expiry(&payload, now)?;
    Ok(payload)
}

/// Steps 1 to 6: the signature chain, then the payload fields, then "this key is for THIS computer".
/// `this_machine` is `machine::machine_code()`. Expiry is `verify_for_machine_at`; the clock is `clock.rs`.
pub fn verify_for_machine(key: &str, this_machine: &str) -> Result<Payload, LicenseError> {
    let verified = verify(key)?;
    let payload = parse_payload(verified.payload())?;
    check_machine(&payload, this_machine)?;
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::valid_kid;
    use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
    use std::collections::HashSet;

    fn vector_key(name: &str) -> String {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/license_vectors.json")).unwrap();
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
    fn unknown_kid_is_rejected() {
        let sk = SigningKey::from_bytes(&[5u8; 32]);
        let payload = br#"{"v":1,"kid":"zz-unknown"}"#;
        let key = format!(
            "{}.{}",
            base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, payload),
            base64::Engine::encode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                sk.sign(payload).to_bytes()
            )
        );
        assert_eq!(verify(&key).unwrap_err(), LicenseError::UnknownKid);
        assert!(find_public_key("zz-unknown").is_none());
        assert!(find_public_key("").is_none());
    }

    #[test]
    fn the_test_build_trusts_the_vector_key_and_verify_uses_the_table() {
        assert!(find_public_key("test-1").is_some());
        assert!(verify(&vector_key("valid")).is_ok());
        assert_eq!(
            verify(&vector_key("tampered")).unwrap_err(),
            LicenseError::BadSignature
        );
    }

    #[test]
    fn lookup_finds_exact_kids_only() {
        let table: &[(&str, PublicKey)] = &[("a-1", [1u8; 32]), ("b-2", [2u8; 32])];
        assert_eq!(lookup(table, "a-1"), Some([1u8; 32]));
        assert_eq!(lookup(table, "b-2"), Some([2u8; 32]));
        assert_eq!(lookup(table, "a"), None);
        assert_eq!(lookup(table, "A-1"), None);
        assert_eq!(lookup(&[], "a-1"), None);
    }

    #[test]
    fn production_table_is_clean() {
        let mut seen = HashSet::new();
        for (kid, key) in TRUSTED_KEYS {
            assert!(valid_kid(kid), "bad kid {}", kid);
            assert!(seen.insert(*kid), "duplicate kid {}", kid);
            assert!(
                !kid.starts_with("test"),
                "the throwaway test key must never be in the production table"
            );
            assert!(VerifyingKey::from_bytes(key).is_ok(), "kid {} is not a valid public key", kid);
            assert_ne!(*key, [0u8; 32], "kid {} is an all-zero placeholder", kid);
        }
    }
}
