//! Conversions between the integer and float types that sizes, counts and times pass through.
//!
//! Float conversions are for numbers shown to people (ratios, percentages, rates). Keeping the
//! `as` casts here, each with its reason, lets the rest of the code use plain function calls.

/// `n` as `f64`. Exact up to 2^53 (8 PiB as a byte count); beyond that the nearest float, which
/// is fine for display and ratios.
#[expect(clippy::cast_precision_loss, reason = "display and ratios; exact up to 2^53")]
pub const fn u64_to_f64(n: u64) -> f64 {
    n as f64
}

/// `n` as `f64`; see [`u64_to_f64`].
#[expect(clippy::cast_precision_loss, reason = "display and ratios; exact up to 2^53")]
pub const fn usize_to_f64(n: usize) -> f64 {
    n as f64
}

/// `n` as `f64`; see [`u64_to_f64`].
#[expect(clippy::cast_precision_loss, reason = "display and ratios; exact up to 2^53")]
pub const fn i64_to_f64(n: i64) -> f64 {
    n as f64
}

/// `n` as `f32`, for animation and layout fractions. Exact up to 2^24.
#[expect(clippy::cast_precision_loss, reason = "small counts and frame numbers; exact up to 2^24")]
pub const fn usize_to_f32(n: usize) -> f32 {
    n as f32
}

/// `n` as `f32`; see [`usize_to_f32`].
#[expect(clippy::cast_precision_loss, reason = "small counts and frame numbers; exact up to 2^24")]
pub const fn i32_to_f32(n: i32) -> f32 {
    n as f32
}

/// `x` rounded toward zero and clamped to `0..=u64::MAX` (NaN is 0): what `as` does.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "float-to-int `as` saturates, which is the wanted behaviour"
)]
pub const fn f64_to_u64(x: f64) -> u64 {
    x as u64
}

/// `x` rounded toward zero and clamped to the `i64` range (NaN is 0): what `as` does.
#[expect(
    clippy::cast_possible_truncation,
    reason = "float-to-int `as` saturates, which is the wanted behaviour"
)]
pub const fn f64_to_i64(x: f64) -> i64 {
    x as i64
}

/// `x` rounded toward zero and clamped to `0..=usize::MAX` (NaN is 0): what `as` does.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "float-to-int `as` saturates, which is the wanted behaviour"
)]
pub const fn f64_to_usize(x: f64) -> usize {
    x as usize
}

/// A count or size from SQLite (always `i64`) or a signed API: negative values become 0.
pub fn nonneg_u64(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

/// A size, count or time for SQLite (always `i64`): values past `i64::MAX` (8 EiB, or the year
/// 292 billion) are clamped.
pub fn u64_to_i64(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Milliseconds of a `Duration` as `u64` (clamped; 584 million years).
pub fn millis(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions_match_as() {
        assert_eq!(f64_to_u64(-1.5), 0);
        assert_eq!(f64_to_u64(f64::NAN), 0);
        assert_eq!(f64_to_u64(1e30), u64::MAX);
        assert_eq!(f64_to_u64(2.9), 2);
        assert_eq!(f64_to_i64(-2.9), -2);
        assert_eq!(nonneg_u64(-5), 0);
        assert_eq!(u64_to_i64(u64::MAX), i64::MAX);
        assert!((u64_to_f64(3) - 3.0).abs() < f64::EPSILON);
    }
}
