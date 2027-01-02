//! The owner's home as a script has it: what is known of the devices, and what they are to be told. Little is on its
//! way to the home at once, and the script sees what came the last time.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use droid_apps::Host;
use droid_apps::home::{Device, Home, Reading, Reply, Sent, answer, drawable, tell_apart};
use serde_json::{Map, Value, json};

/// How long after a click devices can be told something, and how often.
const COMMANDS_FOR: Duration = Duration::from_mins(1);
const MOST_COMMANDS: u32 = 120;
/// Commands that change something from what it is at: each of them counts.
const STEPS: [&str; 3] = ["speaker/adjust-volume", "media-player/next", "media-player/previous"];
/// How often a device is asked how it is, at most, and how long after a command.
const ASK_EVERY: Duration = Duration::from_secs(30);
const SETTLE: Duration = Duration::from_secs(2);
/// A list of the devices older than this is asked for again when the tab is opened.
const OLD: Duration = Duration::from_mins(1);
/// How many questions, and how many commands, are on their way at once.
const AT_ONCE: usize = 4;

/// What each device said of itself. One that is not there has not answered yet.
pub(crate) type Readings = HashMap<String, Map<String, Value>>;

/// What is known of a device.
#[derive(Default)]
struct Known {
    asked: Option<Duration>,
    /// It was told something, and is to be asked how it is then.
    ask_at: Option<Duration>,
    waiting: Option<Reply<Result<Vec<Reading>, String>>>,
}

struct Command {
    /// Until when it may be sent: a slow home gets nothing long after the click.
    until: Duration,
    device: String,
    message: String,
    body: Value,
}

pub(crate) struct House {
    home: Arc<dyn Home>,
    /// Which app it is, for what is said and written down.
    app: String,
    devices: Arc<Vec<Device>>,
    asked: Option<Reply<Result<Vec<Device>, String>>>,
    came: Option<Duration>,
    readings: Arc<Readings>,
    known: HashMap<String, Known>,
    /// The devices that are to be asked.
    wanted: VecDeque<String>,
    /// Until when devices can be told something, and how often still.
    commands: Option<(Duration, u32)>,
    to_tell: VecDeque<Command>,
    telling: Vec<(Command, Option<Reply<Sent>>)>,
}

impl House {
    pub(crate) fn new(home: Arc<dyn Home>, app: String) -> House {
        House {
            home,
            app,
            devices: Arc::default(),
            asked: None,
            came: None,
            readings: Arc::default(),
            known: HashMap::new(),
            wanted: VecDeque::new(),
            commands: None,
            to_tell: VecDeque::new(),
            telling: Vec::new(),
        }
    }

    pub(crate) fn devices(&self) -> Arc<Vec<Device>> {
        Arc::clone(&self.devices)
    }

    pub(crate) fn readings(&self) -> Arc<Readings> {
        Arc::clone(&self.readings)
    }

