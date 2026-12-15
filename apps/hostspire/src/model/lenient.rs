//! Reading what a newer version wrote, as far as this version understands it.
//!
//! A newer version may add a metric, an event kind, a severity, an activity kind or a session
//! outcome. Such a name is unknown here, and refusing a whole document or a whole read for one
//! unknown name would hide everything else in it. These functions drop the entries that hold a
//! name this version does not know and say how many they dropped, so the reader keeps the rest and
//! can report what it left out.
//!
//! They work on the JSON of a document before it is turned into the typed model. Every entry that is
//! dropped counts one: a series, a statistics entry, a track, a session or an event.

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{ActivityKind, EventKind, Metric, SessionOutcome, Severity};

/// Whether `name` is a stored name this version knows for `T`.
fn knows<'de, T: Deserialize<'de>>(name: Option<&'de Value>) -> bool {
    name.is_some_and(|name| T::deserialize(name).is_ok())
}

/// The entries as values of a type, once the ones with unknown names are gone.
pub(crate) fn typed<T: DeserializeOwned>(entries: Vec<Value>) -> Result<Vec<T>, serde_json::Error> {
    serde_json::from_value(Value::Array(entries))
}

/// Drops the entries whose `metric` is not a metric this version knows, and says how many.
pub(crate) fn retain_known_metrics(entries: &mut Vec<Value>) -> usize {
    let before = entries.len();
    entries.retain(|entry| knows::<Metric>(entry.get("metric")));
    before - entries.len()
}

/// Drops the unknown metrics from the series of every minute rollup, and says how many.
pub(crate) fn retain_known_minutes(minutes: &mut [Value]) -> usize {
    let mut dropped = 0;
    for minute in minutes {
        if let Some(Value::Array(series)) = minute.get_mut("series") {
            dropped += retain_known_metrics(series);
        }
    }
    dropped
}

/// Drops the events whose kind or severity is not known to this version, and says how many.
pub(crate) fn retain_known_events(events: &mut Vec<Value>) -> usize {
    let before = events.len();
    events.retain(|event| {
        knows::<EventKind>(event.get("kind")) && knows::<Severity>(event.get("severity"))
    });
    before - events.len()
}

/// Drops the sessions whose activity kind or outcome is not known to this version, together with
/// their entry in `details`, and the unknown metrics inside the sessions and details that stay.
/// Says how many entries it dropped.
pub(crate) fn retain_known_sessions(sessions: &mut Vec<Value>, details: &mut Vec<Value>) -> usize {
    let mut dropped = 0;
    let mut gone: Vec<Value> = Vec::new();
    sessions.retain_mut(|session| {
        let known = knows::<ActivityKind>(session.pointer("/activity/kind"))
            && knows::<SessionOutcome>(session.get("outcome"));
        if known {
            if let Some(Value::Array(stats)) = session.get_mut("stats") {
                dropped += retain_known_metrics(stats);
            }
        } else {
            dropped += 1;
            if let Some(id) = session.get("id") {
                gone.push(id.clone());
            }
        }
        known
    });
    details.retain(|detail| !detail.get("id").is_some_and(|id| gone.contains(id)));
    for detail in details.iter_mut() {
        if let Some(Value::Array(tracks)) = detail.pointer_mut("/series/tracks") {
            dropped += retain_known_metrics(tracks);
        }
    }
    dropped
}
