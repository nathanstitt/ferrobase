//! A deadline on the clock of the database.
use std::future::Future;
use std::time::Duration;

use ferrobase_data::Clock;

/// `future`, or `None` when `limit` passes first on `clock`.
pub async fn before<T>(clock: &dyn Clock, limit: Duration, future: impl Future<Output = T>) -> Option<T> {
    let limit_ms = i64::try_from(limit.as_millis()).unwrap_or(i64::MAX);
    let end = clock.now_ms().saturating_add(limit_ms);
    tokio::select! {
        biased;
        value = future => Some(value),
        () = clock.sleep_until(end) => None,
    }
}
