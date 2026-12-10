//! Activation keys (P4-04). The format is fixed in `docs/LICENSE_FORMAT.md`; this file is steps 1 to 4
//! of its section 4 (shape, key id, signature, version). `payload.rs` is steps 5 and 6 (fields, machine,
//! P4-08), expiry is step 7 (P4-09) and `clock.rs` is step 8 plus the full chain (P4-11).
//!
//! A key is `<base64url(payload)>.<base64url(signature)>` and the signature covers the exact payload
//! bytes. Nothing is re-encoded: the bytes that were decoded are the bytes that are verified. The key is
//! untrusted input until `verify_signature` has passed, so before that the payload is read only for `kid`
//! (and, after the signature, for `v`), never for anything else.
//!
//! The public keys are not in this file: `verify_with` takes a `kid -> public key` lookup; `keys::verify` plugs
//! in the app's own compile-time table (P4-05). Tests use `tests/license_vectors.json`, the same data the website tests use.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;

pub mod activate;
pub mod approval;
pub mod clock;
pub mod gate;
pub mod keys;
pub mod machine;
pub mod online;
pub mod payload;
pub mod pending;
pub mod request_file;
pub mod revoked;
pub mod state;
pub mod store;
pub mod transport;
pub mod website;

#[cfg(test)]
mod payload_tests;
#[cfg(test)]
mod tests;

/// Whole key, in characters, checked before any decoding.
pub const MAX_KEY_LEN: usize = 4096;
/// Decoded payload, in bytes.
pub const MAX_PAYLOAD_LEN: usize = 2048;
/// Encoded length of `MAX_PAYLOAD_LEN` bytes in unpadded base64url: ceil(2048 * 4 / 3).
const MAX_PAYLOAD_B64_LEN: usize = 2731;
pub const SIGNATURE_LEN: usize = 64;
/// The only payload version this app understands.
pub const FORMAT_VERSION: u64 = 1;

/// Why a key was refused. One variant per stable error code of the spec (section 4); the screen turns
/// the code into a plain sentence (P4-18).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseError {
    Malformed,
    UnknownKid,
    UnsupportedVersion,
    BadSignature,
    InvalidField,
    WrongMachine,
    Expired,
    ClockRolledBack,
}

impl LicenseError {
    /// The stable code used by the spec and `tests/license_vectors.json`.
    pub fn code(self) -> &'static str {
        match self {
            LicenseError::Malformed => "malformed",
            LicenseError::UnknownKid => "unknown_kid",
            LicenseError::UnsupportedVersion => "unsupported_version",
            LicenseError::BadSignature => "bad_signature",
            LicenseError::InvalidField => "invalid_field",
            LicenseError::WrongMachine => "wrong_machine",
            LicenseError::Expired => "expired",
            LicenseError::ClockRolledBack => "clock_rolled_back",
        }
    }
}

impl std::fmt::Display for LicenseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "license error: {}", self.code())
    }
}

impl std::error::Error for LicenseError {}

/// A key that has the right shape: payload bytes and a 64-byte signature. NOT yet trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedKey {
    payload: Vec<u8>,
    signature: [u8; SIGNATURE_LEN],
}

impl ParsedKey {
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    pub fn signature(&self) -> &[u8; SIGNATURE_LEN] {
        &self.signature
    }
}

/// A key whose signature (and version) checked. Only now may the payload be believed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedKey {
    kid: String,
    payload: Vec<u8>,
}

impl VerifiedKey {
    pub fn kid(&self) -> &str {
        &self.kid
    }

