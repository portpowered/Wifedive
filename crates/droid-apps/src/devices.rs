//! The devices of the owner's home as a tab: a list to pick from, and of the one that is open what it says of
//! itself and what it can be told. What would let somebody in has no button here, and Port OS refuses it.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::app::{App, Host, Input};
use crate::canvas::{Canvas, Hits, Point, Rect, under};
use crate::home::{Device, Found, Home, Marked, Marks, Reading, Reply, Sent, answer, drawable, tell_apart};
use crate::look::{
    GREYED_FILL, GREYED_LABEL, HOME_FILL, LABEL, MACRO_FILL, PRESSED_FILL, PRESSED_LABEL, ROW_BUTTON_FILL, ROW_LABEL, Scale,
};
use crate::pick::{Pick, Picker, SAID, say};
use crate::small;

/// The most devices that are pinned.
pub const MAX_PINNED: usize = 12;
/// A list older than this is asked for again when the tab is opened, and a reading older than this is not of now.
const OLD: Duration = Duration::from_mins(1);
/// How long a device has to do what it was told before it is asked how it is.
const SETTLE: Duration = Duration::from_secs(2);
/// How long after a device is opened a click on what it can do is still one of a double click on the list.
const DOUBLE: Duration = Duration::from_millis(500);
/// In design pixels, as all here.
const BACK: Rect = (12, 8, 220, 44);
const REFRESH: Rect = (242, 8, 160, 44);
const PIN: Rect = (412, 8, 160, 44);
const NAME: Point = (12, 66);
const READINGS: Rect = (12, 104, 820, 190);
const BUTTON: Rect = (12, 304, 196, 50);
const BUTTON_STEP: Point = (208, 60);
const COLUMNS: usize = 4;
const MOST_BUTTONS: usize = 16;
/// What only the owner may do.
const REFUSED: [&str; 8] = [
    "lock/unlock",
    "barrier-control/open",
    "barrier-control/go-to-position",
    "window-covering/",
    "security-panel/disarm",
    "alarm/silence-alarm",
    "security-pin/",
    "scene/",
];

/// Something the open device can be told.
#[derive(Clone, Debug, PartialEq)]
struct Control {
    label: String,
    message: &'static str,
    /// `None` while it takes a reading of now that there is none of.
    body: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
enum Button {
    Pick(Pick),
    Back,
    Refresh,
    Pin,
    Tell(Control),
}

struct Open {
    device: Device,
    readings: Vec<Reading>,
    /// Why there are none, or none newer.
    why: Option<String>,
    since: Duration,
    /// When the readings came.
    heard: Duration,
    asked: Option<Reply<Result<Vec<Reading>, String>>>,
    told: Option<(String, Reply<Sent>)>,
    /// When it is to be asked how it is.
    ask_at: Option<Duration>,
}

pub struct DevicesApp {
    scale: Scale,
    home: Arc<dyn Home>,
    pinned: Marked,
    picker: Picker,
    /// By name, the pinned ones first.
    devices: Vec<Device>,
    asked: Option<Reply<Result<Vec<Device>, String>>>,
    /// When the list came.
    came: Option<Duration>,
    open: Option<Open>,
    said: String,
}

impl DevicesApp {
    #[must_use]
    pub fn new(scale: Scale, home: Arc<dyn Home>, pinned: Found) -> DevicesApp {
        DevicesApp {
            scale,
            home,
            pinned: Marked::new(pinned),
            picker: Picker::default(),
            devices: Vec::new(),
            asked: None,
            came: None,
            open: None,
            said: String::new(),
        }
    }

    /// The pinned devices, if they have changed since the last time.
    pub fn changes(&mut self) -> Option<Marks> {
        self.pinned.changes()
    }

    /// They could not be written where they are kept: they are still to be.
    pub fn unsaved(&mut self) {
        self.pinned.unsaved();
    }

    fn sort(&mut self) {
        let DevicesApp { devices, pinned, .. } = self;
        devices.sort_by_cached_key(|d| (pinned.place(&d.id), d.name.to_lowercase(), d.id.clone()));
    }

    fn names(&self) -> Vec<String> {
        let kind = |d: &Device| d.kind.to_lowercase().replace('_', " ");
        self.devices.iter().map(|d| format!("{}{} - {}", if self.pinned.has(&d.id) { "*" } else { "" }, d.name, kind(d))).collect()
    }

