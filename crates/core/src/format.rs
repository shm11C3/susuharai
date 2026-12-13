//! Number formatting and conversions shared by the CLI and the GUI.

/// Formats a byte count with binary units: `512 B`, `1.5 KiB`, `3.0 GiB`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = approx_f64(bytes);
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Formats a size change with its sign: `+1.5 KiB`, `-512 B`, `0 B`.
pub fn signed_size(delta: i128) -> String {
    let size = human_size(u64::try_from(delta.unsigned_abs()).unwrap_or(u64::MAX));
    match delta.signum() {
        1 => format!("+{size}"),
        -1 => format!("-{size}"),
        _ => size,
    }
}

/// Formats seconds since the Unix epoch as `2026-12-13 14:05 UTC`.
pub fn utc_datetime(unix_secs: u64) -> String {
    const SECS_PER_DAY: u64 = 86_400;
    let days = unix_secs / SECS_PER_DAY;
    let secs = unix_secs % SECS_PER_DAY;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        secs / 3600,
        secs % 3600 / 60
    )
}

/// Year, month and day of a day count since 1970-01-01, using Howard
/// Hinnant's `civil_from_days` algorithm for the proleptic Gregorian calendar.
const fn civil_from_days(days: u64) -> (u64, u64, u64) {
    const DAYS_PER_ERA: u64 = 146_097;
    let z = days + 719_468;
    let era = z / DAYS_PER_ERA;
    let doe = z - era * DAYS_PER_ERA;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

/// `part / whole` as a float, or `0.0` when `whole` is zero.
pub fn ratio(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        approx_f64(part) / approx_f64(whole)
    }
}

/// Converts a byte count to `f64` for layout and percentages.
#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "byte counts are only used for proportions; above 2^53 bytes \
              (8 PiB) the rounding is far below what a display can show"
)]
pub(crate) const fn approx_f64(n: u64) -> f64 {
    n as f64
}

#[cfg(test)]
mod tests {
    use super::{human_size, ratio, signed_size, utc_datetime};

    #[test]
    fn utc_datetime_formats_unix_seconds() {
        assert_eq!(utc_datetime(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc_datetime(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!(utc_datetime(1_797_000_000), "2026-12-11 14:40 UTC");
    }

    #[test]
    fn signed_size_shows_the_direction() {
        assert_eq!(signed_size(1536), "+1.5 KiB");
        assert_eq!(signed_size(-512), "-512 B");
        assert_eq!(signed_size(0), "0 B");
    }

    #[test]
    fn human_size_uses_binary_units() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }

    #[test]
    fn ratio_of_zero_whole_is_zero() {
        assert!((ratio(1, 4) - 0.25).abs() < f64::EPSILON);
        assert!(ratio(5, 0).abs() < f64::EPSILON);
    }
}
