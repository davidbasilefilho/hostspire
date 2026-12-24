//! The records a session leaves.
//!
//! The model's [`Session`] holds what every consumer needs: the activity, the times, the outcome
//! and the statistics. A [`SessionRecord`] holds that and what the design asks a session to keep
//! beyond it: foreground time apart from total time, the series every 10 s (coarser for a long
//! session, which keeps at most 20 000 points of each metric), the stable identity
//! of the program and what surrounded the session. [`SessionRecord::to_model`] gives the model's
//! view.

use crate::model::{Activity, Metric, SeriesStats, Session, SessionOutcome};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// A program the person runs, with an identity that outlives its versions, folders and restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Program {
    /// The identity: `steam:<app id>`, `epic:<app name>`, `build:<project>:<tool>`,
    /// `app:<executable>` or `rule:<name>`. It does not change with the version, the folder or
    /// the system the program runs on, so the history of one program adds up under one key.
    pub key: String,
    /// What the model records of it.
    pub activity: Activity,
    /// The version, when the executable states one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// What surrounded a session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    /// The operating system and its build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// The version of the GPU driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    /// The version of the program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_version: Option<String>,
    /// The keys of the events that happened while the session lasted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<String>,
}

/// One value of a point of the series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesValue {
    /// What was measured.
    pub metric: Metric,
    /// Tells apart several instances of the metric.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The mean of the readings since the previous point.
    pub value: f64,
}

/// The main metrics of a session over one period of the series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesPoint {
    /// The end of the period. A point that stands for several merged periods (see
    /// [`SessionRecord::series_seconds`]) is dated at the end of the first of them.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The mean of each main metric that was read in the period.
    pub values: Vec<SeriesValue>,
}

/// A session of one program, open or ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// Identifies the session.
    pub id: Uuid,
    /// The program.
    pub program: Program,
    /// When the activity began, which is before the session was recognised.
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    /// When the program was last seen, once the session ended.
    #[serde(
        with = "time::serde::rfc3339::option",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub ended_at: Option<OffsetDateTime>,
    /// How it ended.
    pub outcome: SessionOutcome,
    /// How long the program ran in the session. Time with the program closed does not count,
    /// whether it fell before the session was recognised or in a gap within the grace period, and
    /// neither does time the machine slept or the service was stopped.
    pub total_seconds: f64,
    /// How long it was in the foreground.
    pub foreground_seconds: f64,
    /// Count, mean, minimum, maximum, p05 and p95 of each metric read while the session was open,
    /// and of the program's own CPU, memory and GPU use. Per-core readings are left out.
    /// Statistics cover the time since the session was recognised, never the time before it,
    /// when nothing was measured for it.
    pub stats: Vec<SeriesStats>,
    /// The main metrics every [`series_seconds`](SessionRecord::series_seconds) for as long as the
    /// session, with at most 20 000 points of each metric: a session that outgrows that has its
    /// neighbouring points merged. A session that is only looked at (see
    /// [`Tracker::open_progress`](crate::collect::Tracker::open_progress)) has none.
    pub series: Vec<SeriesPoint>,
    /// The time between two points of the series: 10 s to begin with, doubled each time the
    /// points were merged to keep to the bound.
    pub series_seconds: f64,
    /// What surrounded the session.
    pub context: Context,
}

impl SessionRecord {
    /// The model's view of the session.
    #[must_use]
    pub fn to_model(&self) -> Session {
        Session {
            id: self.id,
            activity: self.program.activity.clone(),
            started_at: self.started_at,
            ended_at: self.ended_at,
            outcome: self.outcome,
            stats: self.stats.clone(),
        }
    }
}
