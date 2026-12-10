//! P4-08 tests: step 5 (fields) and step 6 (machine), plus the whole chain on the shared vectors.

use chrono::TimeZone;
use serde_json::{json, Value};

use super::keys::{verify_for_machine, verify_for_machine_at};
use super::payload::*;
use super::LicenseError;
use super::LicenseError::{InvalidField, WrongMachine};

const VECTORS: &str = include_str!("../../../tests/license_vectors.json");
const MACHINE: &str = "7K2M-9QXD-4TPA-H3WZ";

fn base() -> Value {
    json!({
        "v": 1,
        "kid": "test-1",
        "id": "0192f3a4-7b1c-7d2e-9a3b-5c6d7e8f9a0b",
        "machine": MACHINE,
        "customer": "Natra Grill",
        "issued": "2026-12-01T08:30:00Z",
        "expires": "2027-12-01T23:59:59Z"
    })
}

fn bytes(change: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut v = base();
    change(&mut v);
    serde_json::to_vec(&v).unwrap()
}

fn vector_key(name: &str) -> String {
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
fn a_good_payload_is_parsed() {
    let p = parse_payload(&bytes(|_| {})).unwrap();
    assert_eq!(p.kid, "test-1");
    assert_eq!(p.id, "0192f3a4-7b1c-7d2e-9a3b-5c6d7e8f9a0b");
    assert_eq!(p.machine, MACHINE);
    assert_eq!(p.customer, "Natra Grill");
    assert_eq!(p.issued, chrono::Utc.with_ymd_and_hms(2026, 12, 1, 8, 30, 0).unwrap());
    assert_eq!(p.expires, Some(chrono::Utc.with_ymd_and_hms(2027, 12, 1, 23, 59, 59).unwrap()));
    assert!(p.features.is_empty());
}

#[test]
fn no_expires_means_perpetual() {
    let p = parse_payload(&bytes(|v| {
        v.as_object_mut().unwrap().remove("expires");
    }))
    .unwrap();
    assert_eq!(p.expires, None);
}

#[test]
fn features_are_read_and_unknown_fields_ignored() {
    let p = parse_payload(&bytes(|v| {
        v["features"] = json!(["a", "b"]);
        v["future"] = json!({"x": [1, 2]});
        v["note"] = json!("hello");
    }))
    .unwrap();
    assert_eq!(p.features, vec!["a".to_string(), "b".to_string()]);
}

#[test]
fn customer_is_trimmed_and_limited() {
    let p = parse_payload(&bytes(|v| v["customer"] = json!("  Natra Grill \u{a0}"))).unwrap();
    assert_eq!(p.customer, "Natra Grill");
    assert!(parse_payload(&bytes(|v| v["customer"] = json!("é".repeat(200)))).is_ok());
    for bad in [json!(""), json!("   "), json!("x".repeat(201)), json!("a\nb"), json!("a\u{0}b"), json!(5), json!(null)] {
        let b = bytes(|v| v["customer"] = bad.clone());
        assert_eq!(parse_payload(&b), Err(InvalidField), "{}", bad);
    }
}

#[test]
fn missing_required_fields_are_invalid() {
    for name in ["v", "kid", "id", "machine", "customer", "issued"] {
        let b = bytes(|v| {
            v.as_object_mut().unwrap().remove(name);
        });
        assert_eq!(parse_payload(&b), Err(InvalidField), "missing {}", name);
    }
}

#[test]
fn wrong_types_are_invalid() {
    for (name, bad) in [
        ("v", json!("1")),
        ("v", json!(1.5)),
        ("v", json!(2)),
        ("kid", json!(1)),
        ("kid", json!("BAD KID")),
        ("id", json!(1)),
        ("machine", json!(["x"])),
        ("issued", json!(20261201)),
        ("expires", json!(null)),
        ("expires", json!(5)),
        ("features", json!("a")),
        ("features", json!(["a", 1])),
        ("features", json!(null)),
    ] {
        let b = bytes(|v| v[name] = bad.clone());
        assert_eq!(parse_payload(&b), Err(InvalidField), "{} = {}", name, bad);
    }
}

#[test]
fn license_ids_must_be_lowercase_hyphenated_uuids() {
    for bad in [
        "0192F3A4-7B1C-7D2E-9A3B-5C6D7E8F9A0B",
        "0192f3a47b1c7d2e9a3b5c6d7e8f9a0b",
        "{0192f3a4-7b1c-7d2e-9a3b-5c6d7e8f9a0b}",
        "0192f3a4-7b1c-7d2e-9a3b-5c6d7e8f9a0",
        "not-a-uuid",
        "",
    ] {
        let b = bytes(|v| v["id"] = json!(bad));
        assert_eq!(parse_payload(&b), Err(InvalidField), "{}", bad);
    }
}

#[test]
fn machine_field_must_be_canonical() {
    assert!(parse_payload(&bytes(|v| v["machine"] = json!("ABCD-1234"))).is_ok()); // 9 chars
    assert!(parse_payload(&bytes(|v| v["machine"] = json!("ABCDEFGH"))).is_ok()); // 8 chars, no dash
    assert!(parse_payload(&bytes(|v| v["machine"] = json!("A".repeat(128)))).is_ok());
    let too_long = "A".repeat(129);
    for bad in ["", "ABCDEFG", "7k2m-9qxd-4tpa-h3wz", "-7K2M-9QXD", "7K2M-9QXD-", "7K2M--9QXD", "7K2M 9QXD", "7K2M_9QXD", too_long.as_str()] {
        let b = bytes(|v| v["machine"] = json!(bad));
        assert_eq!(parse_payload(&b), Err(InvalidField), "{}", bad);
    }
}

#[test]
fn times_must_have_the_exact_format() {
    for bad in [
        "2026-12-01 08:30:00Z",
        "2026-12-01T08:30:00",
        "2026-12-01T08:30:00+00:00",
        "2026-12-01T08:30:00.000Z",
        "2026-12-01t08:30:00Z",
        "2026-12-01T08:30:00z",
        "2026-1-1T08:30:00Z",
        "2026-13-01T08:30:00Z",
        "2026-12-32T08:30:00Z",
        "2026-12-01T24:30:00Z",
        "2026-12-01T08:60:00Z",
        "20261201T083000Z",
        "",
    ] {
        let b = bytes(|v| v["issued"] = json!(bad));
        assert_eq!(parse_payload(&b), Err(InvalidField), "issued {:?}", bad);
        let b = bytes(|v| v["expires"] = json!(bad));
        assert_eq!(parse_payload(&b), Err(InvalidField), "expires {:?}", bad);
    }
}

#[test]
fn expires_must_be_later_than_issued() {
    let same = bytes(|v| v["expires"] = v["issued"].clone());
    assert_eq!(parse_payload(&same), Err(InvalidField));
    let before = bytes(|v| v["expires"] = json!("2026-12-01T08:29:59Z"));
    assert_eq!(parse_payload(&before), Err(InvalidField));
    let one_second = bytes(|v| v["expires"] = json!("2026-12-01T08:30:01Z"));
    assert!(parse_payload(&one_second).is_ok());
}

#[test]
fn duplicate_field_names_are_invalid_even_for_unknown_fields() {
    let known = br#"{"v":1,"kid":"test-1","id":"0192f3a4-7b1c-7d2e-9a3b-5c6d7e8f9a0b","machine":"7K2M-9QXD-4TPA-H3WZ","machine":"AAAA-BBBB-CCCC-DDDD","customer":"x","issued":"2026-12-01T08:30:00Z"}"#;
    assert_eq!(parse_payload(known), Err(InvalidField));
    let unknown = br#"{"v":1,"kid":"test-1","id":"0192f3a4-7b1c-7d2e-9a3b-5c6d7e8f9a0b","machine":"7K2M-9QXD-4TPA-H3WZ","customer":"x","issued":"2026-12-01T08:30:00Z","x":1,"x":2}"#;
    assert_eq!(parse_payload(unknown), Err(InvalidField));
}

#[test]
fn non_objects_and_garbage_are_invalid() {
    for bad in [&b""[..], b"[]", b"[1]", b"null", b"\"x\"", b"{", b"{\"v\":1} trailing", b" {\"v\":1}"] {
        assert_eq!(parse_payload(bad), Err(InvalidField), "{:?}", String::from_utf8_lossy(bad));
    }
}

#[test]
fn machine_must_match_exactly() {
    let p = parse_payload(&bytes(|_| {})).unwrap();
    assert_eq!(check_machine(&p, MACHINE), Ok(()));
    for other in [
        "AAAA-BBBB-CCCC-DDDD",
        "7k2m-9qxd-4tpa-h3wz",
        "7K2M9QXD4TPAH3WZ",
        "7K2M-9QXD-4TPA-H3WZ ",
        "7K2M-9QXD-4TPA",
        "",
    ] {
        assert_eq!(check_machine(&p, other), Err(WrongMachine), "{:?}", other);
    }
}

#[test]
fn wrong_machine_is_refused_for_a_validly_signed_key() {
    let ok = verify_for_machine(&vector_key("valid"), MACHINE).expect("right machine");
    assert_eq!(ok.machine, MACHINE);
    assert_eq!(ok.customer, "Natra Grill");

    let err = verify_for_machine(&vector_key("valid"), "AAAA-BBBB-CCCC-DDDD").unwrap_err();
    assert_eq!(err, WrongMachine);
    assert_eq!(err.code(), "wrong_machine");
}

#[test]
fn the_signature_is_checked_before_the_machine() {
    // A tampered key for the wrong machine says bad_signature: nothing in the payload is believed first.
    let err = verify_for_machine(&vector_key("tampered"), "AAAA-BBBB-CCCC-DDDD").unwrap_err();
    assert_eq!(err, LicenseError::BadSignature);
}

#[test]
fn the_expired_vector_passes_steps_1_to_6_expiry_is_step_7() {
    assert!(verify_for_machine(&vector_key("expired"), MACHINE).is_ok());
}

fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, sec: u32) -> chrono::DateTime<chrono::Utc> {
    chrono::Utc.with_ymd_and_hms(y, mo, d, h, mi, sec).unwrap()
}

