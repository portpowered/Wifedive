//! Homes to try an app in. Nothing in them is real: the devices remember what they were told.

use std::collections::HashMap;
use std::sync::mpsc::channel;
use std::sync::{Mutex, MutexGuard, PoisonError};

use droid_apps::home::{Device, Home, Media, People, Person, Reading, Reply, Sent};
use serde_json::{Value, json};

/// The homes there are: a small one, a large one in Celsius with devices that say nothing, and an empty one.
pub const HOMES: [u32; 3] = [1, 2, 3];

const LIGHT: &[&str] = &["power/turn-on", "power/turn-off", "brightness/set-brightness"];
const ON_OFF: &[&str] = &["power/turn-on", "power/turn-off"];
const PLAYER: &[&str] =
    &["media-player/play", "media-player/pause", "media-player/next", "media-player/previous", "speaker/set-volume", "speaker/set-mute"];
const VACUUM: &[&str] = &["robotic-vacuum-cleaner/start", "robotic-vacuum-cleaner/pause", "robotic-vacuum-cleaner/return-to-dock"];
const MANY: [&str; 17] = [
    "Ceiling",
    "Desk lamp",
    "Bookshelf strip with a very long name",
    "Bedside left",
    "Bedside right",
    "Bath mirror",
    "Stairs",
    "Garage",
    "Garden 1",
    "Garden 2",
    "Garden 3",
    "Attic",
    "Cellar",
    "Pantry",
    "Office",
    "Nursery night light",
    "Balcony",
];

type States = HashMap<String, HashMap<String, Value>>;

/// One of the [`HOMES`].
pub struct PretendHome {
    devices: Vec<Device>,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// What each device says of itself. One that is not there says nothing.
    states: States,
    /// What they were told.
    told: Vec<String>,
}

/// An answer that is there already.
fn at_once<T>(answer: T) -> Reply<T> {
    let (tell, hear) = channel();
    let _ = tell.send(answer);
    hear
}

impl PretendHome {
    /// The home of that number; any other number is the empty one.
    #[must_use]
    pub fn new(number: u32) -> PretendHome {
        let mut home = PretendHome { devices: Vec::new(), inner: Mutex::default() };
        let light = |on: bool, bright: Option<u32>| {
            let power = ("power/power", json!({ "value": if on { "ON" } else { "OFF" } }));
            [Some(power), bright.map(|b| ("brightness/brightness", json!({ "value": b })))].into_iter().flatten().collect::<Vec<_>>()
        };
        let heat = |now: f64, target: f64, scale: &str| {
            vec![
                ("thermostat/target-setpoint", json!({ "value": target, "scale": scale })),
                ("temperature-sensor/temperature", json!({ "value": now, "scale": scale })),
            ]
        };
        let open = |yes: bool| vec![("contact-sensor/detection-state", json!({ "value": if yes { "DETECTED" } else { "NOT_DETECTED" } }))];
        match number {
            1 => {
                home.add("Kitchen lamp", "LIGHT", LIGHT, light(true, Some(80)));
                home.add("Sofa lamp", "LIGHT", LIGHT, light(true, Some(40)));
                home.add("Hall light", "LIGHT", ON_OFF, light(false, None));
                home.add("Porch", "LIGHT", LIGHT, light(false, Some(100)));
                home.add("Thermostat", "THERMOSTAT", &["thermostat/set-target-temperature"], heat(67.5, 68.0, "FAHRENHEIT"));
                home.add("Front door sensor", "CONTACT_SENSOR", &[], open(false));
                home.add("Kitchen window", "CONTACT_SENSOR", &[], open(true));
                home.add(
                    "Back door lock",
                    "SMARTLOCK",
                    &["lock/lock", "lock/unlock"],
                    vec![("lock/lock-state", json!({ "value": "LOCKED" }))],
                );
                home.add(
                    "Living room speaker",
                    "SPEAKER",
                    PLAYER,
                    vec![
                        ("speaker/volume", json!({ "value": 30 })),
                        ("speaker/muted", json!({ "value": false })),
                        ("media-player/playback-state", json!({ "value": "PAUSED" })),
                    ],
                );
                home.add(
                    "Vacuum",
                    "ROBOT_VACUUM",
                    VACUUM,
                    vec![("robotic-vacuum-cleaner/operational-state", json!({ "value": "DOCKED" }))],
                );
                home.add("Bedroom sensor", "TEMPERATURE_SENSOR", &[], heat(64.0, 0.0, "FAHRENHEIT").split_off(1));
            }
            2 => {
                for (i, name) in (0..).zip(MANY) {
                    let bright = (i % 4 != 1).then_some(10 + i * 5);
                    home.add(name, "LIGHT", if bright.is_some() { LIGHT } else { ON_OFF }, light(i % 3 == 0, bright));
                }
                home.add("Living room heating", "THERMOSTAT", &["thermostat/set-target-temperature"], heat(20.5, 21.0, "CELSIUS"));
                home.add("Bedroom heating", "THERMOSTAT", &["thermostat/set-target-temperature"], heat(17.0, 18.0, "CELSIUS"));
                home.add(
                    "Front door",
                    "SMARTLOCK",
                    &["lock/lock", "lock/unlock"],
                    vec![("lock/lock-state", json!({ "value": "UNLOCKED" }))],
                );
                home.add("Old plug", "SMARTPLUG", ON_OFF, Vec::new());
                home.add(
                    "TV",
                    "TELEVISION",
                    &[ON_OFF, &PLAYER[..2], &PLAYER[4..5]].concat(),
                    vec![("power/power", json!({ "value": "ON" })), ("speaker/volume", json!({ "value": 12 }))],
                );
            }
            _ => {}
        }
        home
    }

