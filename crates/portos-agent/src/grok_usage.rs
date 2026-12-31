//! Local estimate for the settings page. One bounded aggregate per profile,
//! counted in the UTC month the call ends. A stopped process can undercount.
//! No prompt, recording, identity, device name, price or session ID is stored.
use portos_voice::Event;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use time::OffsetDateTime;

const FILE: &str = "grok-voice-usage.json";

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    month: String,
    calls: u64,
    connected_millis: u64,
}

fn read(dir: &Path, now: OffsetDateTime) -> Option<Usage> {
    let month = format!("{:04}-{:02}", now.year(), u8::from(now.month()));
    match std::fs::read(dir.join(FILE)) {
        Ok(bytes) => {
            let saved: Usage = serde_json::from_slice(&bytes).ok()?;
            if saved.month == month {
                return Some(saved);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    Some(Usage { month, calls: 0, connected_millis: 0 })
}

/// Only for the UTC month label. Connected time always uses Instant.
#[rustfmt::skip]
fn wall_now() -> OffsetDateTime { OffsetDateTime::now_utc() }

#[must_use]
pub fn current(dir: &Path) -> Option<Usage> {
    read(dir, wall_now())
}

fn record(dir: &Path, now: OffsetDateTime, elapsed: Duration) -> Option<()> {
    // The worker owns the counter. A retiring task can still be dropped
    // just as a new one starts, so serialize its tiny read-modify-write.
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writer = WRITER.lock().ok()?;
    let mut value = read(dir, now)?;
    value.calls = value.calls.saturating_add(1);
    value.connected_millis = value.connected_millis.saturating_add(u64::try_from(elapsed.as_millis()).ok()?);
    let mut tmp = tempfile::NamedTempFile::new_in(dir).ok()?;
    serde_json::to_writer(&mut tmp, &value).ok()?;
    tmp.persist(dir.join(FILE)).ok()?;
    Some(())
}

pub(crate) struct Meter {
    dir: Option<PathBuf>,
    started: Option<Instant>,
    elapsed: Duration,
}

impl Meter {
    pub(crate) fn new(dir: Option<PathBuf>) -> Self {
        Self { dir, started: None, elapsed: Duration::ZERO }
    }

    pub(crate) fn observe(&mut self, event: &Event) {
        match event {
            Event::Ready | Event::Reconnecting(false) => {
                self.started.get_or_insert_with(Instant::now);
            }
            Event::Reconnecting(true) => self.pause(Instant::now()),
            _ => {}
        }
    }

    fn pause(&mut self, now: Instant) {
        if let Some(start) = self.started.take() {
            self.elapsed += now.saturating_duration_since(start);
        }
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        self.pause(Instant::now());
        if !self.elapsed.is_zero()
            && let Some(dir) = self.dir.as_deref()
        {
            let _ = record(dir, wall_now(), self.elapsed);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_reconnect_skips_disconnected_time_and_counts_one_call_even_on_abort() {
        let dir = tempfile::tempdir().unwrap();
        let meter = || Meter::new(Some(dir.path().to_owned()));
        drop(meter());
        assert!(!dir.path().join(FILE).exists());
        let mut call = meter();
        call.observe(&Event::Ready);
        call.pause(call.started.unwrap() + Duration::from_secs(2));
        call.observe(&Event::Reconnecting(true));
        call.observe(&Event::Reconnecting(false));
        call.pause(call.started.unwrap() + Duration::from_millis(250));
        drop(call);
        let usage = current(dir.path()).unwrap();
        assert_eq!((usage.calls, usage.connected_millis), (1, 2250));
    }

    #[test]
    fn only_one_months_totals_survive() {
        let dir = tempfile::tempdir().unwrap();
        let when = OffsetDateTime::UNIX_EPOCH;
        record(dir.path(), when, Duration::from_secs(7)).unwrap();
        record(dir.path(), when, Duration::from_secs(11)).unwrap();
        let totals = read(dir.path(), when).unwrap();
        assert_eq!((totals.calls, totals.connected_millis), (2, 18000));
        let next = when + time::Duration::days(31);
        assert_eq!(read(dir.path(), next).unwrap().calls, 0);
        record(dir.path(), next, Duration::from_secs(1)).unwrap();
        let bytes = std::fs::read(dir.path().join(FILE)).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::json!({"month":"1970-02","calls":1,"connectedMillis":1000})
        );
    }
}
