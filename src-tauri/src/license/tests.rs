//! P4-04 tests. The three shared vectors (`tests/license_vectors.json`, P4-02) plus keys signed here with a
//! fixed throwaway test key so the odd payloads (no `kid`, `v` 2, duplicates...) can be made.

use super::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::Value;

const VECTORS: &str = include_str!("../../../tests/license_vectors.json");

fn vectors() -> Value {
    serde_json::from_str(VECTORS).expect("vectors file is JSON")
}

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn vector_public_key() -> [u8; 32] {
    let v = vectors();
    let text = v["public_keys"]["test-1"].as_str().expect("test-1 key");
    URL_SAFE_NO_PAD
        .decode(text)
        .expect("base64url")
        .try_into()
        .expect("32 bytes")
}

fn vector_key(name: &str) -> String {
    let v = vectors();
    let found = v["vectors"]
        .as_array()
        .expect("vectors array")
        .iter()
        .find(|x| x["name"] == name)
        .expect("vector exists");
    found["key"].as_str().expect("key text").to_string()
}

fn find_vector_key(kid: &str) -> Option<[u8; 32]> {
    if kid == "test-1" {
        Some(vector_public_key())
    } else {
        None
    }
}

fn local_signing_key() -> SigningKey {
    SigningKey::from_bytes(&[7u8; 32])
}

fn find_local_key(kid: &str) -> Option<[u8; 32]> {
    if kid == "loc-1" {
        Some(local_signing_key().verifying_key().to_bytes())
    } else {
        None
    }
}

fn sign_local(payload: &[u8]) -> String {
    let signature = local_signing_key().sign(payload);
    format!("{}.{}", b64(payload), b64(&signature.to_bytes()))
}

#[test]
fn valid_vector_passes_steps_1_to_4() {
    let ok = verify_with(&vector_key("valid"), find_vector_key).expect("valid key");
    assert_eq!(ok.kid(), "test-1");
    assert!(ok.payload().starts_with(b"{"));
}

#[test]
fn tampered_vector_is_bad_signature() {
    let err = verify_with(&vector_key("tampered"), find_vector_key).unwrap_err();
    assert_eq!(err, LicenseError::BadSignature);
    assert_eq!(err.code(), "bad_signature");
}

#[test]
fn expired_vector_has_a_good_signature_expiry_is_a_later_step() {
    // Steps 1 to 4 do not look at `expires`; P4-09 turns this vector into `expired`.
    assert!(verify_with(&vector_key("expired"), find_vector_key).is_ok());
}

#[test]
fn every_vector_matches_its_expectation_for_steps_1_to_4() {
    let v = vectors();
    for item in v["vectors"].as_array().expect("array") {
        let key = item["key"].as_str().expect("key");
        let expect = item["expect"].as_str().expect("expect");
        let got = match verify_with(key, find_vector_key) {
            Ok(_) => "valid_so_far",
            Err(e) => e.code(),
        };
        match expect {
            // `valid` and `expired` differ only in steps 5 to 8.
            "valid" | "expired" | "wrong_machine" | "clock_rolled_back" | "invalid_field" => {
                assert_eq!(got, "valid_so_far", "vector {}", item["name"])
            }
            other => assert_eq!(got, other, "vector {}", item["name"]),
        }
    }
}

#[test]
fn unknown_kid_is_refused() {
    let err = verify_with(&vector_key("valid"), |_| None).unwrap_err();
    assert_eq!(err, LicenseError::UnknownKid);
}

#[test]
fn a_different_public_key_is_bad_signature() {
    let other = SigningKey::from_bytes(&[9u8; 32]).verifying_key().to_bytes();
    let err = verify_with(&vector_key("valid"), |_| Some(other)).unwrap_err();
    assert_eq!(err, LicenseError::BadSignature);
}

#[test]
fn a_flipped_signature_byte_is_bad_signature() {
    let key = vector_key("valid");
    let (payload, signature) = key.split_once('.').unwrap();
    let mut bytes = URL_SAFE_NO_PAD.decode(signature).unwrap();
    bytes[10] ^= 0x01;
    let changed = format!("{}.{}", payload, b64(&bytes));
    assert_eq!(
        verify_with(&changed, find_vector_key).unwrap_err(),
        LicenseError::BadSignature
    );
}

#[test]
fn shape_errors_are_malformed() {
    let valid = vector_key("valid");
    let (payload, signature) = valid.split_once('.').unwrap();
    let too_big_payload = b64(&vec![b'x'; MAX_PAYLOAD_LEN + 1]);
    let cases: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("no dot", "abcdef".to_string()),
        ("two dots", format!("{}.{}.{}", payload, signature, signature)),
        ("empty payload", format!(".{}", signature)),
        ("empty signature", format!("{}.", payload)),
        ("padding", format!("{}.{}=", payload, signature)),
        ("plus", format!("+{}.{}", &payload[1..], signature)),
        ("slash", format!("/{}.{}", &payload[1..], signature)),
        ("leading space", format!(" {}", valid)),
        ("newline inside", format!("{}\n.{}", payload, signature)),
        ("non ascii", format!("é{}.{}", payload, signature)),
        ("short signature", format!("{}.{}", payload, b64(&[0u8; 63]))),
        ("long signature", format!("{}.{}", payload, b64(&[0u8; 65]))),
        ("payload too large", format!("{}.{}", too_big_payload, signature)),
        ("key too long", format!("{}.a", "a".repeat(MAX_KEY_LEN))),
    ];
    for (name, key) in cases {
        assert_eq!(parse(&key).err(), Some(LicenseError::Malformed), "case: {}", name);
    }
}