    /// The exact signed payload bytes (UTF-8 JSON). Field validation is step 5 (later task).
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

/// What a person pastes or imports: removes every ASCII whitespace character (spec section 1), so a key
/// copied from an email or a wrapped screen still works. `parse` itself is strict and refuses whitespace.
pub fn clean_key(input: &str) -> String {
    input.chars().filter(|c| !c.is_ascii_whitespace()).collect()
}

/// Step 1, shape: size limits, exactly one `.`, unpadded base64url on both sides, 64-byte signature.
pub fn parse(key: &str) -> Result<ParsedKey, LicenseError> {
    if key.is_empty() || key.len() > MAX_KEY_LEN {
        return Err(LicenseError::Malformed);
    }
    let mut parts = key.split('.');
    let (Some(payload_b64), Some(signature_b64), None) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(LicenseError::Malformed);
    };
    if payload_b64.is_empty() || payload_b64.len() > MAX_PAYLOAD_B64_LEN {
        return Err(LicenseError::Malformed);
    }
    // URL_SAFE_NO_PAD refuses `=`, `+`, `/` and non-canonical trailing bits.
    let payload = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| LicenseError::Malformed)?;
    if payload.is_empty() || payload.len() > MAX_PAYLOAD_LEN {
        return Err(LicenseError::Malformed);
    }
    let signature: [u8; SIGNATURE_LEN] = URL_SAFE_NO_PAD
        .decode(signature_b64)
        .map_err(|_| LicenseError::Malformed)?
        .try_into()
        .map_err(|_| LicenseError::Malformed)?;
    Ok(ParsedKey { payload, signature })
}

/// The payload must be a JSON object: `{` is the first byte (no BOM, no leading space, and a JSON array
/// cannot sneak through as a "struct").
fn is_object(payload: &[u8]) -> bool {
    payload.first() == Some(&b'{')
}

#[derive(Deserialize)]
struct KidOnly {
    kid: String,
}

#[derive(Deserialize)]
struct VersionOnly {
    v: serde_json::Number,
}

pub(crate) fn valid_kid(kid: &str) -> bool {
    !kid.is_empty()
        && kid.len() <= 32
        && kid
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Step 2: read ONLY `kid`. Anything but a string of 1 to 32 characters of `a-z 0-9 - _` is `Malformed`
/// (a duplicate `kid` too: the derive refuses duplicate fields, so two parsers cannot disagree).
pub fn read_kid(payload: &[u8]) -> Result<String, LicenseError> {
    if !is_object(payload) {
        return Err(LicenseError::Malformed);
    }
    let parsed: KidOnly = serde_json::from_slice(payload).map_err(|_| LicenseError::Malformed)?;
    if !valid_kid(&parsed.kid) {
        return Err(LicenseError::Malformed);
    }
    Ok(parsed.kid)
}

/// Step 3: `v` must be the integer 1. Unreadable (missing, not an integer, duplicate) is `Malformed`;
/// a readable other number is `UnsupportedVersion`. Run it only AFTER the signature has passed.
pub fn check_version(payload: &[u8]) -> Result<(), LicenseError> {
    if !is_object(payload) {
        return Err(LicenseError::Malformed);
    }
    let parsed: VersionOnly = serde_json::from_slice(payload).map_err(|_| LicenseError::Malformed)?;
    match parsed.v.as_u64() {
        None => Err(LicenseError::Malformed),
        Some(FORMAT_VERSION) => Ok(()),
        Some(_) => Err(LicenseError::UnsupportedVersion),
    }
}

/// Step 4: strict Ed25519 (`verify_strict`) of the signature over the exact payload bytes. A public key
/// that is not a valid point is reported as `BadSignature` too (it can only come from the app's own table).
pub fn verify_signature(parsed: &ParsedKey, public_key: &[u8; 32]) -> Result<(), LicenseError> {
    let verifying_key = VerifyingKey::from_bytes(public_key).map_err(|_| LicenseError::BadSignature)?;
    let signature = Signature::from_bytes(parsed.signature());
    verifying_key
        .verify_strict(parsed.payload(), &signature)
        .map_err(|_| LicenseError::BadSignature)
}

/// Steps 1 to 4 in the order of the spec: shape, `kid` lookup, signature, version. `find_key` maps a `kid`
/// to its 32-byte public key (`None` = not trusted: `UnknownKid`). Nothing but `kid` is read from the
/// payload before the signature has passed.
pub fn verify_with<F>(key: &str, find_key: F) -> Result<VerifiedKey, LicenseError>
where
    F: Fn(&str) -> Option<[u8; 32]>,
{
    let parsed = parse(key)?;
    let kid = read_kid(parsed.payload())?;
    let public_key = find_key(&kid).ok_or(LicenseError::UnknownKid)?;
    verify_signature(&parsed, &public_key)?;
    check_version(parsed.payload())?;
    Ok(VerifiedKey {
        kid,
        payload: parsed.payload,
    })
}