    fn add(&mut self, name: &str, kind: &str, takes: &[&str], says: Vec<(&str, Value)>) {
        let id = format!("dev-{}", self.devices.len() + 1);
        let takes = takes.iter().map(|&m| m.to_owned()).collect();
        self.devices.push(Device { id: id.clone(), name: name.into(), kind: kind.into(), takes });
        let says = says.into_iter().map(|(of, value)| (of.to_owned(), value)).collect();
        self.inner().states.insert(id, says);
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The commands so far: device, message and body.
    #[must_use]
    pub fn told(&self) -> Vec<String> {
        self.inner().told.clone()
    }

    /// What a device of that name says of itself now.
    #[must_use]
    pub fn says(&self, name: &str, of: &str) -> Option<Value> {
        let id = &self.devices.iter().find(|d| d.name == name)?.id;
        self.inner().states.get(id)?.get(of).map(|value| value["value"].clone())
    }
}

/// How a device is after it was told something.
fn after(message: &str, body: &Value) -> Vec<(&'static str, Value)> {
    let value = |value: &str| json!({ "value": value });
    match message {
        "power/turn-on" => vec![("power/power", value("ON"))],
        "power/turn-off" => vec![("power/power", value("OFF"))],
        "brightness/set-brightness" => vec![
            ("brightness/brightness", json!({ "value": body["brightness"] })),
            ("power/power", value(if body["brightness"] == 0 { "OFF" } else { "ON" })),
        ],
        "thermostat/set-target-temperature" => vec![("thermostat/target-setpoint", body["targetSetpoint"].clone())],
        "speaker/set-volume" => vec![("speaker/volume", json!({ "value": body["volume"] }))],
        "speaker/set-mute" => vec![("speaker/muted", json!({ "value": body["mute"] }))],
        "media-player/play" => vec![("media-player/playback-state", value("PLAYING"))],
        "media-player/pause" => vec![("media-player/playback-state", value("PAUSED"))],
        "robotic-vacuum-cleaner/start" => vec![("robotic-vacuum-cleaner/operational-state", value("RUNNING"))],
        "robotic-vacuum-cleaner/pause" => vec![("robotic-vacuum-cleaner/operational-state", value("PAUSED"))],
        "robotic-vacuum-cleaner/return-to-dock" => vec![("robotic-vacuum-cleaner/operational-state", value("RETURNING_TO_DOCK"))],
        "lock/lock" => vec![("lock/lock-state", value("LOCKED"))],
        _ => Vec::new(),
    }
}

impl Home for PretendHome {
    fn devices(&self) -> Reply<Result<Vec<Device>, String>> {
        at_once(Ok(self.devices.clone()))
    }

    fn readings(&self, device: &str) -> Reply<Result<Vec<Reading>, String>> {
        let states = &self.inner().states;
        let says = states.get(device).into_iter().flatten();
        at_once(Ok(says.map(|(of, value)| Reading { of: of.clone(), value: Some(value.clone()), fresh: true }).collect()))
    }

    fn command(&self, device: &str, message: &str, body: Value) -> Reply<Sent> {
        let name = self.devices.iter().find(|d| d.id == device).map_or(device, |d| &d.name);
        let mut inner = self.inner();
        inner.told.push(format!("{name} {message} {body}"));
        if let Some(says) = inner.states.get_mut(device) {
            for (of, value) in after(message, &body) {
                // A device says nothing new of itself: the old plug stays silent.
                says.entry(of.to_owned()).and_modify(|now| *now = value);
            }
        }
        at_once(Sent::Taken)
    }

    fn people(&self) -> Reply<Result<People, String>> {
        at_once(Ok(People::default()))
    }

    fn write(&self, _to: &Person, _text: &str, _media: Option<Media>) -> Reply<Sent> {
        at_once(Sent::Refused("there is nobody here".into()))
    }
}
