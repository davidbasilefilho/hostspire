//! How values read on screen: lengths of time, sizes and readings with their units, and times in
//! local time. Documents and JSON never use these: they hold UTC and plain numbers.

use serde::Serialize;
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

use super::style::Style;
use crate::model::{Metric, Unit};

/// The time zone of this computer, which only the screen uses.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    now: UtcOffset,
}

impl Clock {
    /// The offset of this computer now. Ask it before any thread starts: on Linux and macOS the
    /// system cannot say it safely once the process has more than one.
    #[must_use]
    pub fn detect() -> Clock {
        Clock {
            now: UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC),
        }
    }

    /// The offset in force at `at`, which differs from today's across a change of summer time.
    #[must_use]
    pub fn offset_at(self, at: OffsetDateTime) -> UtcOffset {
        UtcOffset::local_offset_at(at).unwrap_or(self.now)
    }

    /// `at` in local time.
    fn local(self, at: OffsetDateTime) -> OffsetDateTime {
        at.to_offset(self.offset_at(at))
    }

    /// A date and a time to the minute: `2026-03-02 14:05`.
    #[must_use]
    pub fn minutes(self, at: OffsetDateTime) -> String {
        let local = self.local(at);
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            local.year(),
            u8::from(local.month()),
            local.day(),
            local.hour(),
            local.minute()
        )
    }

    /// A time of day to the second: `14:05:09`.
    #[must_use]
    pub fn time_of_day(self, at: OffsetDateTime) -> String {
        let local = self.local(at);
        format!(
            "{:02}:{:02}:{:02}",
            local.hour(),
            local.minute(),
            local.second()
        )
    }

    /// The name of the offset, such as `UTC+01:00`, for a line that says what the times mean.
    #[must_use]
    pub fn label(self) -> String {
        let minutes = self.now.whole_seconds() / 60;
        if minutes == 0 {
            return "UTC".to_owned();
        }
        let sign = if minutes < 0 { '-' } else { '+' };
        format!(
            "UTC{sign}{:02}:{:02}",
            minutes.unsigned_abs() / 60,
            minutes.unsigned_abs() % 60
        )
    }
}

/// `at` in UTC as ISO 8601, which is how every document and JSON result writes a time.
#[must_use]
pub fn utc(at: OffsetDateTime) -> String {
    at.to_offset(UtcOffset::UTC)
        .format(&Rfc3339)
        .unwrap_or_default()
}

/// The name that a value has in storage and in documents, such as `game` or `percent`.
#[must_use]
pub fn name_of<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => String::new(),
    }
}

/// A length of time in the two units that matter: `2h 31m`, `12m 05s`, `45s`.
#[must_use]
pub fn duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "-".to_owned();
    }
    let total = seconds.round() as u64;
    let (days, hours) = (total / 86_400, total % 86_400 / 3_600);
    let (minutes, rest) = (total % 3_600 / 60, total % 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m {rest:02}s")
    } else {
        format!("{rest}s")
    }
}

/// How long ago something was: `5 s ago`, `3 min ago`, `2 h ago`, `4 d ago`.
#[must_use]
pub fn ago(seconds: f64) -> String {
    let seconds = seconds.max(0.0).round() as u64;
    if seconds < 60 {
        format!("{seconds} s ago")
    } else if seconds < 3_600 {
        format!("{} min ago", seconds / 60)
    } else if seconds < 86_400 {
        format!("{} h ago", seconds / 3_600)
    } else {
        format!("{} d ago", seconds / 86_400)
    }
}

/// A size in bytes with a binary prefix: `512 B`, `6.4 GiB`.
#[must_use]
pub fn bytes(value: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let sign = if value < 0.0 { "-" } else { "" };
    let mut scaled = value.abs();
    let mut unit = 0;
    // What rounds to 1024 of a unit is one of the next.
    let full = |unit: usize| if unit == 0 { 1023.5 } else { 1023.95 };
    while scaled >= full(unit) && unit < UNITS.len() - 1 {
        scaled /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{sign}{scaled:.0} B")
    } else {
        format!("{sign}{scaled:.1} {}", UNITS[unit])
    }
}

/// A reading of `metric` with its unit: `45.2 %`, `4.65 GHz`, `72.0 C`, `1.5 GiB/s`.
#[must_use]
pub fn reading(style: &Style, metric: Metric, value: f64) -> String {
    match metric.unit() {
        // A healthy machine spends less than a tenth of a percent in these.
        Unit::Percent if matches!(metric, Metric::CpuInterrupt | Metric::CpuDpc) => {
            format!("{value:.2} %")
        }
        Unit::Percent => format!("{value:.1} %"),
        Unit::Megahertz if value >= 1000.0 => format!("{:.2} GHz", value / 1000.0),
        Unit::Megahertz => format!("{value:.0} MHz"),
        Unit::Celsius => format!("{value:.1} {}", style.celsius()),
        Unit::Watts => format!("{value:.1} W"),
        Unit::Volts => format!("{value:.3} V"),
        Unit::Bytes => bytes(value),
        Unit::BytesPerSecond => format!("{}/s", bytes(value)),
        Unit::Rpm => format!("{value:.0} rpm"),
        Unit::FramesPerSecond => format!("{value:.1} fps"),
        Unit::Milliseconds => format!("{value:.2} ms"),
        Unit::PerSecond => format!("{value:.1} /s"),
        Unit::Count => format!("{value:.2}"),
    }
}

/// A change in a reading, with its sign: `+3.2 %`, `-1.1 GiB`.
#[must_use]
pub fn change(style: &Style, metric: Metric, delta: f64) -> String {
    let sign = if delta < 0.0 { "-" } else { "+" };
    format!("{sign}{}", reading(style, metric, delta.abs()))
}

/// A change as a percentage of what it started from: `+12.5 %`.
#[must_use]
pub fn percent(value: f64) -> String {
    format!("{value:+.1} %")
}

/// The name of a metric with its label: `disk.free (C:)`.
#[must_use]
pub fn series_name(metric: Metric, label: Option<&str>) -> String {
    match label {
        Some(label) => format!("{} ({label})", metric.name()),
        None => metric.name().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: a size just below the next unit shown as 1024 of the smaller one.
    #[test]
    fn a_size_that_rounds_up_to_the_next_unit_is_shown_in_it() {
        assert_eq!(bytes(1_023.4), "1023 B");
        assert_eq!(bytes(1_023.6), "1.0 KiB");
        assert_eq!(bytes(1_048_575.9), "1.0 MiB");
    }
}
