//! How a run reports: lines for people on stderr, or with `--log json` one JSON object a line on
//! stdout (`docker logs` is the view). A JSON line carries timings, states and errors; never a
//! body, a token, a PIN, an ID or audio.
//!
//! Every JSON line also goes through a [`Redactor`] that knows the run's secrets and IDs (the
//! tokens it read, the PIN, the endpoint and route IDs and their parts) and replaces any that a
//! message would carry with `[redacted]`.
//!
//! ```json
//! {"t_ms":1520,"level":"info","event":"state","msg":"starting remote control and the robot's camera ..."}
//! {"t_ms":9020,"level":"error","event":"exit","exit":11,"error":{"code":-32003,"type":"DENIED","reason":"TOKEN_EXPIRED","message":"..."}}
//! ```

use std::fmt;
use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Instant;

use serde_json::{Map, Value, json};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::Context;

pub use crate::config::LogFormat;
use crate::exit::Failure;

/// What a redacted secret becomes.
pub const REDACTED: &str = "[redacted]";
/// Shorter strings are not redacted: they would hit ordinary words.
const MIN_SECRET: usize = 6;
/// Parts of a Port OS ID that are not secret.
const ID_WORDS: [&str; 6] = ["port1", "principals", "endpoints", "routes", "systems", "me"];

/// The secrets and IDs to keep out of the log.
#[derive(Debug, Default, Clone)]
pub struct Redactor {
    secrets: Vec<String>,
}

impl Redactor {
    /// Keeps `secret` out of every later line (shorter than 6 characters: ignored).
    pub fn add(&mut self, secret: &str) {
        let secret = secret.trim();
        if secret.len() >= MIN_SECRET && !self.secrets.iter().any(|s| s == secret) {
            self.secrets.push(secret.to_owned());
            // Longest first, so a secret that contains another goes whole.
            self.secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        }
    }

    /// An ID as people copy it (`me/ep/...`, a UUID, `port1/principals/.../endpoints/...`): the
    /// whole and each of its parts.
    pub fn add_id(&mut self, id: &str) {
        self.add(id);
        for part in id.split('/').filter(|p| !ID_WORDS.contains(p)) {
            self.add(part);
        }
    }

    /// `text` with every known secret replaced.
    #[must_use]
    pub fn scrub(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for s in &self.secrets {
            if out.contains(s.as_str()) {
                out = out.replace(s.as_str(), REDACTED);
            }
        }
        out
    }
}

struct Inner {
    format: LogFormat,
    redactor: RwLock<Redactor>,
    started: Instant,
    out: Mutex<Box<dyn Write + Send>>,
}

/// The run's log. Cheap to clone; every clone writes to the same place.
#[derive(Clone)]
pub struct Log {
    inner: Arc<Inner>,
}

impl fmt::Debug for Log {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Log").field("format", &self.inner.format).finish_non_exhaustive()
    }
}

impl Log {
    /// A log in `format` whose JSON lines go to `out` (text goes to stderr).
    #[must_use]
    pub fn new(format: LogFormat, out: Box<dyn Write + Send>) -> Log {
        Log { inner: Arc::new(Inner { format, redactor: RwLock::new(Redactor::default()), started: Instant::now(), out: Mutex::new(out) }) }
    }

    /// A log in `format` whose JSON lines go to stdout.
    #[must_use]
    pub fn stdout(format: LogFormat) -> Log {
        Log::new(format, Box::new(std::io::stdout()))
    }

    #[must_use]
    pub fn format(&self) -> LogFormat {
        self.inner.format
    }

    #[must_use]
    pub fn is_json(&self) -> bool {
        self.inner.format == LogFormat::Json
    }

    /// Keeps `secret` out of every later line.
    pub fn redact(&self, secret: &str) {
        self.inner.redactor.write().unwrap_or_else(PoisonError::into_inner).add(secret);
    }

    /// Keeps a Port OS ID and its parts out of every later line.
    pub fn redact_id(&self, id: &str) {
        self.inner.redactor.write().unwrap_or_else(PoisonError::into_inner).add_id(id);
    }

    /// A state change for people: a text line on stderr, or `{"event": event, "msg": ...}`.
    pub fn say(&self, event: &str, msg: &str) {
        match self.inner.format {
            LogFormat::Text => eprintln!("{msg}"),
            LogFormat::Json => self.line("info", event, json!({"msg": msg})),
        }
    }

    /// A warning for people: `warning: ...` on stderr, or a `warn` line.
    pub fn warn(&self, event: &str, msg: &str) {
        match self.inner.format {
            LogFormat::Text => eprintln!("warning: {msg}"),
            LogFormat::Json => self.line("warn", event, json!({"msg": msg})),
        }
    }

    /// Numbers for programs (timings, counts): only in JSON; `text` is what people see instead.
    pub fn numbers(&self, event: &str, fields: Value, text: impl FnOnce() -> String) {
        match self.inner.format {
            LogFormat::Text => eprintln!("{}", text()),
            LogFormat::Json => self.line("info", event, fields),
        }
    }