    fn paint(&self, canvas: &mut Canvas<'_>) -> Hits<Button> {
        let s = self.scale;
        let Some(open) = &self.open else {
            let names = self.names();
            let hits = self.picker.draw(s, canvas, &names, "Type a part of a name, such as kitchen");
            let said = match self.asked {
                Some(_) if names.is_empty() => "Asking for your devices...",
                None if names.is_empty() && self.said.is_empty() && self.came.is_some() => "There are no devices",
                _ if !names.is_empty() && self.picker.found(&names).is_empty() => "No device has that name",
                _ => &self.said,
            };
            say(s, canvas, SAID, LABEL, said);
            return hits.into_iter().map(|(r, pick)| (r, Button::Pick(pick))).collect();
        };
        let mut hits = Hits::new();
        let mut button = |canvas: &mut Canvas<'_>, r: Rect, label: &str, colors, what: Button| {
            let r = s.rect(r);
            s.button(canvas, r, label, colors);
            hits.push((r, what));
        };
        let pinned = self.pinned.has(&open.device.id);
        let (grey, lit) = ((GREYED_FILL, GREYED_LABEL), (PRESSED_FILL, PRESSED_LABEL));
        let busy = open.told.is_some();
        button(canvas, BACK, "< All devices", if busy { grey } else { (ROW_BUTTON_FILL, LABEL) }, Button::Back);
        button(canvas, REFRESH, "Refresh", if open.asked.is_some() { grey } else { (ROW_BUTTON_FILL, LABEL) }, Button::Refresh);
        button(canvas, PIN, if pinned { "*Pinned" } else { "Pin" }, if pinned { lit } else { (ROW_BUTTON_FILL, LABEL) }, Button::Pin);
        canvas.text_within((s.x(NAME.0), s.y(NAME.1)), s.x(820), s.text(3), LABEL, &open.device.name);
        let state = match &open.why {
            None if open.readings.is_empty() => "The device says nothing of itself".to_owned(),
            None => described(&open.readings),
            Some(why) if open.readings.is_empty() => why.clone(),
            Some(why) => format!("{why}. Before that: {}", described(&open.readings)),
        };
        say(s, canvas, READINGS, ROW_LABEL, &state);
        for (i, control) in controls(open).into_iter().enumerate().take(MOST_BUTTONS) {
            let (x, y, w, h) = BUTTON;
            let r = (x + small(i % COLUMNS) * BUTTON_STEP.0, y + small(i / COLUMNS) * BUTTON_STEP.1, w, h);
            let fill = if control.message.starts_with("robotic") { HOME_FILL } else { MACRO_FILL };
            let label = control.label.clone();
            button(canvas, r, &label, if busy || control.body.is_none() { grey } else { (fill, LABEL) }, Button::Tell(control));
        }
        say(s, canvas, SAID, LABEL, &self.said);
        hits
    }

    fn ask_devices(&mut self) {
        if self.asked.is_none() {
            self.asked = Some(self.home.devices());
        }
    }

    fn open(&mut self, device: Device, since: Duration) {
        self.said = if device.takes.iter().any(|m| REFUSED.iter().any(|refused| m.starts_with(refused))) {
            "Opening, unlocking and disarming: only your owner can do this".to_owned()
        } else {
            String::new()
        };
        let asked = Some(self.home.readings(&device.id));
        self.open = Some(Open {
            device,
            readings: Vec::new(),
            why: Some("Asking the device...".into()),
            since,
            heard: since,
            asked,
            told: None,
            ask_at: None,
        });
    }