    /// How many commands may still be sent, or why none.
    pub(crate) fn commands(&self, now: Duration) -> Result<u32, &'static str> {
        self.commands.filter(|(until, _)| now <= *until).map(|(_, left)| left).ok_or("only within a minute after a click")
    }

    /// Whether the list of the devices has come, or why there is none.
    pub(crate) fn known(&self) -> bool {
        self.came.is_some()
    }

    /// Asks for the list of the devices, unless it is a new one.
    pub(crate) fn refresh(&mut self, now: Duration) {
        if self.asked.is_none() && self.came.is_none_or(|came| now >= came + OLD) {
            self.asked = Some(self.home.devices());
        }
    }

    pub(crate) fn clicked(&mut self, now: Duration) {
        self.commands = Some((now + COMMANDS_FOR, MOST_COMMANDS));
    }

    /// Nothing more is told until the next click.
    pub(crate) fn stop(&mut self) {
        self.commands = None;
        self.to_tell.clear();
    }

    /// The script wants to know how a device is.
    pub(crate) fn read(&mut self, id: String, now: Duration) {
        let known = self.known.entry(id.clone()).or_default();
        if known.waiting.is_none() && known.asked.is_none_or(|asked| now >= asked + ASK_EVERY) && !self.wanted.contains(&id) {
            self.wanted.push_back(id);
        }
    }

    /// The script was told that this is sent. STOP may have come since.
    pub(crate) fn tell(&mut self, device: String, message: String, body: Value, now: Duration) {
        let Some((until, left)) = self.commands.as_mut().filter(|(until, left)| now <= *until && *left > 0) else { return };
        *left -= 1;
        let until = *until;
        // Of several that say how it is to be, only the last is worth sending when the home is slower than the script.
        if !STEPS.contains(&message.as_str()) {
            self.to_tell.retain(|c| c.device != device || c.message != message);
        }
        self.to_tell.push_back(Command { until, device, message, body });
    }

    /// Takes what the home answered, and asks and tells it what is next. Answers with whether the script can see something new.
    pub(crate) fn hear(&mut self, host: &Host) -> bool {
        let now = host.clock.now();
        let mut changed = false;
        if let Some(came) = answer(&mut self.asked) {
            match came.unwrap_or_else(|| Err("nobody answered".into())) {
                Ok(mut devices) => {
                    for device in &mut devices {
                        device.name = drawable(&device.name).unwrap_or_else(|| "A name in other letters".into());
                    }
                    tell_apart(devices.iter_mut().map(|d| &mut d.name));
                    devices.sort_by_cached_key(|d| (d.name.to_lowercase(), d.id.clone()));
                    self.devices = Arc::new(devices);
                }
                Err(why) => host.report.note(format!("{}: your devices could not be read: {why}", self.app)),
            }
            self.came = Some(now);
            changed = true;
        }
        for (id, known) in &mut self.known {
            if let Some(came) = answer(&mut known.waiting) {
                let all = Arc::make_mut(&mut self.readings);
                match came {
                    Some(Ok(readings)) => _ = all.insert(id.clone(), readings.into_iter().filter_map(|r| Some((r.of, r.value?))).collect()),
                    // What it said before is still the last that is known.
                    _ => _ = all.entry(id.clone()).or_default(),
                }
                changed = true;
            }
            if known.ask_at.is_some_and(|at| now >= at) && known.waiting.is_none() && !self.wanted.contains(id) {
                known.ask_at = None;
                self.wanted.push_back(id.clone());
            }
        }
        while self.known.values().filter(|k| k.waiting.is_some()).count() < AT_ONCE {
            let Some(id) = self.wanted.pop_front() else { break };
            let waiting = Some(self.home.readings(&id));
            let known = self.known.entry(id).or_default();
            (known.asked, known.waiting) = (Some(now), waiting);
        }
        self.send(host);
        changed
    }

    /// Sends the commands, in their order for each device.
    fn send(&mut self, host: &Host) {
        let now = host.clock.now();
        for (command, waiting) in &mut self.telling {
            let Some(sent) = answer(waiting) else { continue };
            let name = self.devices.iter().find(|d| d.id == command.device).map_or("a device", |d| &d.name);
            match sent.unwrap_or(Sent::Unknown) {
                Sent::Taken => {}
                Sent::Refused(why) => host.report.note(format!("{}: {name} was not told {}. {why}", self.app, command.message)),
                Sent::Unknown => host.report.note(format!("{}: {name} may not have been told {}", self.app, command.message)),
            }
            // Only if the script wants to know at all.
            if let Some(known) = self.known.get_mut(&command.device) {
                known.ask_at = Some(now + SETTLE);
            }
        }
        self.telling.retain(|(_, waiting)| waiting.is_some());
        let before = self.to_tell.len();
        self.to_tell.retain(|c| now <= c.until);
        if self.to_tell.len() < before {
            host.report.note(format!(
                "{}: the devices answer too slowly. {} commands were not sent",
                self.app,
                before - self.to_tell.len()
            ));
        }
        while self.telling.len() < AT_ONCE {
            let busy: HashSet<&str> = self.telling.iter().map(|(c, _)| c.device.as_str()).collect();
            let Some(next) = self.to_tell.iter().position(|c| !busy.contains(c.device.as_str())) else { break };
            let Some(command) = self.to_tell.remove(next) else { break };
            let what = json!({ "app": self.app, "device": command.device, "told": command.message, "body": command.body });
            host.report.row("own", what);
            let waiting = self.home.command(&command.device, &command.message, command.body.clone());
            self.telling.push((command, Some(waiting)));
        }
    }
}
