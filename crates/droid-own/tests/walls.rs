//! What a script cannot do: take over, go on for ever, draw over the panel, or reach what it is not given.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::HashSet;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droid_apps::Input;
use droid_apps::bench::{Bench, Street};
use droid_apps::devices::DevicesApp;
use droid_apps::home::{Device, Home, Marks, Reading, Reply, Sent};
use droid_apps::look::Scale;
use droid_own::{Asks, OwnApp, Parts, Question, Trial, Wall, allowed, try_out};
use serde_json::{Value, json};

const PANEL: Scale = Scale { width: 1024, height: 576 };

/// An app with one button, `go`, which does `does`.
fn app(does: &str) -> String {
    format!("app = {{ draw(c) {{ c.button('go', 10, 10, 200, 60) }}, press(name) {{ {does} }} }}")
}

/// Clicks `go` and says what became of it.
fn went(does: &str) -> Result<Trial, String> {
    let mut trial = Trial::new(&app(does), 1)?;
    trial.step("click:go")?;
    Ok(trial)
}

/// What an expression is worth to a script, as text.
fn worth(expression: &str) -> String {
    went(&format!("host.save(String({expression}))")).unwrap().saved().unwrap().trim_matches('"').to_owned()
}

#[test]
fn a_script_finds_only_the_language_and_its_host() {
    for name in ["Date", "require", "process", "fetch", "console", "setTimeout", "std", "os", "io", "print", "WebAssembly"] {
        assert_eq!(worth(&format!("typeof {name}")), "undefined", "{name}");
    }
    let names = "now,time,sound,hush,save,load,devices,read,tell,ask";
    assert_eq!(worth("Object.getOwnPropertyNames(host)"), names);
    assert_eq!(worth("(() => { host.tell = 1; return typeof host.tell })()"), "function");
}

#[test]
fn a_script_cannot_import_anything() {
    assert!(Trial::new("import * as os from 'os'; app = {}", 1).is_err());
    // The promise of a module that there is none of is never kept.
    assert!(went("import('os').then(() => host.save('in'))").unwrap().saved().is_none());
}

#[test]
fn what_goes_on_for_ever_or_takes_too_much_is_stopped() {
    for (does, why) in [
        ("for (;;) {}", "longer than 250 ms"),
        ("/(a+)+$/.test('a'.repeat(40) + 'b')", "longer than 250 ms"),
        ("const all = []; for (;;) all.push('x'.repeat(100000) + all.length)", "memory"),
        ("(function deep() { deep() })()", "stack"),
        ("Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0)", ""),
        ("throw new Error('oh no')", "oh no"),
        ("host.read = 1; nothing.here", "nothing"),
    ] {
        let stopped = went(does).err().unwrap_or_else(|| panic!("{does} went on"));
        assert!(stopped.contains(why), "{does}: {stopped}");
    }
}

#[test]
fn a_script_that_does_not_fit_is_refused_with_the_reason() {
    for (source, why) in [
        ("app = {", "app.js"),
        ("let x = 1", "must set app"),
        ("app = { press() {} }", "must set app"),
        ("app = { press() {}, draw(c) { c.nothing() } }", "in draw"),
        ("app = { press() {}, draw(c) { for (let i = 0; i < 1001; i++) c.rect(0, 0, 1, 1, '#ffffff') } }", "1000 parts"),
        ("for (;;) {}", "longer than 1000 ms"),
        ("app = { press() {}, draw() {}, turn() { oops } }", "oops"),
    ] {
        let refused = try_out(source).err().unwrap_or_else(|| panic!("{source} is used"));
        assert!(refused.contains(why), "{source}: {refused}");
    }
}

#[test]
fn nothing_piles_up() {
    let trial = went("for (let i = 0; i < 200; i++) { host.hush(); host.save({ i, x: 'x'.repeat(900) }) }").unwrap();
    assert!(trial.saved().unwrap().starts_with("{\"i\":199,"));
    let notes = went("for (let i = 0; i < 2000; i++) host.sound('beep', 60, 5000)").unwrap();
    assert!(notes.warnings()[0].contains("more than 1000 notes"), "{:?}", notes.warnings());
    assert!(went("host.save('x'.repeat(65536))").err().unwrap().contains("64 KB"));
}