    fn click(&mut self, button: Button, host: &Host) {
        match (button, &mut self.open) {
            (Button::Pick(Pick::Row(row)), _) => {
                if let Some(device) = self.picker.at(&self.picker.found(&self.names()), row).map(|i| self.devices[i].clone()) {
                    self.open(device, host.clock.now());
                }
            }
            (Button::Pick(pick), _) => {
                let found = self.picker.found(&self.names()).len();
                self.picker.turn(pick, found);
            }
            (Button::Back, Some(Open { told: Some((label, _)), .. })) => self.said = format!("{label}: wait for the answer first"),
            (Button::Back, _) => {
                self.open = None;
                self.said.clear();
            }
            (Button::Refresh, Some(open)) if open.asked.is_none() => open.asked = Some(self.home.readings(&open.device.id)),
            (Button::Pin, Some(open)) => {
                let id = &open.device.id;
                if self.pinned.has(id) {
                    self.pinned.remove(id);
                } else if !self.pinned.add(id, MAX_PINNED) {
                    self.said = format!("{MAX_PINNED} devices are pinned. Unpin one first");
                }
                self.sort();
            }
            (Button::Tell(control), Some(open)) if open.told.is_none() && host.clock.now() >= open.since + DOUBLE => {
                let Some(body) = control.body else {
                    self.said = format!("{}: it is not known what the device is at now. Click Refresh first", control.label);
                    return;
                };
                host.report.input(format!("{}: {}", open.device.name, control.label));
                self.said = format!("{}: sending", control.label);
                open.told = Some((control.label, self.home.command(&open.device.id, control.message, body)));
                // They are of before it.
                open.readings.iter_mut().for_each(|r| r.fresh = false);
                open.asked = None;
            }
            _ => {}
        }
    }

    /// Takes what the open device answered, and asks it again when that is due.
    fn hear(&mut self, now: Duration) {
        let Some(open) = &mut self.open else { return };
        match answer(&mut open.asked) {
            Some(Some(Ok(readings))) => {
                open.why = None;
                open.heard = now;
                open.readings = readings;
            }
            Some(failed) => {
                let why = failed.and_then(Result::err).unwrap_or_else(|| "nobody answered".into());
                open.why = Some(format!("The device could not be asked how it is: {why}"));
                open.readings.iter_mut().for_each(|r| r.fresh = false);
            }
            None => {}
        }
        if now >= open.heard + OLD {
            open.readings.iter_mut().for_each(|r| r.fresh = false);
        }
        if let Some((label, waiting)) = open.told.take() {
            let mut waiting = Some(waiting);
            match answer(&mut waiting) {
                None => open.told = waiting.map(|waiting| (label, waiting)),
                Some(sent) => {
                    self.said = match sent.unwrap_or(Sent::Unknown) {
                        Sent::Taken => format!("{label}: accepted"),
                        Sent::Refused(why) => format!("{label}: not done. {why}"),
                        Sent::Unknown => format!("{label}: may have been done. Look at the device before you try again"),
                    };
                    open.ask_at = Some(now + SETTLE);
                }
            }
        }
        if open.asked.is_none() && open.ask_at.is_some_and(|at| at <= now) {
            open.ask_at = None;
            open.asked = Some(self.home.readings(&open.device.id));
        }
    }
}

impl App for DevicesApp {
    fn guide(&self) -> &'static str {
        "Devices: what your owner has at home, such as lights and speakers. Type a part of a name, click the device, then what it is to do; \
Pin keeps it on top. Accepted means that it was told, not that it is done: the lines above the buttons say how it is. You cannot \
unlock or open doors or disarm an alarm. Use a device only when your owner's instructions or a person ask for it."
    }

    fn draw(&self, canvas: &mut Canvas<'_>) -> Hits<String> {
        let names = self.names();
        let found = self.picker.found(&names);
        let name = |button| match button {
            Button::Pick(Pick::Row(row)) => self.picker.at(&found, row).map_or_else(String::new, |i| self.devices[i].name.clone()),
            Button::Pick(Pick::Previous) => "<".to_owned(),
            Button::Pick(Pick::Next) => ">".to_owned(),
            Button::Pick(Pick::Clear) => "Clear".to_owned(),
            Button::Back => "All devices".to_owned(),
            Button::Refresh => "Refresh".to_owned(),
            Button::Pin => "Pin".to_owned(),
            Button::Tell(control) => control.label,
        };
        self.paint(canvas).into_iter().map(|(r, b)| (r, name(b))).collect()
    }

    fn input(&mut self, input: Input<'_>, host: &Host) {
        match input {
            Input::Open if self.asked.is_none() && self.came.is_none_or(|came| host.clock.now() >= came + OLD) => self.ask_devices(),
            Input::Down(p) => {
                if let Some(button) = under(p, |canvas| self.paint(canvas)) {
                    self.click(button, host);
                }
            }
            Input::Key(c, true) => self.input(Input::Text(c.encode_utf8(&mut [0; 4])), host),
            // Enter takes the only one that is left.
            Input::Text(text) if self.open.is_none() && self.picker.write(text) && self.picker.found(&self.names()).len() == 1 => {
                self.click(Button::Pick(Pick::Row(0)), host);
            }
            _ => {}
        }
    }

    fn tick(&mut self, host: &Host) {
        match answer(&mut self.asked) {
            Some(Some(Ok(devices))) => {
                self.devices = devices;
                for device in &mut self.devices {
                    device.name = drawable(&device.name).unwrap_or_else(|| "A name in other letters".into());
                }
                tell_apart(self.devices.iter_mut().map(|d| &mut d.name));
                self.came = Some(host.clock.now());
                self.sort();
                if self.open.is_none() {
                    self.said.clear();
                }
            }
            Some(why) => {
                let why = why.and_then(Result::err).unwrap_or_else(|| "nobody answered".into());
                self.said = format!("Your devices could not be read: {why}. Open the tab again to retry");
            }
            None => {}
        }
        self.hear(host.clock.now());
    }
}

