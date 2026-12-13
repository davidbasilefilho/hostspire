//! Conversion between `OffsetDateTime` and the unix milliseconds the database stores.

use time::OffsetDateTime;

use super::StoreError;

pub(super) const MINUTE_MS: i64 = 60_000;
pub(super) const HOUR_MS: i64 = 3_600_000;
pub(super) const DAY_MS: i64 = 86_400_000;

pub(super) fn to_ms(at: OffsetDateTime) -> Result<i64, StoreError> {
    i64::try_from(at.unix_timestamp_nanos().div_euclid(1_000_000))
        .map_err(|_| StoreError::TimeOutOfRange)
}

pub(super) fn from_ms(ms: i64) -> Result<OffsetDateTime, StoreError> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .map_err(|_| StoreError::TimeOutOfRange)
}

/// Start of the bucket of `unit` milliseconds that contains `ms`.
pub(super) fn floor(ms: i64, unit: i64) -> i64 {
    ms.div_euclid(unit) * unit
}