    /// Why the run failed: `skydive-roborock: ...` on stderr, or an `exit` line with the typed error.
    pub fn failure(&self, f: &Failure) {
        match self.inner.format {
            LogFormat::Text => eprintln!("skydive-roborock: {f}"),
            LogFormat::Json => self.line("error", "exit", f.json()),
        }
    }

    /// One JSON line: `t_ms`, `level`, `event`, then `fields` (an object), redacted.
    pub fn line(&self, level: &str, event: &str, fields: Value) {
        let mut map = Map::new();
        map.insert("t_ms".into(), json!(u64::try_from(self.inner.started.elapsed().as_millis()).unwrap_or(u64::MAX)));
        map.insert("level".into(), json!(level));
        map.insert("event".into(), json!(event));
        if let Value::Object(f) = fields {
            map.extend(f);
        }
        let text = Value::Object(map).to_string();
        let text = self.inner.redactor.read().unwrap_or_else(PoisonError::into_inner).scrub(&text);
        let mut out = self.inner.out.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writeln!(out, "{text}");
        let _ = out.flush();
    }

    /// A `tracing` layer that writes the library's events as JSON lines of this log.
    #[must_use]
    pub fn layer(&self) -> JsonLayer {
        JsonLayer { log: self.clone() }
    }
}

/// `tracing` events as JSON lines: `{"event": "log", "target", "msg", ...fields}`.
pub struct JsonLayer {
    log: Log,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for JsonLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields(Map::new());
        event.record(&mut fields);
        let mut map = fields.0;
        let meta = event.metadata();
        map.insert("target".into(), json!(meta.target()));
        if let Some(msg) = map.remove("message") {
            map.insert("msg".into(), msg);
        }
        self.log.line(&meta.level().as_str().to_ascii_lowercase(), "log", Value::Object(map));
    }
}

struct Fields(Map<String, Value>);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.insert(field.name().into(), json!(format!("{value:?}")));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), json!(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), json!(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.insert(field.name().into(), json!(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.insert(field.name().into(), json!(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().into(), json!(value));
    }
}

#[cfg(test)]
mod tests {
    use tracing_subscriber::layer::SubscriberExt as _;

    use super::*;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(b);
            Ok(b.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Buf {
        fn lines(&self) -> Vec<Value> {
            let text = String::from_utf8(self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()).unwrap_or_default();
            text.lines().map(|l| serde_json::from_str(l).unwrap_or_else(|e| unreachable!("not JSON: {l}: {e}"))).collect()
        }
    }

    const TOKEN: &str = "eyJhbGciOi.SECRET-TOKEN.sig";
    const ENDPOINT: &str = "port1/principals/0b1c2d3e/endpoints/7f6e5d4c-aaaa-bbbb-cccc-0123456789ab";

    #[test]
    fn json_lines_parse_and_carry_no_secret_or_id() {
        let buf = Buf::default();
        let log = Log::new(LogFormat::Json, Box::new(buf.clone()));
        log.redact(TOKEN);
        log.redact_id(ENDPOINT);
        log.say("state", &format!("sending to {ENDPOINT} with {TOKEN}"));
        log.say("state", "the uuid alone 7f6e5d4c-aaaa-bbbb-cccc-0123456789ab and the principal 0b1c2d3e");
        log.failure(&Failure::robot_unavailable(format!("cannot read {ENDPOINT}")));
        let subscriber = tracing_subscriber::registry().with(log.layer());
        tracing::subscriber::with_default(
            subscriber,
            || tracing::warn!(error = %format!("url ?id={ENDPOINT}"), ms = 12_u64, "endpoint read failed"),
        );

        let lines = buf.lines();
        assert_eq!(lines.len(), 4);
        for l in &lines {
            let text = l.to_string();
            for secret in [TOKEN, "SECRET-TOKEN", ENDPOINT, "7f6e5d4c-aaaa-bbbb-cccc-0123456789ab", "0b1c2d3e"] {
                assert!(!text.contains(secret), "{secret} in {text}");
            }
            assert!(l["t_ms"].is_u64() && l["level"].is_string() && l["event"].is_string(), "{l}");
        }
        assert_eq!(lines[2]["exit"], 10);
        assert_eq!(lines[2]["error"]["reason"], "ROBOT_UNAVAILABLE");
        assert_eq!((lines[3]["level"].as_str(), lines[3]["ms"].as_u64()), (Some("warn"), Some(12)));
        assert_eq!(lines[3]["msg"], "endpoint read failed");
    }

    #[test]
    fn short_strings_and_id_words_are_not_redacted() {
        let mut r = Redactor::default();
        r.add("1234");
        r.add_id("me/ep/AbCdEfGhIjKl");
        assert_eq!(r.scrub("1234 me/ep/x principals endpoints"), "1234 me/ep/x principals endpoints");
        assert_eq!(r.scrub("me/ep/AbCdEfGhIjKl and AbCdEfGhIjKl"), "[redacted] and [redacted]");
    }
}
