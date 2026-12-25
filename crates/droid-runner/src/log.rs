//! How a run reports: lines for people on stderr, or with `--log json` one JSON object a line on
//! stdout (`docker logs` is the view). A JSON line carries timings, states and errors; never a
//! body, a token, a PIN, an ID or audio.
//!
//! Every line (JSON and text) also goes through a [`Redactor`] that knows the run's secrets and
//! IDs (the tokens it read, the endpoint and route IDs and their parts) and replaces any that a
//! message would carry with `[redacted]`. A short secret such as the camera's PIN is an exact-match
//! rule: it is replaced where it stands as a whole word in a string, so `1234` goes but `12345`,
//! and a number such as `"t_ms":1234`, stay.
//!
//! ```json
//! {"t_ms":1520,"level":"info","event":"state","msg":"starting remote control and the robot's camera ..."}
//! {"t_ms":9020,"level":"error","event":"exit","exit":11,"error":{"code":-32003,"type":"DENIED","reason":"TOKEN_EXPIRED","message":"..."}}
//! ```

use std::collections::VecDeque;
use std::fmt;
use std::io::Write;
use std::panic::PanicHookInfo;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Instant;

use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::Context;

use crate::exit::Failure;

/// What a redacted secret becomes.
pub const REDACTED: &str = "[redacted]";
/// The most bytes of lines kept for [`Log::take_kept`]; the oldest go first.
const KEPT_MAX: usize = 4 * 1024 * 1024;
/// Shorter strings are not redacted: they would hit ordinary words.
const MIN_SECRET: usize = 6;
/// Parts of a Port OS ID that are not secret.
const ID_WORDS: [&str; 6] = ["port1", "principals", "endpoints", "routes", "systems", "me"];

/// How the run reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    /// Lines for people on stderr.
    #[default]
    Text,
    /// One JSON object a line on stdout: timings, states and errors; never a token, an ID or audio.
    Json,
}

/// The secrets and IDs to keep out of the log.
#[derive(Debug, Default, Clone)]
pub struct Redactor {
    secrets: Vec<String>,
    /// Secrets of any length, replaced only as whole words.
    exact: Vec<String>,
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

    /// Keeps `secret` out of every later line where it stands as a whole word (bounded by
    /// anything but a letter or digit), whatever its length: the camera's PIN.
    pub fn add_exact(&mut self, secret: &str) {
        let secret = secret.trim();
        if !secret.is_empty() && !self.exact.iter().any(|s| s == secret) {
            self.exact.push(secret.to_owned());
        }
    }

    /// `text` with every known secret replaced: exact-match secrets as whole words, the others
    /// wherever they appear.
    #[must_use]
    pub fn scrub(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for s in &self.exact {
            out = replace_words(&out, s);
        }
        self.scrub_long(&out)
    }

    /// `text` with the long secrets replaced wherever they appear (not the exact-match ones).
    fn scrub_long(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for s in &self.secrets {
            if out.contains(s.as_str()) {
                out = out.replace(s.as_str(), REDACTED);
            }
        }
        out
    }
}

