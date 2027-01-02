//! The tab of the droid's own apps, clicked and typed on as a model does, with a maker that the test plays.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droid_apps::Input;
use droid_apps::bench::{Bench, Street};
use droid_apps::home::{Device, Home, Reply};
use droid_apps::look::Scale;
use droid_own::{Answer, Asks, Built, Change, Found, Given, Kept, LONGEST_REQUEST, Maker, MyApps, Order, Question, Shelf, Site, Version};
use time::OffsetDateTime;

const PANEL: Scale = Scale { width: 1024, height: 576 };

/// An app that counts its clicks and keeps how many, with its name on its button.
const COUNTER: &str = "let n = host.load() || 0; app = { draw(c) { c.button('BTN', 10, 10, 200, 60); c.text(10, 100, 3, '#ffffff', 'n ' + n) }, \
press() { host.save(++n) } }";

#[derive(Default)]
struct Test {
    orders: Mutex<Vec<(Order, Option<Site>)>>,
    asked: Mutex<Vec<(String, Sender<Answer>)>>,
}

impl Asks for Test {
    fn ask(&self, question: Question) -> Reply<Answer> {
        let (tell, hear) = channel();
        self.asked.lock().unwrap().push((question.text, tell));
        hear
    }
}

impl Maker for Test {
    fn make(&self, order: Order, site: Site) {
        self.orders.lock().unwrap().push((order, Some(site)));
    }
}

struct Rig {
    bench: Bench<MyApps>,
    maker: Arc<Test>,
    shelf: Sender<Result<Shelf, String>>,
}

fn rig(home: Option<Arc<dyn Home>>) -> Rig {
    let maker = Arc::<Test>::default();
    let (shelf, found): (_, Found) = channel();
    let given = Given {
        found,
        maker: Arc::clone(&maker) as _,
        home,
        now: Arc::new(|| OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap()),
    };
    Rig { bench: Bench::new(PANEL, MyApps::new(PANEL, given)), maker, shelf }
}

/// One whose apps have been read.
fn with(shelf: Shelf) -> Rig {
    let mut rig = rig(None);
    rig.shelf.send(Ok(shelf)).unwrap();
    rig.bench.run_ms(1000);
    rig
}

impl Rig {
    /// Lets the script's thread work, which the bench's clock does not wait for.
    fn until(&mut self, what: &str, mut is: impl FnMut(&mut Bench<MyApps>) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !is(&mut self.bench) {
            assert!(Instant::now() < deadline, "no {what}: {:?}, {:?}", self.bench.names(), self.bench.note());
            self.bench.run_ms(40);
            std::thread::sleep(Duration::from_millis(1)); // a poll interval inside a deadline loop
        }
    }

    fn click(&mut self, name: &str) {
        self.until(name, |bench| bench.place(name).is_some());
        self.bench.run_ms(600);
        self.bench.click(name);
    }

    fn order(&mut self, button: &str, text: &str) {
        self.click(button);
        self.bench.text(text);
        self.click("Build");
    }

    fn made(&mut self, result: Result<(&str, &str), &str>) {
        let site = self.maker.orders.lock().unwrap().last_mut().unwrap().1.take().unwrap();
        site.done(result.map(|(name, source)| Built { name: name.into(), source: source.into() }).map_err(str::to_owned));
        self.bench.run_ms(40);
    }

    fn last_order(&self) -> Order {
        self.maker.orders.lock().unwrap().last().unwrap().0.clone()
    }

    fn changes(&mut self) -> Vec<Change> {
        self.bench.app.changes(true)
    }
}

/// What changes leave behind, as the program would write them.
fn written(shelf: &mut Shelf, changes: Vec<Change>) {
    for change in changes {
        match change {
            Change::Version { folder, number, version } => {
                if !shelf.apps.iter().any(|app| app.folder == folder) {
                    shelf.apps.push(Kept { folder: folder.clone(), ..Kept::default() });
                }
                shelf.apps.iter_mut().find(|app| app.folder == folder).unwrap().versions.insert(number, version);
            }
            Change::Undo { folder, number } => {
                shelf.apps.iter_mut().find(|app| app.folder == folder).unwrap().versions.remove(&number);
            }
            Change::Data { folder, text } => shelf.apps.iter_mut().find(|app| app.folder == folder).unwrap().data = Some(text),
            Change::Delete { folder } => shelf.apps.retain(|app| app.folder != folder),
            Change::Uses(uses) => shelf.uses = uses,
        }
    }
}

