//! Row ids for synced tables.
//!
//! Every new row gets a UUIDv7 string. UUIDv7 puts a millisecond timestamp
//! in the high bits, so ids created later sort after ids created earlier
//! (as plain strings too), and two devices can create rows offline without
//! ever colliding.

use uuid::Uuid;

/// A new time-ordered id, e.g. `"018f4c2e-7b1a-7c3d-9a10-5e2f8b6d4c01"`
/// (lowercase, hyphenated, 36 characters).
pub fn new_id() -> String {
    Uuid::now_v7().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::thread::sleep;
    use std::time::Duration;

    #[test]
    fn ids_have_uuid_v7_shape() {
        let id = new_id();
        assert_eq!(id.len(), 36);
        let parsed = Uuid::parse_str(&id).expect("valid uuid");
        assert_eq!(parsed.get_version_num(), 7);
        assert_eq!(id, id.to_lowercase());
    }

    #[test]
    fn ids_are_unique() {
        let mut seen = HashSet::new();
        for _ in 0..10_000 {
            assert!(seen.insert(new_id()), "duplicate id generated");
        }
    }

    #[test]
    fn ids_sort_by_creation_time() {
        // Sleep between ids so each lands in a different millisecond; the
        // timestamp prefix then decides the order, with no reliance on
        // same-millisecond tie-breaking.
        let mut ids = Vec::new();
        for _ in 0..20 {
            ids.push(new_id());
            sleep(Duration::from_millis(2));
        }
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted);
    }
}