/// `text` with each whole-word `word` replaced by [`REDACTED`].
fn replace_words(text: &str, word: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(word) {
        let (before, after) = (rest.get(..at).unwrap_or_default(), rest.get(at + word.len()..).unwrap_or_default());
        let bounded = |c: Option<char>| !c.is_some_and(char::is_alphanumeric);
        out.push_str(before);
        if bounded(before.chars().next_back()) && bounded(after.chars().next()) {
            out.push_str(REDACTED);
        } else {
            out.push_str(word);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// `value` with the redactor applied to every string in it (keys and numbers stay).
fn scrub_strings(value: Value, r: &Redactor) -> Value {
    match value {
        Value::String(s) => Value::String(r.scrub(&s)),
        Value::Array(a) => Value::Array(a.into_iter().map(|v| scrub_strings(v, r)).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, scrub_strings(v, r))).collect()),
        other => other,
    }
}

/// Lines kept to be written somewhere else too.
#[derive(Default)]
struct Kept {
    lines: VecDeque<String>,
    bytes: usize,
    /// Lines that had to go since the last were taken.
    lost: u64,
}

impl Kept {
    fn push(&mut self, line: String) {
        self.bytes += line.len();
        self.lines.push_back(line);
        while self.bytes > KEPT_MAX
            && let Some(old) = self.lines.pop_front()
        {
            self.bytes -= old.len();
            self.lost += 1;
        }
    }
}

/// The time of day, to stamp lines with. Nothing is waited for by it.
#[rustfmt::skip]
pub(crate) fn wall_now() -> OffsetDateTime { OffsetDateTime::now_utc() }

/// A time of day to the millisecond, as Port OS writes it.
pub(crate) fn day_stamp(day: OffsetDateTime) -> String {
    day.replace_nanosecond(u32::from(day.millisecond()) * 1_000_000).ok().and_then(|t| t.format(&Rfc3339).ok()).unwrap_or_default()
}

struct Inner {
    format: LogFormat,
    redactor: RwLock<Redactor>,
    started: Instant,
    out: Mutex<Box<dyn Write + Send>>,
    /// Set once lines are to be kept.
    kept: Mutex<Option<Kept>>,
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
        Log {
            inner: Arc::new(Inner {
                format,
                redactor: RwLock::new(Redactor::default()),
                started: Instant::now(),
                out: Mutex::new(out),
                kept: Mutex::new(None),
            }),
        }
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

    /// Keeps a short secret (the camera's PIN) out of every later line, as a whole word.
    pub fn redact_exact(&self, secret: &str) {
        self.inner.redactor.write().unwrap_or_else(PoisonError::into_inner).add_exact(secret);
    }

    /// Keeps a copy of every later JSON line for [`Log::take_kept`].
    pub fn keep(&self) {
        self.inner.kept.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default();
    }

    /// The lines kept since the last time, each with the time of day (`at`), and a line that says how
    /// many are missing when there were too many to keep.
    #[must_use]
    pub fn take_kept(&self) -> Vec<u8> {
        let Some(kept) = self.inner.kept.lock().unwrap_or_else(PoisonError::into_inner).as_mut().map(std::mem::take) else {
            return Vec::new();
        };
        let mut text = Vec::with_capacity(kept.bytes);
        if kept.lost > 0 {
            let _ = writeln!(text, "{}", json!({ "at": day_stamp(wall_now()), "level": "warn", "event": "lost", "lines": kept.lost }));
        }
        for line in kept.lines {
            text.extend_from_slice(line.as_bytes());
        }
        text
    }

    /// Logs a panic and its place in the code, for [`std::panic::set_hook`].
    pub fn panicked(&self, info: &PanicHookInfo<'_>) {
        let place = info.location().map_or_default(ToString::to_string);
        let msg = info.payload_as_str().unwrap_or("a panic without a message");
        let thread = std::thread::current().name().unwrap_or_default().to_owned();
        match self.inner.format {
            LogFormat::Text => eprintln!("panic in {thread} at {place}: {}", self.scrub(msg)),
            LogFormat::Json => self.line("error", "panic", json!({ "msg": msg, "place": place, "thread": thread })),
        }
    }

    /// `text` redacted, for a text line.
    fn scrub(&self, text: &str) -> String {
        self.inner.redactor.read().unwrap_or_else(PoisonError::into_inner).scrub(text)
    }

    /// `value` with every secret and ID this log knows taken out of its strings (for output that
    /// is not a log line, such as `measure`'s report).
    #[must_use]
    pub fn redacted(&self, value: Value) -> Value {
        scrub_strings(value, &self.inner.redactor.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Keeps a Port OS ID and its parts out of every later line.
    pub fn redact_id(&self, id: &str) {
        self.inner.redactor.write().unwrap_or_else(PoisonError::into_inner).add_id(id);
    }

    /// A state change for people: a text line on stderr, or `{"event": event, "msg": ...}`.
    pub fn say(&self, event: &str, msg: &str) {
        match self.inner.format {
            LogFormat::Text => eprintln!("{}", self.scrub(msg)),
            LogFormat::Json => self.line("info", event, json!({"msg": msg})),
        }
    }

    /// A warning for people: `warning: ...` on stderr, or a `warn` line.
    pub fn warn(&self, event: &str, msg: &str) {
        match self.inner.format {
            LogFormat::Text => eprintln!("warning: {}", self.scrub(msg)),
            LogFormat::Json => self.line("warn", event, json!({"msg": msg})),
        }
    }

    /// Numbers for programs (timings, counts): only in JSON; `text` is what people see instead.
    pub fn numbers(&self, event: &str, fields: Value, text: impl FnOnce() -> String) {
        match self.inner.format {
            LogFormat::Text => eprintln!("{}", self.scrub(&text())),
            LogFormat::Json => self.line("info", event, fields),
        }
    }

    /// Why the run failed: `skydive-roborock: ...` on stderr, or an `exit` line with the typed error.
    pub fn failure(&self, f: &Failure) {
        match self.inner.format {
            LogFormat::Text => eprintln!("skydive-roborock: {}", self.scrub(&f.to_string())),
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
        let redactor = self.inner.redactor.read().unwrap_or_else(PoisonError::into_inner);
        // Strings first (whole-word rules cannot break the JSON there), then the whole line for
        // secrets that would sit across a key or an escape.
        let text = scrub_strings(Value::Object(map), &redactor).to_string();
        let text = redactor.scrub_long(&text);
        drop(redactor);
        if let Some(kept) = self.inner.kept.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            // The line is an object with fields in it.
            kept.push(format!("{{\"at\":\"{}\",{}\n", day_stamp(wall_now()), text.trim_start_matches('{')));
        }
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
    fn kept_lines_are_taken_once_and_the_newest_stay_when_there_are_too_many() {
        let log = Log::new(LogFormat::Json, Box::new(std::io::sink()));
        log.say("state", "before");
        assert!(log.take_kept().is_empty(), "nothing is kept unless that is asked for");
        log.keep();
        log.redact(TOKEN);
        log.say("state", &format!("with {TOKEN}"));
        let take = || -> Vec<Value> {
            let text = String::from_utf8(log.take_kept()).unwrap();
            text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
        };
        let lines = take();
        assert_eq!((lines.len(), lines[0]["msg"].as_str()), (1, Some("with [redacted]")));
        assert!(crate::serve::time::parse(lines[0]["at"].as_str().unwrap()).is_some(), "{}", lines[0]);
        assert_eq!(take(), [] as [Value; 0]);

        let long = "x".repeat(KEPT_MAX / 4);
        for n in 0..5 {
            log.say("state", &format!("{n}{long}"));
        }
        let lines = take();
        assert_eq!((lines[0]["event"].as_str(), lines[0]["lines"].as_u64()), (Some("lost"), Some(2)));
        assert_eq!(lines.len(), 4);
        assert!(lines[3]["msg"].as_str().unwrap().starts_with('4'));
    }

    #[test]
    fn short_strings_and_id_words_are_not_redacted() {
        let mut r = Redactor::default();
        r.add("1234");
        r.add_id("me/ep/AbCdEfGhIjKl");
        assert_eq!(r.scrub("1234 me/ep/x principals endpoints"), "1234 me/ep/x principals endpoints");
        assert_eq!(r.scrub("me/ep/AbCdEfGhIjKl and AbCdEfGhIjKl"), "[redacted] and [redacted]");
    }

    #[test]
    fn a_pin_is_redacted_as_a_whole_word_and_the_json_stays_valid() {
        let buf = Buf::default();
        let log = Log::new(LogFormat::Json, Box::new(buf.clone()));
        log.redact_exact("1234");
        log.say("state", "pin 1234, PIN=1234; not 12345 or a1234");
        log.numbers("status", json!({"reaction_ms": 1234, "note": "1234"}), String::new);
        let lines = buf.lines();
        assert_eq!(lines[0]["msg"], "pin [redacted], PIN=[redacted]; not 12345 or a1234");
        assert_eq!((lines[1]["reaction_ms"].as_u64(), lines[1]["note"].as_str()), (Some(1234), Some("[redacted]")));
    }
}