fn counter(button: &str) -> String {
    COUNTER.replace("BTN", button)
}

fn numbers(shelf: &Shelf) -> Vec<(&str, Vec<u32>)> {
    shelf.apps.iter().map(|app| (app.folder.as_str(), app.versions.keys().copied().collect())).collect()
}

#[test]
fn an_app_is_ordered_opened_changed_undone_and_kept() {
    let mut shelf = Shelf::default();
    let mut rig = with(Shelf::default());
    rig.order("New app", "a counter");
    assert_eq!(rig.last_order(), Order { request: "a counter".into(), present: None });
    assert!(rig.bench.app.making());
    rig.made(Ok(("My Counter", &counter("More"))));
    assert!(!rig.bench.app.making());
    // The droid waited on the list, so it is opened.
    rig.click("More");
    rig.click("More");
    rig.until("the clicks to be kept", |bench| {
        written(&mut shelf, bench.app.changes(true));
        shelf.apps.first().is_some_and(|app| app.data.as_deref() == Some("2"))
    });
    assert_eq!(numbers(&shelf), [("0001-my-counter", vec![1])]);

    // While it is changed it goes on, and the next version begins with what it keeps by then.
    rig.order("Change it", "a bigger button");
    let order = rig.last_order();
    assert_eq!(order.present.unwrap().saved.as_deref(), Some("2"));
    rig.click("More");
    rig.until("the third click", |bench| {
        written(&mut shelf, bench.app.changes(true));
        shelf.apps[0].data.as_deref() == Some("3")
    });
    rig.made(Ok(("My Counter", &counter("BIG"))));
    rig.click("BIG");
    rig.until("the fourth click", |bench| {
        written(&mut shelf, bench.app.changes(true));
        shelf.apps[0].data.as_deref() == Some("4")
    });
    assert_eq!(numbers(&shelf), [("0001-my-counter", vec![1, 2])]);

    // Another session finds both.
    let mut rig = with(shelf.clone());
    rig.click("My Counter");
    rig.click("BIG");
    rig.until("the fifth click", |bench| {
        written(&mut shelf, bench.app.changes(true));
        shelf.apps[0].data.as_deref() == Some("5")
    });
    rig.click("Undo change");
    rig.click("More");
    rig.until("the sixth click", |bench| {
        written(&mut shelf, bench.app.changes(true));
        shelf.apps[0].data.as_deref() == Some("6")
    });
    assert_eq!(numbers(&shelf), [("0001-my-counter", vec![1])]);

    rig.click("Delete app");
    assert!(rig.changes().is_empty(), "the first click only asks");
    rig.click("Delete app");
    written(&mut shelf, rig.changes());
    assert!(shelf.apps.is_empty() && rig.bench.place("My Counter").is_none());
}

#[test]
fn a_version_that_does_not_start_leaves_the_one_before_running() {
    let mut rig = with(Shelf::default());
    rig.order("New app", "a counter");
    rig.made(Ok(("Counter", &counter("More"))));
    rig.click("More");
    rig.until("the click to be kept", |bench| bench.app.changes(true).iter().any(|c| matches!(c, Change::Data { .. })));
    rig.order("Change it", "break it");
    rig.made(Ok(("Counter", "if (host.load()) throw new Error('old data'); app = { draw() {}, press() {} }")));
    rig.until("the reason", |bench| bench.note().contains("old data"));
    assert!(rig.changes().iter().all(|c| !matches!(c, Change::Version { number: 2, .. })));
    rig.click("More");
    // What was asked for is there to be asked again, with why it was not done.
    rig.click("Change it");
    rig.click("Build");
    assert_eq!(rig.last_order().request, "break it");
}

#[test]
fn what_cannot_be_made_says_why_and_can_be_tried_again() {
    let mut rig = with(Shelf::default());
    rig.order("New app", "");
    rig.bench.text(&"x".repeat(LONGEST_REQUEST + 5));
    rig.click("Build");
    assert!(rig.maker.orders.lock().unwrap().is_empty(), "nothing or too much was ordered");
    rig.bench.text("\u{8}\u{8}\u{8}\u{8}\u{8}");
    rig.click("Build");
    rig.made(Err("the plan is used up"));
    assert!(rig.bench.note().contains("the plan is used up"));
    rig.click("Try again");
    assert_eq!(rig.last_order().request.len(), LONGEST_REQUEST);
    rig.click("Stop building");
    let called_off = rig.maker.orders.lock().unwrap().last().unwrap().1.as_ref().unwrap().called_off();
    assert!(called_off && !rig.bench.app.making());
    rig.click("Try again");
    // A maker that goes away has made nothing.
    rig.maker.orders.lock().unwrap().last_mut().unwrap().1.take();
    rig.until("the end of it", |bench| !bench.app.making() && bench.place("Try again").is_some());
}

