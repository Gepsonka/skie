//! Formatting numbers and times for display.

const SIZE_UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const MONTH: u64 = 30 * DAY;
const YEAR: u64 = 365 * DAY;

/// A byte count in decimal units, one decimal place, truncated: `1.2 GB`, `512 B`.
///
/// Decimal (powers of 1000) matches what `podman images` prints. Negative sizes, which Podman
/// reports for unknown, show as `0 B`.
#[must_use]
pub fn format_size(bytes: i64) -> String {
    let mut value = u64::try_from(bytes).unwrap_or(0);
    let mut tenths = 0_u64;
    let mut unit = 0_usize;
    while value >= 1000 && unit < SIZE_UNITS.len().saturating_sub(1) {
        tenths = (value % 1000) / 100;
        value /= 1000;
        unit = unit.saturating_add(1);
    }
    let name = SIZE_UNITS.get(unit).copied().unwrap_or("B");
    if unit == 0 {
        format!("{value} {name}")
    } else {
        format!("{value}.{tenths} {name}")
    }
}

/// `1 layer`, `3 layers`.
#[must_use]
pub fn count(number: usize, noun: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {noun}{plural}")
}

/// A share as a bar of `width` characters: `████░░░░`.
#[must_use]
pub fn bar(fraction: f64, width: usize) -> String {
    let full = (0..width)
        .filter(|cell| {
            let middle = f64::from(u32::try_from(*cell).unwrap_or(u32::MAX)) + 0.5;
            middle / f64::from(u32::try_from(width).unwrap_or(1).max(1)) <= fraction
        })
        .count();
    format!(
        "{}{}",
        "█".repeat(full),
        "░".repeat(width.saturating_sub(full))
    )
}

/// The last `width` values as a line of bars, the highest one full height. `top` is the least
/// that counts as full height, so that noise near zero stays low.
#[must_use]
pub fn sparkline(values: &[f64], width: usize, top: f64) -> String {
    const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let from = values.len().saturating_sub(width);
    let shown = values.get(from..).unwrap_or_default();
    let highest = shown.iter().copied().fold(top, f64::max);
    shown
        .iter()
        .map(|value| {
            let level = LEVELS
                .iter()
                .enumerate()
                .take_while(|(index, _)| {
                    let step = f64::from(u32::try_from(*index).unwrap_or(0));
                    highest > 0.0 && value / highest * 8.0 >= step
                })
                .last();
            level.map_or('▁', |(_, bar)| *bar)
        })
        .collect()
}

/// How long ago `created` was at `now` (both unix seconds): `3 hours ago`, `2 years ago`.
#[must_use]
pub fn format_age(created: i64, now: i64) -> String {
    let seconds = u64::try_from(now.saturating_sub(created)).unwrap_or(0);
    let (count, unit) = if seconds < MINUTE {
        return "just now".to_owned();
    } else if seconds < HOUR {
        (seconds / MINUTE, "minute")
    } else if seconds < DAY {
        (seconds / HOUR, "hour")
    } else if seconds < MONTH {
        (seconds / DAY, "day")
    } else if seconds < YEAR {
        (seconds / MONTH, "month")
    } else {
        (seconds / YEAR, "year")
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

#[cfg(test)]
mod tests {
    use super::{bar, count, format_age, format_size, sparkline};

    #[test]
    fn sizes_use_decimal_units_with_one_truncated_decimal() {
        assert_eq!(format_size(0), "0 B", "zero");
        assert_eq!(format_size(999), "999 B", "bytes");
        assert_eq!(format_size(1000), "1.0 kB", "kilo boundary");
        assert_eq!(format_size(1_536_000), "1.5 MB", "mega");
        assert_eq!(
            format_size(2_999_999_999),
            "2.9 GB",
            "truncated, not rounded"
        );
        assert_eq!(format_size(1_200_000_000_000), "1.2 TB", "tera");
        assert_eq!(
            format_size(i64::MAX),
            "9223372.0 TB",
            "huge sizes stay in the top unit"
        );
        assert_eq!(format_size(-1), "0 B", "unknown sizes");
    }

    #[test]
    fn ages_pick_a_unit_and_pluralise() {
        let now = 10_000_000_000;
        let ago = |seconds: i64| format_age(now - seconds, now);
        assert_eq!(ago(5), "just now", "seconds");
        assert_eq!(ago(60), "1 minute ago", "singular");
        assert_eq!(ago(59 * 60), "59 minutes ago", "plural");
        assert_eq!(ago(3 * 3600), "3 hours ago", "hours");
        assert_eq!(ago(86_400), "1 day ago", "days");
        assert_eq!(ago(45 * 86_400), "1 month ago", "months");
        assert_eq!(ago(2 * 365 * 86_400), "2 years ago", "years");
        assert_eq!(format_age(now + 100, now), "just now", "the future clamps");
    }

    #[test]
    fn shares_and_histories_are_drawn_as_bars() {
        assert_eq!(count(1, "layer"), "1 layer");
        assert_eq!(count(0, "layer"), "0 layers");
        assert_eq!(bar(0.5, 4), "██░░");
        assert_eq!(bar(0.0, 3), "░░░");
        assert_eq!(bar(1.0, 3), "███");
        assert_eq!(sparkline(&[0.0, 50.0, 100.0], 5, 10.0), "▁▅█");
        assert_eq!(sparkline(&[9.0, 0.0, 0.1], 2, 10.0), "▁▁", "the last two");
        assert_eq!(sparkline(&[], 5, 0.0), "");
    }
}