/// The value of `of` among the readings, unless it is an old one.
fn value_now<'a>(readings: &'a [Reading], of: &str) -> Option<&'a Value> {
    readings.iter().find(|r| r.of == of && r.fresh)?.value.as_ref()
}

/// What the readings say, in words for the agent.
fn described(readings: &[Reading]) -> String {
    let words = |of: &str| {
        let (namespace, name) = of.split_once('/').unwrap_or(("", of));
        let whole = if name.contains(namespace) || namespace.contains(name) { name.to_owned() } else { format!("{namespace} {name}") };
        whole.replace('-', " ")
    };
    let known = |value: &Value| {
        let text = match &value["value"] {
            Value::String(text) => drawable(&text.replace('_', " "))?,
            Value::Number(n) => format!("{n}"),
            Value::Bool(yes) => if *yes { "yes" } else { "no" }.to_owned(),
            _ => return None,
        };
        let unit = match value["scale"].as_str() {
            Some("CELSIUS") => " C",
            Some("FAHRENHEIT") => " F",
            _ => "",
        };
        Some(format!("{text}{unit}"))
    };
    let line = |r: &Reading| match &r.value {
        None => Some(format!("{}: not known", words(&r.of))),
        Some(value) => Some(format!("{}: {}{}", words(&r.of), known(value)?, if r.fresh { "" } else { " (last known)" })),
    };
    readings.iter().filter_map(line).collect::<Vec<_>>().join("  \u{b7}  ")
}

