//! When the system started, to tell a machine that went down from a service that was killed.

use sysinfo::System;
use time::OffsetDateTime;

/// The time the system started, from its uptime, or `None` when the system does not say.
#[must_use]
pub fn boot_time() -> Option<OffsetDateTime> {
    let seconds = System::boot_time().ok()?;
    OffsetDateTime::from_unix_timestamp(i64::try_from(seconds).ok()?).ok()
}
