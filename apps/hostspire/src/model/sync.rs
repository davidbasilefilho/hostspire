use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::model::{Event, Metric, Session, Stats};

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
    /// Present where the raw values were available, because percentiles do not merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p95: Option<f64>,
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
