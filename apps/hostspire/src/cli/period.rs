//! Periods and moments as people write them: a date, a date and time, or how long ago.
//!
//! What a person types is in the time zone of this computer unless it carries an offset; what is
//! stored and printed in JSON is UTC.

use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{Date, Duration, OffsetDateTime, PrimitiveDateTime};

use crate::cli::args::PeriodArgs;
use crate::cli::error::CliError;
use crate::cli::output::Clock;
use crate::cli::output::format::utc;
use crate::store::Period;

/// What a period is when the person gives none.
#[derive(Debug, Clone, Copy)]
pub enum Fallback {
    /// The last so many days.
    Days(i64),
    /// Everything that is stored.
    Whole,
}

/// A period, and whether it is all of the history.
#[derive(Debug, Clone, Copy)]
pub struct Span {
    /// The period.
    pub period: Period,
    /// Whether the person asked for no limit, so the start is only the earliest time that exists.
    pub whole: bool,
}

impl Span {
    /// The period as JSON: `start` is `null` when it is the whole history.
    #[must_use]
    pub fn to_json(self) -> Value {
        json!({
            "start": if self.whole { Value::Null } else { Value::String(utc(self.period.start)) },
            "end": utc(self.period.end),
            "whole_history": self.whole,
        })
    }

    /// The period in words for a person, in local time.
    #[must_use]
    pub fn describe(self, clock: Clock) -> String {
        if self.whole {
            "the whole history".to_owned()
        } else {
            format!(
                "{} to {}",
                clock.minutes(self.period.start),
                clock.minutes(self.period.end)
            )
        }
    }
}

/// A length of time such as `90s`, `15m`, `12h`, `7d` or `2w`.
///
/// # Errors
///
/// [`CliError::Usage`] when the text is not a number followed by one of `s`, `m`, `h`, `d` or `w`.
pub fn parse_duration(text: &str) -> Result<Duration, CliError> {
    let bad = || {
        CliError::usage(
            format!("`{text}` is not a length of time"),
            "write a number and a unit, such as 90m, 12h, 7d or 2w",
        )
    };
    let text = text.trim();
    let unit = text.chars().last().ok_or_else(bad)?;
    let number: i64 = text[..text.len() - unit.len_utf8()]
        .parse()
        .map_err(|_| bad())?;
    if number < 0 {
        return Err(bad());
    }
    let seconds = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3_600,
        'd' => 86_400,
        'w' => 604_800,
        _ => return Err(bad()),
    };
    number
        .checked_mul(seconds)
        .map(Duration::seconds)
        .ok_or_else(bad)
}

/// `time`, when it is one that can be shown in every time zone: the years 1 to 9998.
///
/// # Errors
///
/// [`CliError::Usage`] for an absent time, which is one that could not be calculated, and for any
/// other year.
pub fn in_range(time: Option<OffsetDateTime>) -> Result<OffsetDateTime, CliError> {
    time.filter(|time| (1..=9_998).contains(&time.year()))
        .ok_or_else(|| {
            CliError::usage(
                "that time is too far away",
                "give one between the years 1 and 9998",
            )
        })
}

/// A moment: `now`, how long ago (`7d`), a date (`2026-03-01`, midnight), a date and time
/// (`2026-03-01T20:00` or with seconds), or a full time with an offset (`2026-03-01T20:00:00Z`).
///
/// # Errors
///
/// [`CliError::Usage`] when the text is none of these, or the moment is too far away.
pub fn parse_when(
    text: &str,
    now: OffsetDateTime,
    clock: Clock,
) -> Result<OffsetDateTime, CliError> {
    let text = text.trim();
    let bad = || {
        CliError::usage(
            format!("`{text}` is not a date or a time"),
            "write 2026-03-01, 2026-03-01T20:00, 2026-03-01T20:00:00Z or how long ago, such as 7d",
        )
    };
    if text == "now" {
        return Ok(now);
    }
    if let Ok(ago) = parse_duration(text) {
        return in_range(now.checked_sub(ago));
    }
    if let Ok(time) = OffsetDateTime::parse(text, &Rfc3339) {
        return in_range(Some(time));
    }
    let local = if let Ok(date) = Date::parse(text, &format_description!("[year]-[month]-[day]")) {
        date.midnight()
    } else if let Ok(time) = PrimitiveDateTime::parse(
        text,
        &format_description!("[year]-[month]-[day]T[hour]:[minute]"),
    ) {
        time
    } else {
        PrimitiveDateTime::parse(
            text,
            &format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]"),
        )
        .map_err(|_| bad())?
    };
    // The offset of that day, which differs from today's across a change of summer time.
    let offset = clock.offset_at(in_range(Some(local.assume_utc()))?);
    Ok(local.assume_offset(offset))
}

/// A period that ends after it starts.
fn period(start: OffsetDateTime, end: OffsetDateTime) -> Result<Period, CliError> {
    if end > start {
        Ok(Period { start, end })
    } else {
        Err(CliError::usage(
            "the period ends before it starts",
            "give a start that is earlier than the end",
        ))
    }
}

/// The period that `args` ask for, or `default` when they ask for none.
///
/// # Errors
///
/// [`CliError::Usage`] for a moment that cannot be read and for a period that ends before it starts.
pub fn resolve(
    args: &PeriodArgs,
    default: Fallback,
    now: OffsetDateTime,
    clock: Clock,
) -> Result<Span, CliError> {
    let until = match &args.until {
        Some(text) => parse_when(text, now, clock)?,
        None => now,
    };
    let (start, whole) = match (&args.since, default) {
        (Some(text), _) => (parse_when(text, now, clock)?, false),
        (None, Fallback::Days(days)) => (in_range(until.checked_sub(Duration::days(days)))?, false),
        (None, Fallback::Whole) => (OffsetDateTime::UNIX_EPOCH, true),
    };
    // Time that has not come yet holds nothing, but a clock a little ahead must not hide data.
    let end = if args.until.is_none() {
        until + Duration::minutes(1)
    } else {
        until
    };
    Ok(Span {
        period: period(start, end)?,
        whole,
    })
}

/// A period written `START..END`, each end in the forms of [`parse_when`].
///
/// # Errors
///
/// [`CliError::Usage`] when the text has no `..`, an end cannot be read, or the period ends before
/// it starts.
pub fn parse_range(text: &str, now: OffsetDateTime, clock: Clock) -> Result<Period, CliError> {
    let (start, end) = text.split_once("..").ok_or_else(|| {
        CliError::usage(
            format!("`{text}` is not a period"),
            "write START..END, such as 2026-03-01..2026-03-08",
        )
    })?;
    period(parse_when(start, now, clock)?, parse_when(end, now, clock)?)
}

/// The whole history up to now, for what has to be looked up in all of it.
#[must_use]
pub fn whole(now: OffsetDateTime) -> Period {
    Period {
        start: OffsetDateTime::UNIX_EPOCH,
        end: now + Duration::days(1),
    }
}
