//! The machine code (P4-06): what the customer sends to get an activation key, and what the key is bound to.
//!
//! `machine_code()` = SHA-256 of an app salt and the operating system's machine id, cut to 80 bits and written
//! as 16 characters of a 32-symbol alphabet without look-alikes (no `0 1 I O`), in 4 groups of 4:
//! `7K2M-9QXD-4TPA-H3WZ`. The raw machine id is never shown, stored or sent. The salt is NOT a secret (it is in
//! the binary); it only makes the code specific to NATRA, so the same computer gives unrelated codes in other
//! software. Format rules for typed input are P4-07; how the code is compared with a key is P4-08.

use sha2::{Digest, Sha256};

/// 32 symbols: digits 2-9 and letters A-Z without `I` and `O` (no `0`/`O`, `1`/`I` mix-ups when read aloud).
pub(crate) const ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const SALT: &[u8] = b"NATRA-machine-code-v1";
/// 10 bytes of the hash = 80 bits = exactly 16 symbols of 5 bits.
const HASH_BYTES: usize = 10;
pub(crate) const CODE_SYMBOLS: usize = 16;
pub(crate) const GROUP_LEN: usize = 4;

/// The machine code derived from a machine id. Pure (no OS access) so it can be tested with fixed ids.
/// The id is trimmed and lowercased first, so a cosmetic difference in how the OS prints it changes nothing.
pub fn machine_code_from_id(machine_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SALT);
    hasher.update([0u8]);
    hasher.update(machine_id.trim().to_lowercase().as_bytes());
    let digest = hasher.finalize();
    encode(&digest[..HASH_BYTES])
}

fn encode(bytes: &[u8]) -> String {
    debug_assert_eq!(bytes.len() * 8, CODE_SYMBOLS * 5);
    let mut out = String::with_capacity(CODE_SYMBOLS + CODE_SYMBOLS / GROUP_LEN - 1);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut symbols = 0usize;
    for &byte in bytes {
        acc = (acc << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((acc >> bits) & 31) as usize] as char);
            symbols += 1;
            if symbols % GROUP_LEN == 0 && symbols < CODE_SYMBOLS {
                out.push('-');
            }
        }
        acc &= (1u32 << bits) - 1;
    }
    out
}

/// This computer's machine code. Fails (instead of inventing a code) when the OS gives no machine id.
pub fn machine_code() -> Result<String, String> {
    let id = machine_uid::get().map_err(|e| format!("could not read the machine id: {}", e))?;
    if id.trim().is_empty() {
        return Err("the operating system returned an empty machine id".to_string());
    }
    Ok(machine_code_from_id(&id))
}

/// Strict check of the canonical form the app produces: 4 groups of 4 symbols of `ALPHABET`, joined by single
/// `-`, nothing else (19 characters). The request form and the website use this exact rule.
pub fn is_valid_machine_code(code: &str) -> bool {
    let bytes = code.as_bytes();
    let total = CODE_SYMBOLS + CODE_SYMBOLS / GROUP_LEN - 1;
    if bytes.len() != total {
        return false;
    }
    bytes.iter().enumerate().all(|(i, b)| {
        if (i + 1) % (GROUP_LEN + 1) == 0 {
            *b == b'-'
        } else {
            ALPHABET.contains(b)
        }
    })
}