/// What the open device can be told, as far as this tab has buttons for it. They stay where they are whatever it says of
/// itself: a droid clicks where it saw them.
fn controls(open: &Open) -> Vec<Control> {
    let takes = |message: &str| open.device.takes.iter().any(|m| m == message);
    let mut found = Vec::new();
    let mut add = |label: &str, message: &'static str, body: Option<Value>| {
        if takes(message) {
            found.push(Control { label: label.to_owned(), message, body });
        }
    };
    add("Turn on", "power/turn-on", Some(json!({})));
    add("Turn off", "power/turn-off", Some(json!({})));
    for percent in [20, 50, 100] {
        add(&format!("Light {percent}%"), "brightness/set-brightness", Some(json!({ "brightness": percent })));
    }
    let target = value_now(&open.readings, "thermostat/target-setpoint").and_then(|t| Some((t["value"].as_f64()?, t["scale"].as_str()?)));
    for (label, by) in [("Cooler", -1.0), ("Warmer", 1.0)] {
        let to = target.map(|(now, scale)| json!({ "targetSetpoint": { "value": now + by, "scale": scale } }));
        add(label, "thermostat/set-target-temperature", to);
    }
    add("Play", "media-player/play", Some(json!({})));
    add("Pause", "media-player/pause", Some(json!({})));
    add("Previous", "media-player/previous", Some(json!({})));
    add("Next", "media-player/next", Some(json!({})));
    let volume = value_now(&open.readings, "speaker/volume").and_then(|v| v["value"].as_f64());
    for (label, by) in [("Quieter", -10.0), ("Louder", 10.0)] {
        if takes("speaker/adjust-volume") {
            add(label, "speaker/adjust-volume", Some(json!({ "volumeDelta": by })));
        } else {
            add(label, "speaker/set-volume", volume.map(|now: f64| json!({ "volume": (now + by).clamp(0.0, 100.0) })));
        }
    }
    if !takes("speaker/adjust-volume") {
        add("Volume 30%", "speaker/set-volume", Some(json!({ "volume": 30 })));
    }
    add("Mute", "speaker/set-mute", Some(json!({ "mute": true })));
    add("Unmute", "speaker/set-mute", Some(json!({ "mute": false })));
    add("Clean", "robotic-vacuum-cleaner/start", Some(json!({})));
    add("Pause clean", "robotic-vacuum-cleaner/pause", Some(json!({})));
    add("Go to dock", "robotic-vacuum-cleaner/return-to-dock", Some(json!({})));
    add("Lock", "lock/lock", Some(json!({})));
    add("Close", "barrier-control/close", Some(json!({})));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{Bench, Street};

    const PANEL: Scale = Scale { width: 1024, height: 576 };

    fn device(name: &str, kind: &str, takes: &[&str]) -> Device {
        Device { id: format!("id of {name}"), name: name.into(), kind: kind.into(), takes: takes.iter().map(|&m| m.into()).collect() }
    }

    fn reading(of: &str, value: Value) -> Reading {
        Reading { of: of.into(), value: Some(value), fresh: true }
    }

    fn tab(devices: Vec<Device>) -> (Bench<DevicesApp>, Arc<Street>) {
        let street = Arc::new(Street::default());
        street.devices(Ok(devices));
        let mut bench = Bench::new(PANEL, DevicesApp::new(PANEL, Arc::clone(&street) as _, Ok(Marks::default())));
        bench.run_ms(20);
        (bench, street)
    }

    #[test]
    fn a_device_is_found_by_name_told_something_and_asked_how_it_is_once() {
        let lamp = device("Kitchen lamp", "LIGHT", &["power/turn-on", "power/turn-off", "brightness/set-brightness"]);
        let (mut b, street) = tab(vec![device("Hall lamp", "LIGHT", &["power/turn-on"]), lamp]);
        assert_eq!(b.names(), ["Clear", "Hall lamp", "Kitchen lamp"]);
        b.text("LAMP kit");
        assert_eq!(b.names(), ["Clear", "Kitchen lamp"]);
        street.readings(Ok(vec![reading("power/power", json!({ "value": "OFF" }))]));
        b.text("\n");
        b.run_ms(20);
        b.click("Turn on");
        assert!(street.told().is_empty(), "the second click of a double click on the list");
        b.run_ms(600);
        assert_eq!(b.names(), ["All devices", "Refresh", "Pin", "Turn on", "Turn off", "Light 20%", "Light 50%", "Light 100%"]);
        b.click("Turn on");
        assert_eq!(b.app.said, "Turn on: sending");
        b.click("Turn off");
        assert_eq!(street.told(), ["id of Kitchen lamp power/turn-on {}"], "one at a time");
        b.click("All devices");
        assert_eq!(b.app.said, "Turn on: wait for the answer first");
        street.answer(Sent::Taken);
        b.run_ms(20);
        assert_eq!(b.app.said, "Turn on: accepted");
        let asked = street.asked();
        b.run_ms(5000);
        assert_eq!(street.asked(), asked + 1);
        assert_eq!(b.rows("input"), ["Kitchen lamp: Turn on"]);
    }

    #[test]
    fn what_was_refused_or_is_not_known_is_said_and_never_sent_again() {
        let (mut b, street) = tab(vec![device("Plug", "SMARTPLUG", &["power/turn-on"])]);
        b.click("Plug");
        b.run_ms(600);
        for (sent, said) in [
            (Some(Sent::Refused("The device is offline".into())), "Turn on: not done. The device is offline"),
            (Some(Sent::Unknown), "Turn on: may have been done. Look at the device before you try again"),
            (None, "Turn on: may have been done. Look at the device before you try again"),
        ] {
            b.click("Turn on");
            match sent {
                Some(sent) => street.answer(sent),
                None => street.vanish(),
            }
            b.run_ms(20);
            assert_eq!(b.app.said, said);
        }
        b.run_ms(20_000);
        assert_eq!(street.told().len(), 3);
    }

    #[test]
    fn nothing_that_lets_somebody_in_has_a_button() {
        let all = ["lock/lock", "lock/unlock", "barrier-control/open", "barrier-control/close", "security-panel/disarm", "scene/activate"];
        let (mut b, _) = tab(vec![device("Front door", "SMARTLOCK", &all)]);
        b.click("Front door");
        assert_eq!(b.names(), ["All devices", "Refresh", "Pin", "Lock", "Close"]);
        assert!(b.app.said.contains("only your owner"));
    }

    #[test]
    fn a_thermostat_and_a_speaker_change_from_what_they_are_at() {
        let messages = ["thermostat/set-target-temperature", "speaker/set-volume"];
        let (mut b, street) = tab(vec![device("Both", "OTHER", &messages)]);
        b.click("Both");
        b.run_ms(20);
        b.run_ms(600);
        let names = b.names();
        assert_eq!(names, ["All devices", "Refresh", "Pin", "Cooler", "Warmer", "Quieter", "Louder", "Volume 30%"]);
        b.click("Louder");
        assert!(street.told().is_empty() && b.app.said.contains("not known"), "from what?");
        street.readings(Ok(vec![
            reading("thermostat/target-setpoint", json!({ "value": 68.0, "scale": "FAHRENHEIT" })),
            reading("speaker/volume", json!({ "value": 95 })),
        ]));
        b.click("Refresh");
        b.run_ms(20);
        assert_eq!(b.names(), names, "no button moves when the readings come");
        for button in ["Warmer", "Louder"] {
            b.click(button);
            assert!(b.app.open.as_ref().unwrap().readings.iter().all(|r| !r.fresh), "it may be different now");
            street.answer(Sent::Taken);
            b.run_ms(3000);
        }
        b.click("Refresh");
        b.run_ms(20);
        let fresh = |b: &Bench<DevicesApp>| b.app.open.as_ref().unwrap().readings.iter().all(|r| r.fresh);
        assert!(fresh(&b));
        b.run_ms(60_000);
        assert!(!fresh(&b), "a minute later nobody knows");
        street.readings(Err("it is offline".into()));
        b.click("Refresh");
        b.run_ms(20);
        b.run_ms(20);
        let open = b.app.open.as_ref().unwrap();
        assert!(open.why.as_ref().unwrap().contains("offline") && open.readings.iter().all(|r| !r.fresh));
        assert_eq!(
            street.told(),
            [
                r#"id of Both thermostat/set-target-temperature {"targetSetpoint":{"scale":"FAHRENHEIT","value":69.0}}"#,
                r#"id of Both speaker/set-volume {"volume":100.0}"#
            ]
        );
    }

    #[test]
    fn readings_say_what_is_old_and_what_is_not_known() {
        let old = Reading { fresh: false, ..reading("temperature-sensor/temperature", json!({ "value": 21.5, "scale": "CELSIUS" })) };
        let unknown = Reading { of: "power/power".into(), value: None, fresh: true };
        let state = reading("robotic-vacuum-cleaner/operational-state", json!({ "value": "RETURNING_TO_DOCK" }));
        assert_eq!(
            described(&[old, unknown, state]),
            "temperature: 21.5 C (last known)  \u{b7}  power: not known  \u{b7}  robotic vacuum cleaner operational state: RETURNING TO DOCK"
        );
    }

    #[test]
    fn a_pinned_device_comes_first_and_is_kept() {
        let (mut b, _) = tab((0..20).map(|i| device(&format!("Lamp {i:02}"), "LIGHT", &[])).collect());
        b.click(">");
        b.click(">");
        b.click("Lamp 19");
        b.click("Pin");
        assert_eq!(b.app.changes().unwrap().marked, ["id of Lamp 19"]);
        assert_eq!(b.app.changes(), None);
        b.click("All devices");
        b.click("Clear");
        assert_eq!(b.names()[1], "Lamp 19");
        b.app.unsaved();
        assert!(b.app.changes().is_some());
    }

    #[test]
    fn a_list_that_cannot_be_read_is_asked_for_again_when_the_tab_is_opened() {
        let (mut b, street) = tab(Vec::new());
        b.run_ms(60_000);
        street.devices(Err("Port OS did not answer".into()));
        b.input(Input::Open);
        b.run_ms(20);
        assert!(b.app.said.contains("Port OS did not answer"));
        street.devices(Ok(vec![device("Fan", "FAN", &[])]));
        b.input(Input::Open);
        b.run_ms(20);
        assert_eq!((b.names(), b.app.said.as_str()), (vec!["Clear".to_owned(), "Fan".to_owned()], ""));
    }
}