#[test]
fn payload_of_exactly_the_limit_is_accepted_by_parse() {
    let key = format!("{}.{}", b64(&vec![b'x'; MAX_PAYLOAD_LEN]), b64(&[0u8; 64]));
    assert!(key.len() <= MAX_KEY_LEN);
    assert!(parse(&key).is_ok());
}

#[test]
fn clean_key_removes_whitespace_so_a_wrapped_key_works() {
    let valid = vector_key("valid");
    let wrapped = valid
        .as_bytes()
        .chunks(50)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect::<Vec<_>>()
        .join("\r\n ");
    // parse is strict ...
    assert_eq!(parse(&wrapped).err(), Some(LicenseError::Malformed));
    // ... the paste path cleans first.
    assert_eq!(clean_key(&format!("  {}\n", wrapped)), valid);
    assert!(verify_with(&clean_key(&wrapped), find_vector_key).is_ok());
}

#[test]
fn bad_kid_is_malformed_and_found_before_any_lookup() {
    let cases: Vec<(&str, &str)> = vec![
        ("missing", r#"{"v":1}"#),
        ("number", r#"{"v":1,"kid":5}"#),
        ("null", r#"{"v":1,"kid":null}"#),
        ("empty", r#"{"v":1,"kid":""}"#),
        ("uppercase", r#"{"v":1,"kid":"LOC-1"}"#),
        ("space", r#"{"v":1,"kid":"loc 1"}"#),
        ("dot", r#"{"v":1,"kid":"loc.1"}"#),
        ("duplicate", r#"{"v":1,"kid":"loc-1","kid":"loc-1"}"#),
        ("array", r#"["loc-1"]"#),
        ("not json", "{kid: loc-1}"),
        ("bom", "\u{feff}{\"v\":1,\"kid\":\"loc-1\"}"),
    ];
    for (name, json) in cases {
        let key = sign_local(json.as_bytes());
        // The lookup must not even be reached.
        let err = verify_with(&key, |_| panic!("lookup reached for case {}", name)).unwrap_err();
        assert_eq!(err, LicenseError::Malformed, "case: {}", name);
    }
    let long = format!(r#"{{"v":1,"kid":"{}"}}"#, "a".repeat(33));
    assert_eq!(
        verify_with(&sign_local(long.as_bytes()), find_local_key).unwrap_err(),
        LicenseError::Malformed
    );
}

#[test]
fn kid_of_32_characters_is_well_formed_but_unknown() {
    let json = format!(r#"{{"v":1,"kid":"{}"}}"#, "a".repeat(32));
    assert_eq!(
        verify_with(&sign_local(json.as_bytes()), find_local_key).unwrap_err(),
        LicenseError::UnknownKid
    );
}

#[test]
fn version_1_with_unknown_fields_and_spaces_is_accepted() {
    // The signature covers the bytes as they are; nobody re-serializes the JSON.
    let json = r#"{ "v": 1, "kid": "loc-1", "extra": [1, 2, 3], "future": {"a": true} }"#;
    let ok = verify_with(&sign_local(json.as_bytes()), find_local_key).expect("accepted");
    assert_eq!(ok.payload(), json.as_bytes());
}

#[test]
fn other_versions_are_unsupported() {
    for json in [r#"{"v":2,"kid":"loc-1"}"#, r#"{"v":0,"kid":"loc-1"}"#, r#"{"v":99,"kid":"loc-1"}"#] {
        assert_eq!(
            verify_with(&sign_local(json.as_bytes()), find_local_key).unwrap_err(),
            LicenseError::UnsupportedVersion,
            "{}",
            json
        );
    }
}

#[test]
fn an_unreadable_version_is_malformed() {
    for json in [
        r#"{"kid":"loc-1"}"#,
        r#"{"v":"1","kid":"loc-1"}"#,
        r#"{"v":1.0,"kid":"loc-1"}"#,
        r#"{"v":-1,"kid":"loc-1"}"#,
        r#"{"v":null,"kid":"loc-1"}"#,
        r#"{"v":1,"v":1,"kid":"loc-1"}"#,
    ] {
        assert_eq!(
            verify_with(&sign_local(json.as_bytes()), find_local_key).unwrap_err(),
            LicenseError::Malformed,
            "{}",
            json
        );
    }
}

#[test]
fn the_signature_is_checked_before_the_version_is_believed() {
    // v=2 is unsupported, but signed by someone we do not trust: the answer is bad_signature,
    // so an attacker learns nothing from the payload.
    let other = SigningKey::from_bytes(&[9u8; 32]);
    let payload = br#"{"v":2,"kid":"loc-1"}"#;
    let key = format!("{}.{}", b64(payload), b64(&other.sign(payload).to_bytes()));
    assert_eq!(
        verify_with(&key, find_local_key).unwrap_err(),
        LicenseError::BadSignature
    );
}

#[test]
fn error_codes_match_the_spec() {
    let all = [
        (LicenseError::Malformed, "malformed"),
        (LicenseError::UnknownKid, "unknown_kid"),
        (LicenseError::UnsupportedVersion, "unsupported_version"),
        (LicenseError::BadSignature, "bad_signature"),
        (LicenseError::InvalidField, "invalid_field"),
        (LicenseError::WrongMachine, "wrong_machine"),
        (LicenseError::Expired, "expired"),
        (LicenseError::ClockRolledBack, "clock_rolled_back"),
    ];
    for (error, code) in all {
        assert_eq!(error.code(), code);
        assert_eq!(error.to_string(), format!("license error: {}", code));
    }
}