/// What a person typed or pasted, turned into the canonical code, or `None` if it is not a machine code.
/// Trims, uppercases, and treats spaces and `-` between groups as the same (docs/LICENSE_FORMAT.md section 5),
/// so `7k2m 9qxd 4tpa h3wz` and `7K2M9QXD4TPAH3WZ` both give `7K2M-9QXD-4TPA-H3WZ`. Anything else (wrong
/// length, a symbol outside the alphabet such as `0`, `O`, `1`, `I`, any other character) is refused; it never
/// guesses a correction.
pub fn normalize_machine_code(input: &str) -> Option<String> {
    let symbols: Vec<u8> = input
        .trim()
        .to_uppercase()
        .bytes()
        .filter(|b| *b != b' ' && *b != b'-')
        .collect();
    if symbols.len() != CODE_SYMBOLS || !symbols.iter().all(|b| ALPHABET.contains(b)) {
        return None;
    }
    let mut out = String::with_capacity(CODE_SYMBOLS + CODE_SYMBOLS / GROUP_LEN - 1);
    for (i, b) in symbols.iter().enumerate() {
        if i > 0 && i % GROUP_LEN == 0 {
            out.push('-');
        }
        out.push(*b as char);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_answers_never_change() {
        // These pin the algorithm (salt, hash, cut, alphabet, grouping): a change would silently
        // unbind every key already issued. Values computed independently (Python hashlib).
        assert_eq!(machine_code_from_id("abc"), "VGGN-B3BC-FYQ5-SUE3");
        assert_eq!(machine_code_from_id("machine-1"), "STAB-VJPR-MJJJ-LP52");
        assert_eq!(machine_code_from_id("machine-2"), "2EEN-AAUD-LV8W-NAQT");
        assert_eq!(
            machine_code_from_id("0192f3a4-7b1c-7d2e-9a3b-5c6d7e8f9a0b"),
            "8SBK-VWMT-8JYH-V3BL"
        );
    }

    #[test]
    fn same_id_same_code_different_id_different_code() {
        assert_eq!(machine_code_from_id("machine-1"), machine_code_from_id("machine-1"));
        assert_ne!(machine_code_from_id("machine-1"), machine_code_from_id("machine-2"));
    }

    #[test]
    fn cosmetic_differences_in_the_id_do_not_matter() {
        assert_eq!(machine_code_from_id("abc"), machine_code_from_id("  ABC \n"));
    }

    #[test]
    fn code_has_four_groups_of_four_from_the_alphabet() {
        for id in ["a", "b", "machine-1", "x".repeat(500).as_str()] {
            let code = machine_code_from_id(id);
            assert_eq!(code.len(), 19, "{}", code);
            let groups: Vec<&str> = code.split('-').collect();
            assert_eq!(groups.len(), 4);
            for g in groups {
                assert_eq!(g.len(), GROUP_LEN);
                assert!(g.bytes().all(|b| ALPHABET.contains(&b)), "{}", code);
            }
        }
    }

    #[test]
    fn alphabet_has_32_distinct_symbols_without_lookalikes() {
        let mut seen = std::collections::HashSet::new();
        for &b in ALPHABET.iter() {
            assert!(seen.insert(b));
            assert!(b.is_ascii_uppercase() || b.is_ascii_digit());
            assert!(!b"01IO".contains(&b));
        }
        assert_eq!(seen.len(), 32);
    }

    #[test]
    fn this_computers_code_is_stable_across_calls() {
        // A container without /etc/machine-id has no id: nothing to check there.
        let first = match machine_code() {
            Ok(code) => code,
            Err(e) => {
                eprintln!("skipped: {}", e);
                return;
            }
        };
        assert_eq!(first.len(), 19);
        for _ in 0..3 {
            assert_eq!(machine_code().unwrap(), first);
        }
    }

    #[test]
    fn produced_codes_are_valid() {
        for id in ["abc", "machine-1", "machine-2", ""] {
            let code = machine_code_from_id(id);
            assert!(is_valid_machine_code(&code), "{}", code);
            assert_eq!(normalize_machine_code(&code), Some(code));
        }
    }

    #[test]
    fn strict_check_accepts_only_the_canonical_form() {
        assert!(is_valid_machine_code("7K2M-9QXD-4TPA-H3WZ"));
        for bad in [
            "",
            "7K2M-9QXD-4TPA",
            "7K2M-9QXD-4TPA-H3WZ-AAAA",
            "7K2M9QXD4TPAH3WZ",
            "7K2M 9QXD 4TPA H3WZ",
            "7k2m-9qxd-4tpa-h3wz",
            "7K2M-9QXD-4TPA-H3W",
            "7K2M-9QXD-4TPA-H3WZZ",
            "7K2M-9QXD-4TPA-H3W0",
            "7K2M-9QXD-4TPA-H3WO",
            "7K2M-9QXD-4TPA-H3W1",
            "7K2M-9QXD-4TPA-H3WI",
            "7K2M-9QXD-4TPA-H3W\u{e9}",
            " 7K2M-9QXD-4TPA-H3WZ",
            "7K2M-9QXD-4TPA-H3WZ\n",
            "7K2M_9QXD_4TPA_H3WZ",
        ] {
            assert!(!is_valid_machine_code(bad), "should be refused: {:?}", bad);
        }
    }

    #[test]
    fn typed_input_is_normalized_to_the_canonical_code() {
        let canonical = Some("7K2M-9QXD-4TPA-H3WZ".to_string());
        for typed in [
            "7K2M-9QXD-4TPA-H3WZ",
            "7k2m-9qxd-4tpa-h3wz",
            "  7K2M-9QXD-4TPA-H3WZ\n",
            "7K2M 9QXD 4TPA H3WZ",
            "7k2m 9qxd-4tpa h3wz",
            "7K2M9QXD4TPAH3WZ",
        ] {
            assert_eq!(normalize_machine_code(typed), canonical, "{:?}", typed);
        }
    }

    #[test]
    fn typed_input_that_is_not_a_machine_code_is_refused() {
        for typed in [
            "",
            "   ",
            "7K2M-9QXD-4TPA",
            "7K2M-9QXD-4TPA-H3WZ-AAAA",
            "7K2M-9QXD-4TPA-H3W0",
            "7K2M-9QXD-4TPA-H3WO",
            "7K2M-9QXD-4TPA-H3W1",
            "7K2M-9QXD-4TPA-H3WI",
            "7K2M-9QXD-4TPA-H3W\u{e9}",
            "7K2M.9QXD.4TPA.H3WZ",
            "7K2M\t9QXD\t4TPA\tH3WZ",
            "'; DROP TABLE licenses; --",
        ] {
            assert_eq!(normalize_machine_code(typed), None, "{:?}", typed);
        }
    }

    #[test]
    fn the_shared_vector_machine_code_is_valid() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/license_vectors.json")).unwrap();
        let machine = v["machine"].as_str().unwrap();
        assert!(is_valid_machine_code(machine));
    }
}
