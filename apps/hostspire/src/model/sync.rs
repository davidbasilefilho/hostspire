use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::model::{Event, Metric, Session, Stats};

/// What a series was while the program of the session had the foreground.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ForegroundStats {
    /// Count, sum, minimum and maximum, flattened into this object.
    #[serde(flatten)]
    pub stats: Stats,
    /// The value below which 5% of the values fall: how low the reading went when it was at its worst,
    /// where low is what a person notices, as with the frame rate. Absent in what an older version
    /// wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p05: Option<f64>,
    /// The value below which 95% of the values fall.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p95: Option<f64>,
}

/// Statistics of one metric and label over a period.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesStats {
    /// What was measured.
    pub metric: Metric,
    /// Tells apart several instances of the metric, as [`Reading::label`](crate::model::Reading::label)
    /// does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Count, sum, minimum and maximum, flattened into this object.
    #[serde(flatten)]
    pub stats: Stats,
    /// The 5th percentile, present where [`p95`](SeriesStats::p95) is, except in what an older version
    /// wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p05: Option<f64>,
    /// The 95th percentile, present where the raw values were available, because percentiles do not
    /// merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p95: Option<f64>,
    /// The part of the same values that was read while the game of the session had the foreground.
    /// Only the sessions of games have it: a game behind another window draws less or stops, so the
    /// values of the whole session hide how it ran while it was played.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<ForegroundStats>,
}

impl SeriesStats {
    /// What the session is judged by: the time in the foreground where it is told apart, and the
    /// whole session otherwise.
    #[must_use]
    pub fn judged(&self) -> ForegroundStats {
        self.foreground.unwrap_or(ForegroundStats {
            stats: self.stats,
            p05: self.p05,
            p95: self.p95,
        })
    }
}

/// The statistics of every series of one minute.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MinuteRollup {
    /// The start of the minute, in UTC.
    #[serde(with = "time::serde::rfc3339")]
    pub minute: OffsetDateTime,
    /// One entry for each metric and label measured during the minute.
    pub series: Vec<SeriesStats>,
}

/// `machine.json` at the root of the branch `machines/<id>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineDocument {
    /// The [`SYNC_FORMAT`](crate::model::SYNC_FORMAT) the document was written with.
    pub format: u32,
    /// The machine's random identifier, also the name of its branch, `machines/<id>`.
    pub machine: Uuid,
    /// Name the person sees for the machine.
    pub display_name: String,
    /// Operating system name and version.
    pub os: String,
    /// Processor model.
    pub cpu: String,
    /// Names of the graphics adapters.
    pub gpus: Vec<String>,
    /// Version of hostspire that wrote the document.
    pub hostspire_version: String,
}

/// `hours/YYYY/MM/DD/HH.json` on the branch `machines/<id>`: one closed UTC hour, immutable once
/// published. Late data for a published hour goes to a new file, `HH.<n>.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HourDocument {
    /// The [`SYNC_FORMAT`](crate::model::SYNC_FORMAT) the document was written with.
    pub format: u32,
    /// The machine the data comes from.
    pub machine: Uuid,
    /// The start of the hour, in UTC.
    #[serde(with = "time::serde::rfc3339")]
    pub hour: OffsetDateTime,
    /// The minute rollups of the hour.
    pub minutes: Vec<MinuteRollup>,
    /// The sessions that closed during the hour.
    pub sessions: Vec<Session>,
    /// The events of the hour.
    pub events: Vec<Event>,
}
