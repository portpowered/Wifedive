//! The `perf` route attribute: with `performance_stats` on and a call open, the call's attributes
//! with its performance numbers about once a second, for the droid's performance panel.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use portos_plugin_sdk::Context;
use serde_json::{Map, Value};

use crate::deps::ConfigCell;
use crate::worker::{CallStatus, Session};

/// How often the numbers are published while the panel is on.
pub(crate) const PERF_SLICE: Duration = Duration::from_secs(1);

/// The attributes to publish: the call's, with `perf`; `None` with the setting off or no call open.
pub(crate) fn attributes(on: bool, status: &CallStatus) -> Option<Map<String, Value>> {
    let session = status.session.as_ref().filter(|_| on && status.call_state == "open")?;
    let mut attributes = status.attributes().attributes();
    attributes.insert("perf".into(), session.perf.to_json());
    Some(attributes)
}

/// Publishes [`attributes`] each [`PERF_SLICE`] while they change, until `stop`.
pub(crate) async fn publish(session: Arc<Session>, config: ConfigCell, ctx: Context, stop: Arc<AtomicBool>, revision: Arc<AtomicU64>) {
    let mut last = None;
    while !stop.load(Ordering::Acquire) {
        tokio::time::sleep(PERF_SLICE).await;
        let on = config.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|c| c.performance_stats);
        let now = attributes(on, &session.status());
        if now != last
            && !stop.load(Ordering::Acquire)
            && let Some(attributes) = now.clone()
        {
            ctx.publish_attributes(crate::ROUTE_ID, crate::next_revision(&revision), attributes).await;
        }
        last = now;
    }
}