#[test]
fn expiry_is_inclusive_to_the_second() {
    let p = parse_payload(&bytes(|_| {})).unwrap(); // expires 2027-12-01T23:59:59Z
    assert_eq!(check_expiry(&p, at(2026, 12, 9, 9, 0, 0)), Ok(()));
    assert_eq!(check_expiry(&p, at(2027, 12, 1, 23, 59, 58)), Ok(()));
    assert_eq!(check_expiry(&p, at(2027, 12, 1, 23, 59, 59)), Ok(())); // the last valid moment
    assert_eq!(check_expiry(&p, at(2027, 12, 2, 0, 0, 0)), Err(LicenseError::Expired));
    assert_eq!(check_expiry(&p, at(2040, 1, 1, 0, 0, 0)), Err(LicenseError::Expired));
}

#[test]
fn a_perpetual_key_never_expires() {
    let p = parse_payload(&bytes(|v| {
        v.as_object_mut().unwrap().remove("expires");
    }))
    .unwrap();
    assert_eq!(check_expiry(&p, at(2999, 1, 1, 0, 0, 0)), Ok(()));
}

#[test]
fn the_expired_vector_is_refused_as_expired_at_the_vector_time() {
    let now = at(2026, 12, 9, 9, 0, 0); // "now" of tests/license_vectors.json
    let err = verify_for_machine_at(&vector_key("expired"), MACHINE, now).unwrap_err();
    assert_eq!(err, LicenseError::Expired);
    assert_eq!(err.code(), "expired");
    assert!(verify_for_machine_at(&vector_key("valid"), MACHINE, now).is_ok());
    // The same valid key is expired once the clock passes its expiry.
    assert_eq!(
        verify_for_machine_at(&vector_key("valid"), MACHINE, at(2027, 12, 2, 0, 0, 0)).unwrap_err(),
        LicenseError::Expired
    );
}

#[test]
fn expiry_comes_after_the_machine_check() {
    // Expired AND for another computer: the machine error wins (step 6 before step 7).
    let now = at(2026, 12, 9, 9, 0, 0);
    let err = verify_for_machine_at(&vector_key("expired"), "AAAA-BBBB-CCCC-DDDD", now).unwrap_err();
    assert_eq!(err, WrongMachine);
}

#[test]
fn every_shared_vector_gives_its_expected_result_for_steps_1_to_7() {
    let v: Value = serde_json::from_str(VECTORS).unwrap();
    let machine = v["machine"].as_str().unwrap();
    let now = parse_time(v["now"].as_str().unwrap()).unwrap();
    for item in v["vectors"].as_array().unwrap() {
        let got = match verify_for_machine_at(item["key"].as_str().unwrap(), machine, now) {
            Ok(_) => "valid",
            Err(e) => e.code(),
        };
        assert_eq!(got, item["expect"].as_str().unwrap(), "vector {}", item["name"]);
    }
}
