//! Integer money.
//!
//! Amounts are stored and calculated as whole "minor units" (`Minor`, an
//! `i64`): with the default scale of 100, 19.99 is stored as 1999. Floats
//! are used only at the edges (reading what the user typed, showing a
//! number); all adding, multiplying and comparing happens on integers, so
//! `0.1 + 0.2` can never turn into `0.30000000000000004` in a total.

/// An amount in minor units (e.g. cents / santim).
pub type Minor = i64;

/// Minor units per major unit. Stored in settings as `currency_scale`
/// (see P1-04); 100 means two decimal places.
pub const DEFAULT_SCALE: i64 = 100;

/// Largest scaled magnitude a `f64` can hold exactly (2^53). Anything
/// bigger is rejected rather than silently rounded.
const MAX_EXACT: f64 = 9_007_199_254_740_992.0;

/// Nudge applied before rounding so decimals that are "really" a half,
/// like 1.005 (stored by the float as 1.00499999999999989...), round the
/// way a person expects (to 101) instead of down. Far smaller than one
/// minor unit, so it can't change any value that isn't a float artifact.
const HALF_NUDGE: f64 = 1e-9;

/// Converts a decimal amount to minor units using `scale`, rounding half
/// away from zero. Returns `None` for NaN, infinity, a non-positive scale
/// or a value too large to represent exactly.
pub fn checked_to_minor_with_scale(amount: f64, scale: i64) -> Option<Minor> {
    if !amount.is_finite() || scale <= 0 {
        return None;
    }
    let scaled = amount * scale as f64;
    let nudged = scaled + HALF_NUDGE.copysign(scaled);
    let rounded = nudged.round();
    if rounded.abs() >= MAX_EXACT {
        return None;
    }
    Some(rounded as Minor)
}

/// `checked_to_minor_with_scale` at the default scale (100).
pub fn checked_to_minor(amount: f64) -> Option<Minor> {
    checked_to_minor_with_scale(amount, DEFAULT_SCALE)
}

/// Converts a decimal amount to minor units at the default scale (100).
/// Invalid input (NaN, infinity, absurdly large) becomes 0; use
/// `checked_to_minor` where bad input should be reported instead.
pub fn to_minor(amount: f64) -> Minor {
    checked_to_minor(amount).unwrap_or(0)
}

/// Converts minor units back to a decimal amount using `scale`.
pub fn from_minor_with_scale(minor: Minor, scale: i64) -> f64 {
    minor as f64 / scale as f64
}

/// Converts minor units back to a decimal amount at the default scale.
pub fn from_minor(minor: Minor) -> f64 {
    from_minor_with_scale(minor, DEFAULT_SCALE)
}

/// Number of decimal places a scale shows: 1 -> 0, 10 -> 1, 100 -> 2, 1000 -> 3.
pub fn scale_decimals(scale: i64) -> usize {
    let (mut s, mut d) = (scale, 0);
    while s > 1 && s % 10 == 0 {
        s /= 10;
        d += 1;
    }
    d
}

/// Excel number format for a scale, e.g. `#,##0.00` for 100.
pub fn excel_format(scale: i64) -> String {
    match scale_decimals(scale) {
        0 => "#,##0".to_string(),
        d => format!("#,##0.{}", "0".repeat(d)),
    }
}

/// Reads `settings.currency_scale`; 100 when there is no settings row yet.
pub fn currency_scale(conn: &rusqlite::Connection) -> crate::errors::AppResult<i64> {
    use rusqlite::OptionalExtension;
    let scale: Option<i64> = conn
        .query_row("SELECT currency_scale FROM settings WHERE id = 1", [], |r| r.get(0))
        .optional()?;
    Ok(scale.filter(|s| *s > 0).unwrap_or(DEFAULT_SCALE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_decimals_and_excel_format() {
        assert_eq!((scale_decimals(1), scale_decimals(10), scale_decimals(100), scale_decimals(1000)), (0, 1, 2, 3));
        assert_eq!(excel_format(1), "#,##0");
        assert_eq!(excel_format(100), "#,##0.00");
        assert_eq!(excel_format(1000), "#,##0.000");
    }

    #[test]
    fn float_sum_artifact_rounds_cleanly() {
        // 0.1 + 0.2 == 0.30000000000000004 as f64
        assert_eq!(to_minor(0.1 + 0.2), 30);
        assert_eq!(to_minor(0.1) + to_minor(0.2), 30);
    }

    #[test]
    fn typical_prices() {
        assert_eq!(to_minor(0.0), 0);
        assert_eq!(to_minor(19.99), 1999);
        assert_eq!(to_minor(100.0), 10_000);
        assert_eq!(to_minor(0.01), 1);
        assert_eq!(to_minor(33.33), 3333);
    }

    #[test]
    fn halves_round_away_from_zero() {
        assert_eq!(to_minor(1.005), 101);
        assert_eq!(to_minor(2.675), 268);
        assert_eq!(to_minor(0.005), 1);
        assert_eq!(to_minor(-0.005), -1);
        assert_eq!(to_minor(1.004), 100);
    }

    #[test]
    fn negative_amounts() {
        assert_eq!(to_minor(-19.99), -1999);
        assert_eq!(to_minor(-0.0), 0);
    }

    #[test]
    fn large_values() {
        assert_eq!(to_minor(1_000_000_000.00), 100_000_000_000);
        assert_eq!(to_minor(123_456_789.12), 12_345_678_912);
        assert_eq!(from_minor(12_345_678_912), 123_456_789.12);
    }

    #[test]
    fn invalid_or_too_large_input() {
        assert_eq!(checked_to_minor(f64::NAN), None);
        assert_eq!(checked_to_minor(f64::INFINITY), None);
        assert_eq!(checked_to_minor(f64::NEG_INFINITY), None);
        assert_eq!(checked_to_minor(1e18), None);
        assert_eq!(checked_to_minor_with_scale(1.0, 0), None);
        assert_eq!(to_minor(f64::NAN), 0);
    }

    #[test]
    fn from_minor_values() {
        assert_eq!(from_minor(0), 0.0);
        assert_eq!(from_minor(1999), 19.99);
        assert_eq!(from_minor(-1999), -19.99);
        assert_eq!(from_minor(5), 0.05);
    }

    #[test]
    fn round_trip_two_decimal_amounts() {
        for minor in [0i64, 1, 5, 99, 100, 101, 1999, 123_456, 99_999_999] {
            assert_eq!(to_minor(from_minor(minor)), minor);
            assert_eq!(to_minor(from_minor(-minor)), -minor);
        }
    }

    #[test]
    fn other_scales() {
        assert_eq!(checked_to_minor_with_scale(1.5, 1), Some(2));
        assert_eq!(checked_to_minor_with_scale(1.234, 1000), Some(1234));
        assert_eq!(from_minor_with_scale(1234, 1000), 1.234);
    }

    #[test]
    fn integer_sums_are_exact() {
        // 10 x 0.10 summed as floats is 0.9999999999999999, as minor units it is exactly 1.00.
        let total: Minor = (0..10).map(|_| to_minor(0.10)).sum();
        assert_eq!(total, 100);
    }
}