#[test]
fn devices_are_told_only_what_is_allowed_and_only_after_a_click() {
    let lock = "const lock = host.devices().find((d) => d.kind === 'SMARTLOCK');";
    let trial = went(&format!("{lock} host.save([host.tell(lock.id, 'lock/unlock'), host.tell('dev-99', 'power/turn-on')])")).unwrap();
    assert_eq!(trial.saved().unwrap(), r#"["refused: an app cannot send lock/unlock","refused: there is no such device"]"#);
    assert_eq!(trial.home().told(), Vec::<String>::new());

    let source = "const id = () => host.devices().find((d) => d.kind === 'LIGHT').id; const said = {};
        const tell = (when) => { said[when] = host.tell(id(), 'power/turn-off'); host.save(said) };
        tell('load');
        app = { draw(c) { c.button('go', 10, 10, 200, 60) }, press() { for (let i = 0; i < 121; i++) tell('press' + i) },
                turn() { if (host.now() < 1500) tell('early'); if (host.now() > 65000) tell('late') } }";
    let mut trial = Trial::new(source, 1).unwrap();
    trial.step("wait:1000").unwrap();
    trial.step("click:go").unwrap();
    trial.step("wait:65000").unwrap();
    let said: Value = serde_json::from_str(trial.saved().unwrap()).unwrap();
    for when in ["load", "early", "late"] {
        assert_eq!(said[when], "refused: only within a minute after a click", "{when}");
    }
    assert_eq!(said["press119"], "sent");
    assert_eq!(said["press120"], "refused: these are too many commands after one click");
}

#[test]
fn a_question_is_asked_only_by_a_click_and_one_at_a_time() {
    let source = "const said = []; const ask = (q) => { said.push(host.ask(q)); host.save(said) };
        app = { draw(c) { c.button('go', 10, 10, 200, 60) }, press() { ask(''); ask('one'); ask('two') },
                turn() { if (said.length < 1) ask('by itself') }, answer(text) { said.push(text); host.save(said) } }";
    let mut trial = Trial::new(source, 1).unwrap();
    for step in ["click:go", "answer:yes", "click:go", "noanswer"] {
        trial.step(step).unwrap();
    }
    let said: Vec<Option<String>> = serde_json::from_str(trial.saved().unwrap()).unwrap();
    let round = ["refused: a question has 1 to 4000 letters", "asked", "refused: one question at a time"].map(|s| Some(s.to_owned()));
    let right = [
        vec![Some("refused: only when a button was clicked".to_owned())],
        round.to_vec(),
        vec![Some("yes".into())],
        round.to_vec(),
        vec![None],
    ];
    assert_eq!(said, right.concat());
}

/// An app can tell a device whatever its owner's droid can on the Devices tab, and that tab has no more.
#[test]
fn every_button_of_the_devices_tab_sends_what_an_app_may_send() {
    let all = [
        "power/turn-on",
        "power/turn-off",
        "brightness/set-brightness",
        "thermostat/set-target-temperature",
        "media-player/play",
        "media-player/pause",
        "media-player/previous",
        "media-player/next",
        "speaker/set-volume",
        "speaker/set-mute",
        "robotic-vacuum-cleaner/start",
        "robotic-vacuum-cleaner/pause",
        "robotic-vacuum-cleaner/return-to-dock",
        "lock/lock",
        "barrier-control/close",
        "speaker/adjust-volume",
    ];
    let mut sent = HashSet::new();
    // It has other buttons for a speaker that takes steps, and sixteen at most.
    for takes in [&all[..8], &all[8..15], &all[15..]] {
        let street = Arc::new(Street::default());
        let takes = takes.iter().map(|&m| m.to_owned()).collect();
        street.devices(Ok(vec![Device { id: "it".into(), name: "All".into(), kind: "OTHER".into(), takes }]));
        let reading = |of: &str, value: Value| Reading { of: of.into(), value: Some(value), fresh: true };
        street.readings(Ok(vec![
            reading("thermostat/target-setpoint", json!({ "value": 68.0, "scale": "FAHRENHEIT" })),
            reading("speaker/volume", json!({ "value": 30 })),
        ]));
        let mut bench = Bench::new(PANEL, DevicesApp::new(PANEL, Arc::clone(&street) as _, Ok(Marks::default())));
        bench.run_ms(20);
        bench.click("All");
        bench.run_ms(1000);
        for button in bench.names().split_off(3) {
            bench.click(&button);
            street.answer(Sent::Taken);
            bench.run_ms(3000);
        }
        for told in street.told() {
            let [_, message, body] = told.splitn(3, ' ').collect::<Vec<_>>()[..] else { panic!("{told}") };
            let body: Value = serde_json::from_str(body).unwrap();
            assert_eq!(allowed(message, &body), Ok(body.clone()), "{message}");
            sent.insert(message.to_owned());
        }
    }
    assert_eq!(sent.len(), all.len(), "{sent:?}");
}

type Devices = Result<Vec<Device>, String>;

/// A home where nothing is answered until the test does.
#[derive(Default)]
struct Slow {
    devices: Mutex<Vec<Sender<Devices>>>,
    told: Mutex<Vec<(String, Sender<Sent>)>>,
}

impl Slow {
    /// Answers every command. One that had its answer takes no other.
    fn say(&self, sent: Sent) {
        for (_, tell) in self.told.lock().unwrap().iter() {
            let _ = tell.send(sent.clone());
        }
    }
}

impl Home for Slow {
    fn devices(&self) -> Reply<Devices> {
        let (tell, hear) = channel();
        self.devices.lock().unwrap().push(tell);
        hear
    }
    fn readings(&self, _: &str) -> Reply<Result<Vec<Reading>, String>> {
        channel().1
    }
    fn command(&self, device: &str, message: &str, body: Value) -> Reply<Sent> {
        let (tell, hear) = channel();
        self.told.lock().unwrap().push((format!("{device} {message} {body}"), tell));
        hear
    }
    fn people(&self) -> Reply<Result<droid_apps::home::People, String>> {
        channel().1
    }
    fn write(&self, _: &droid_apps::home::Person, _: &str, _: Option<droid_apps::home::Media>) -> Reply<Sent> {
        channel().1
    }
}

impl Asks for Slow {
    fn ask(&self, _: Question) -> Reply<Result<String, String>> {
        channel().1
    }
}

/// The app as a droid has it: the panel does not wait for the script.
fn on_a_droid(source: &str) -> (Bench<OwnApp>, Arc<Slow>) {
    let home = Arc::new(Slow::default());
    let parts = Parts {
        name: "Lamp".into(),
        source: source.into(),
        saved: None,
        home: Arc::clone(&home) as _,
        asks: Arc::clone(&home) as _,
        wall: Arc::new(Wall::default),
    };
    (Bench::new(PANEL, OwnApp::new(PANEL, parts)), home)
}

/// Lets the app's time pass, until `there` or too long.
fn until(bench: &mut Bench<OwnApp>, what: &str, there: impl Fn(&Bench<OwnApp>) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !there(bench) {
        assert!(Instant::now() < deadline, "{what}: {:?}", bench.names());
        bench.turn(true);
        std::thread::yield_now();
    }
}

#[test]
fn the_panel_never_waits_for_a_script_and_goes_on_without_one_that_hangs() {
    // A loop inside the engine, which looks at no clock. Its thread ends with the test's process.
    let (mut bench, home) = on_a_droid(&app("Array.prototype.reverse.call({ length: 1e12 })"));
    bench.turn(true);
    assert!(bench.names().is_empty(), "it waits for the devices");
    home.devices.lock().unwrap().remove(0).send(Ok(Vec::new())).unwrap();
    until(&mut bench, "the app shows", |b| b.names() == ["go"]);
    bench.click("go");
    let begun = Instant::now();
    bench.turn(true);
    let _ = bench.picture();
    assert!(begun.elapsed() < Duration::from_secs(1));
    until(&mut bench, "it is given up", |b| b.app.failed().is_some());
    assert!(bench.app.failed().unwrap().contains("hangs") && bench.names().is_empty(), "there is no starting again");
    assert!(bench.note().contains("Lamp stopped"));
}

#[test]
fn an_app_that_failed_can_be_started_again() {
    let (mut bench, home) = on_a_droid(&app("oops"));
    bench.turn(true);
    home.devices.lock().unwrap().remove(0).send(Err("Port OS did not answer".into())).unwrap();
    until(&mut bench, "it starts without the devices", |b| b.names() == ["go"]);
    bench.click("go");
    until(&mut bench, "it failed", |b| b.names() == ["Start again"]);
    bench.click("Start again");
    until(&mut bench, "it is back", |b| b.names() == ["go"]);
}

#[test]
fn a_slow_home_is_told_the_last_of_what_was_wanted_and_nothing_after_stop() {
    let lamp = |i: usize| Device {
        id: format!("lamp{i}"),
        name: format!("Lamp {i}"),
        kind: "LIGHT".into(),
        takes: ["brightness/set-brightness", "speaker/adjust-volume"].map(String::from).to_vec(),
    };
    let does =
        "for (const b of [10, 20, 30]) for (const d of host.devices()) host.tell(d.id, 'brightness/set-brightness', { brightness: b });
        host.tell('lamp0', 'speaker/adjust-volume', { volumeDelta: 1 }); host.tell('lamp0', 'speaker/adjust-volume', { volumeDelta: 1 })";
    let (mut bench, home) = on_a_droid(&app(does));
    bench.turn(true);
    home.devices.lock().unwrap().remove(0).send(Ok((0..6).map(lamp).collect())).unwrap();
    until(&mut bench, "the app shows", |b| b.names() == ["go"]);
    bench.click("go");
    let told = || home.told.lock().unwrap().len();
    until(&mut bench, "four at once", |_| told() == 4);
    bench.run_ms(1000);
    assert_eq!(told(), 4);
    for _ in 0..8 {
        home.say(Sent::Taken);
        bench.run_ms(40);
    }
    let all: Vec<String> = home.told.lock().unwrap().drain(..).map(|(what, _)| what).collect();
    for i in 0..6 {
        assert_eq!(all.iter().filter(|t| t.starts_with(&format!("lamp{i} brightness"))).count(), 1, "{all:?}");
        assert!(all.contains(&format!("lamp{i} brightness/set-brightness {{\"brightness\":30}}")));
    }
    assert_eq!(all.iter().filter(|t| t.contains("volumeDelta")).count(), 2, "each step counts: {all:?}");

    bench.click("go");
    until(&mut bench, "four more", |_| told() == 4);
    bench.input(Input::Stop);
    home.say(Sent::Refused("The device is offline".into()));
    bench.run_ms(2000);
    assert_eq!(told(), 4);
    assert!(bench.note().contains("was not told brightness/set-brightness. The device is offline"), "{}", bench.note());
}

#[test]
fn the_page_takes_clicks_where_it_shows_its_buttons_on_every_panel() {
    for panel in [Scale { width: 1280, height: 720 }, Scale { width: 640, height: 360 }] {
        let home = Arc::new(Slow::default());
        let parts = Parts {
            name: "Lamp".into(),
            source: "let n = 0; app = { draw(c) { c.button('go', 440, 400, 200, 60, n > 0) }, press() { n++; host.save({ n }) } }".into(),
            saved: None,
            home: Arc::clone(&home) as _,
            asks: Arc::clone(&home) as _,
            wall: Arc::new(Wall::default),
        };
        let mut bench = Bench::new(panel, OwnApp::new(panel, parts));
        bench.turn(true);
        home.devices.lock().unwrap().remove(0).send(Ok(Vec::new())).unwrap();
        until(&mut bench, "the app shows", |b| b.names() == ["go"]);
        bench.click("go");
        let deadline = Instant::now() + Duration::from_secs(20);
        let saved = loop {
            bench.turn(true);
            if let Some(saved) = bench.app.changes() {
                break saved;
            }
            assert!(Instant::now() < deadline);
        };
        assert_eq!(saved, r#"{"n":1}"#);
    }
}
