//! The payload fields (spec section 3, verification step 5) and the machine check (step 6, P4-08).
//!
//! Only call `parse_payload` with the bytes of a `VerifiedKey`: before the signature has passed, the payload
//! is untrusted and nothing but `kid` may be read from it (`license::read_kid`).
//!
//! Rules (docs/LICENSE_FORMAT.md section 3): required `v` (integer 1), `kid`, `id` (lowercase hyphenated UUID),
//! `machine` (canonical: groups of `A-Z 0-9` joined by single `-`, 8 to 128 characters), `customer` (1 to 200
//! characters after trimming, no control characters), `issued` (`YYYY-MM-DDTHH:MM:SSZ`); optional `expires`
//! (same format, later than `issued`; `null` is refused, a perpetual key has no `expires`) and `features`
//! (array of strings, ignored by version 1). A wrong type, a missing field, a malformed value or a DUPLICATE
//! field name (at the top level, even for unknown fields) is `invalid_field`. Unknown fields are ignored.

use std::collections::HashSet;
use std::fmt;

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use serde::de::{Deserializer, MapAccess, Visitor};
use serde::Deserialize;
use serde_json::Value;

use super::{valid_kid, LicenseError, FORMAT_VERSION};

pub const MAX_CUSTOMER_CHARS: usize = 200;
const MACHINE_MIN: usize = 8;
const MACHINE_MAX: usize = 128;

/// A payload whose fields all passed step 5. It says nothing about trust unless it came from a verified key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    pub kid: String,
    /// The license id (UUID), also what the online status check asks about.
    pub id: String,
    /// Canonical machine code of the one device this key is for.
    pub machine: String,
    /// Customer / restaurant name, trimmed.
    pub customer: String,
    pub issued: DateTime<Utc>,
    /// `None` = perpetual.
    pub expires: Option<DateTime<Utc>>,
    pub features: Vec<String>,
}

/// Every top-level field in order, duplicates included (a plain struct or `Value` would hide them).
struct Fields(Vec<(String, Value)>);

struct FieldsVisitor;

impl<'de> Visitor<'de> for FieldsVisitor {
    type Value = Fields;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
        let mut fields = Vec::new();
        while let Some((key, value)) = map.next_entry::<String, Value>()? {
            fields.push((key, value));
        }
        Ok(Fields(fields))
    }
}

impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(FieldsVisitor)
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ`, exactly: 20 characters, zero-padded, UTC, whole seconds, mandatory `Z`.
pub fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    let b = text.as_bytes();
    if b.len() != 20 {
        return None;
    }
    let shape_ok = b.iter().enumerate().all(|(i, c)| match i {
        4 | 7 => *c == b'-',
        10 => *c == b'T',
        13 | 16 => *c == b':',
        19 => *c == b'Z',
        _ => c.is_ascii_digit(),
    });
    if !shape_ok {
        return None;
    }
    let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%SZ").ok()?;
    Some(Utc.from_utc_datetime(&naive))
}

/// The canonical machine code as the SPEC allows it inside a key (looser than what this app produces:
/// P4-06/P4-07 decide which values exist): `A-Z 0-9` groups joined by single `-`, 8 to 128 characters.
fn valid_machine_field(machine: &str) -> bool {
    (MACHINE_MIN..=MACHINE_MAX).contains(&machine.len())
        && machine.split('-').all(|group| {
            !group.is_empty() && group.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        })
}

fn valid_license_id(id: &str) -> bool {
    id.len() == 36 && id == id.to_ascii_lowercase() && uuid::Uuid::parse_str(id).is_ok()
}

/// Step 5. Returns `InvalidField` for anything the spec calls an invalid payload.
pub fn parse_payload(payload: &[u8]) -> Result<Payload, LicenseError> {
    let bad = LicenseError::InvalidField;
    if payload.first() != Some(&b'{') {
        return Err(bad);
    }
    let Fields(fields) = serde_json::from_slice(payload).map_err(|_| bad)?;

    let mut seen = HashSet::new();
    for (name, _) in &fields {
        if !seen.insert(name.as_str()) {
            return Err(bad);
        }
    }
    let get = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| v);
    let text = |name: &str| -> Result<String, LicenseError> {
        match get(name) {
            Some(Value::String(s)) => Ok(s.clone()),
            _ => Err(bad),
        }
    };

    match get("v") {
        Some(Value::Number(n)) if n.as_u64() == Some(FORMAT_VERSION) => {}
        _ => return Err(bad),
    }

    let kid = text("kid")?;
    if !valid_kid(&kid) {
        return Err(bad);
    }
    let id = text("id")?;
    if !valid_license_id(&id) {
        return Err(bad);
    }
    let machine = text("machine")?;
    if !valid_machine_field(&machine) {
        return Err(bad);
    }
    let customer_raw = text("customer")?;
    let customer = customer_raw.trim().to_string();
    let customer_chars = customer.chars().count();
    if customer_chars == 0
        || customer_chars > MAX_CUSTOMER_CHARS
        || customer_raw.chars().any(|c| c.is_control())
    {
        return Err(bad);
    }
    let issued = parse_time(&text("issued")?).ok_or(bad)?;
    let expires = match get("expires") {
        None => None,
        Some(Value::String(s)) => {
            let at = parse_time(s).ok_or(bad)?;
            if at <= issued {
                return Err(bad);
            }
            Some(at)
        }
        Some(_) => return Err(bad), // null, number, ...: "leave the field out"
    };
    let features = match get("features") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string).ok_or(bad))
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(bad),
    };

    Ok(Payload {
        kid,
        id,
        machine,
        customer,
        issued,
        expires,
        features,
    })
}

/// Step 6 (P4-08): the key's `machine` must equal THIS computer's canonical machine code, exactly. Never
/// "contains" and never case-folded here: `this_machine` is the canonical code from `machine::machine_code()`.
pub fn check_machine(payload: &Payload, this_machine: &str) -> Result<(), LicenseError> {
    if payload.machine == this_machine {
        Ok(())
    } else {
        Err(LicenseError::WrongMachine)
    }
}

/// Step 7 (P4-09): if the key has an `expires`, `now` must not be later than it. `expires` is the LAST moment the
/// key is valid, so `now == expires` is still fine and one second later is `expired`. No `expires` = perpetual.
/// No grace period here: the spec (section 4, step 7) has none, and a renewal is a new key.
pub fn check_expiry(payload: &Payload, now: DateTime<Utc>) -> Result<(), LicenseError> {
    match payload.expires {
        Some(expires) if now > expires => Err(LicenseError::Expired),
        _ => Ok(()),
    }
}
