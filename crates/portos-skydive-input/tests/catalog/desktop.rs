//! Deterministic desktop shared by the direct executor, the schedule and the loopback worker.
use super::cases;
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::{CoordEpoch, SpotlightError};
use portos_skydive_input::executor::MapSource;
use portos_skydive_input::fake::{FakeSink, SinkEvent, SinkLog};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub struct Desktop {
    mapper: Mapper,
    queries: Mutex<Vec<String>>,
}

impl MapSource for Desktop {
    fn mapper(&self, _: CoordEpoch) -> Option<Mapper> {
        Some(self.mapper)
    }
    fn spotlight(&self, query: &str, permitted: &dyn Fn() -> bool) -> Result<(), SpotlightError> {
        assert!(permitted());
        self.queries.lock().unwrap().push(query.to_owned());
        match query {
            "focus" | "launch" => Ok(()),
            "refused" => Err(SpotlightError { kind: "PERMISSION_DENIED".into(), reason: "OWN_WINDOW".into() }),
            "unknown-outcome" => Err(SpotlightError { kind: "OUTCOME_UNKNOWN".into(), reason: "OUTCOME_UNKNOWN".into() }),
            "missing" => Err(SpotlightError::missing()),
            _ => unreachable!(),
        }
    }
}

pub struct Observed {
    pub sink: SinkLog,
    resolver: Arc<Desktop>,
}

pub fn setup(c: &Value) -> (FakeSink, Observed, Arc<Desktop>) {
    let state = &c["desktop"];
    let size = state["display"].as_array();
    let [w, h] = size.map_or([1024, 660], |s| std::array::from_fn(|i| u32::try_from(s[i].as_u64().unwrap()).unwrap()));
    let mapper = Mapper::new(DisplayRect::new(0, 0, w, h, 96)).unwrap();
    let (mut sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    if state["blocked"] == true {
        sink = sink.fail_from(1);
    }
    let maps = Arc::new(Desktop { mapper, queries: Mutex::default() });
    (sink, Observed { sink: log, resolver: maps.clone() }, maps)
}

pub fn check(c: &Value, log: &Observed) {
    let queries = log.resolver.queries.lock().unwrap();
    let expected = c["desktop"]["query"].as_str().into_iter();
    assert!(queries.iter().map(String::as_str).eq(expected), "wrong resolver calls in {}", cases::label(c));
    let mut events = Vec::new();
    let mut text = String::new();
    let phase = |down| if down { "down" } else { "up" };
    for e in log.sink.input_events() {
        let event = match e {
            SinkEvent::Key(k, d) => format!("key {} {}", k.vk, phase(d)),
            SinkEvent::Char(ch, p) => format!("char {ch} {}", format!("{p:?}").to_lowercase()),
            SinkEvent::Button(b, d) => format!("button {b:?} {}", phase(d)).to_lowercase(),
            SinkEvent::Move(p) => format!("move {} {}", p.x, p.y),
            SinkEvent::Wheel(a, n) => format!("{a:?} {n}").to_lowercase(),
            SinkEvent::Text(t) => {
                if text.is_empty() {
                    events.push("text".to_owned());
                }
                text.push_str(&t);
                continue;
            }
            SinkEvent::Pause(_) => unreachable!(),
        };
        events.push(event);
    }
    if !text.is_empty() {
        assert!(cases::target(c)["command"]["text"] == text, "text differs in {}", cases::label(c));
    }
    assert_eq!(json!(events), c["events"], "{}", cases::label(c));
}