#[test]
fn nothing_is_made_or_written_when_the_apps_cannot_be_read() {
    let mut rig = rig(None);
    rig.bench.run_ms(1000);
    assert!(rig.bench.place("New app").is_none(), "before they are read");
    rig.shelf.send(Err("the folder is away".into())).unwrap();
    rig.bench.run_ms(1000);
    assert!(rig.bench.place("New app").is_none() && rig.changes().is_empty());
}

#[test]
fn what_could_not_be_written_is_written_later_unless_it_is_gone() {
    let mut rig = with(Shelf::default());
    rig.order("New app", "a counter");
    rig.made(Ok(("Counter", &counter("More"))));
    let changes = rig.bench.app.changes(false);
    assert!(matches!(&changes[..], [Change::Version { number: 1, .. }, Change::Uses(_)]), "{changes:?}");
    for change in changes {
        rig.bench.app.unwritten(change);
    }
    assert!(rig.bench.app.changes(false).iter().all(|c| matches!(c, Change::Uses(_))), "not again at once");
    let later = rig.changes();
    assert!(matches!(&later[..], [Change::Version { number: 1, .. }]), "{later:?}");
    rig.click("Delete app");
    rig.click("Delete app");
    let gone = rig.changes();
    assert_eq!(gone, [Change::Delete { folder: "0001-counter".into() }]);
    for change in later.into_iter().chain(gone.clone()) {
        rig.bench.app.unwritten(change);
    }
    assert_eq!(rig.changes(), gone, "what was deleted does not come back");
}

/// An app that says how many devices there are, and asks.
const LOOKS: &str = "let said = ''; app = { draw(c) { c.button('d' + host.devices().length, 10, 10, 200, 60); c.button('a' + said, 10, 100, 200, 60) }, \
press() { host.ask('how many?') }, answer(t) { said = String(t) } }";

fn looks() -> Shelf {
    let text = serde_json::json!({ "formatVersion": 1, "name": "Looks", "request": "", "source": LOOKS, "madeAt": "" }).to_string();
    let versions = BTreeMap::from([(1, Version::read(text.as_bytes()).unwrap())]);
    Shelf { apps: vec![Kept { folder: "0003-looks".into(), versions, data: None }], ..Shelf::default() }
}

#[test]
fn an_app_sees_devices_only_when_they_are_on_and_its_questions_are_counted() {
    let street = Street::default();
    street.devices(Ok(vec![Device { id: "1".into(), name: "Lamp".into(), ..Device::default() }]));
    let mut on = rig(Some(Arc::new(street)));
    on.shelf.send(Ok(looks())).unwrap();
    on.bench.run_ms(1000);
    on.click("Looks");
    on.click("d1");

    let mut off = with(looks());
    off.click("Looks");
    for i in 0..60 {
        off.click("d0");
        off.until("the question", |_| true);
        let deadline = Instant::now() + Duration::from_secs(20);
        while off.maker.asked.lock().unwrap().len() <= i {
            assert!(Instant::now() < deadline, "question {i} is not asked");
            off.bench.run_ms(40);
        }
        off.maker.asked.lock().unwrap()[i].1.send(Ok(i.to_string())).unwrap();
        off.until("the answer", |bench| bench.place(&format!("a{i}")).is_some());
    }
    off.click("d0");
    off.until("the refusal", |bench| bench.place("anull").is_some());
    assert_eq!(off.maker.asked.lock().unwrap().len(), 60);
}

#[test]
fn the_app_that_is_open_goes_on_beside_another_tab_and_a_new_one_waits_for_the_droid() {
    let mut rig = with(looks());
    rig.order("New app", "a counter");
    rig.bench.input(Input::Close);
    rig.made(Ok(("Counter", &counter("More"))));
    assert!(rig.bench.note().contains("Counter is ready"));
    rig.bench.input(Input::Open);
    assert!(rig.bench.place("More").is_none(), "the list is as it was");
    rig.click("Counter");
    rig.until("the app", |bench| bench.place("More").is_some());
    // A higher number was there already.
    assert!(matches!(&rig.changes()[0], Change::Version { folder, .. } if folder == "0004-counter"));
}
