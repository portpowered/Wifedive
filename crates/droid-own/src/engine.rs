//! Runs a script in `QuickJS`. A script has no files, network, clock or timers: all it reaches is `host`, and that
//! answers from a [`World`] taken before the call and writes down what it is to do as [`Effect`]s. So nothing here
//! waits for anything, and a call gives the same each time.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use droid_apps::home::Device;
use droid_apps::look::Scale;
use droid_sound::instruments::{INSTRUMENTS, KEYS};
use rquickjs::context::EvalOptions;
use rquickjs::function::IntoArgs;
use rquickjs::{CatchResultExt, CaughtError, Context, Ctx, Function, Object, Persistent, Runtime};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::allowed::allowed;
use crate::house::Readings;
use crate::page::{HEIGHT, Page, Picture, WIDTH, short};

/// What a call should take at most.
pub const QUICK: Duration = Duration::from_millis(50);
/// What ends it. More than is asked for: on a busy computer a quick script can look slow.
const LIMIT: Duration = Duration::from_millis(250);
const LOAD_LIMIT: Duration = Duration::from_secs(1);
const MEMORY: usize = 16 << 20;
const STACK: usize = 256 << 10;
const MOST_PARTS: usize = 1000;
const MOST_SAVED: usize = 64 << 10;
pub(crate) const MOST_NOTES: usize = 1000;
const LONGEST_WAIT_MS: f64 = 600_000.0;
const LONGEST_QUESTION: usize = 4000;
/// No command has a body near this long. A longer one is not even read.
const LONGEST_BODY: usize = 1000;
/// As much of an error as is shown and written down.
const LONGEST_ERROR: usize = 600;

/// The time of day, in world time: nobody tells a droid where it lives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wall {
    pub year: i32,
    /// From 1.
    pub month: u8,
    pub day: u8,
    /// 0 is Sunday.
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl From<OffsetDateTime> for Wall {
    fn from(at: OffsetDateTime) -> Wall {
        Wall {
            year: at.year(),
            month: at.month().into(),
            day: at.day(),
            weekday: at.weekday().number_days_from_sunday(),
            hour: at.hour(),
            minute: at.minute(),
            second: at.second(),
        }
    }
}

/// What is known when a call begins.
#[derive(Clone, Debug)]
pub(crate) struct World {
    pub now_ms: u64,
    pub wall: Wall,
    pub devices: Arc<Vec<Device>>,
    pub readings: Arc<Readings>,
    /// How many commands may still be sent after the last click, or why none.
    pub commands: Result<u32, &'static str>,
    /// How many notes wait.
    pub notes: usize,
    /// A question is being answered.
    pub asking: bool,
    /// Somebody looks at the page.
    pub shown: bool,
}

/// What a script is called for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Call {
    Press(String),
    Type(String),
    Turn,
    Answer(Option<String>),
    /// Only draws.
    Look,
}

/// What a script wants done.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Effect {
    Sound { kind: &'static str, key: i32, at_ms: u64 },
    Hush,
    Save(String),
    Read(String),
    Tell { device: String, message: String, body: Value },
    Ask { question: String, picture: bool },
}

/// What came of a call.
#[derive(Debug)]
pub(crate) struct Outcome {
    /// What is to be done, also when the call failed after it: the script was told that it is.
    pub effects: Vec<Effect>,
    /// `None` when nobody looks at it.
    pub page: Result<Option<Picture>, String>,
    pub warnings: Vec<String>,
    /// How long the slower one of the call and its drawing took.
    pub took: Duration,
}

/// What the functions of `host` and of the page share.
struct Io {
    world: RefCell<World>,
    effects: RefCell<Vec<Effect>>,
    warnings: RefCell<Vec<String>>,
    page: RefCell<Page>,
    saved: RefCell<Option<String>>,
    in_press: Cell<bool>,
    until: Cell<Instant>,
}

pub(crate) struct Engine {
    // They go before the context, and that before the runtime.
    hooks: HashMap<&'static str, Persistent<Function<'static>>>,
    context: Context,
    _runtime: Runtime,
    io: Rc<Io>,
    took: Duration,
    panel: Scale,
}

impl Engine {
    /// Runs `source`, which sets `app`.
    ///
    /// # Errors
    /// Why it cannot be used.
    pub(crate) fn new(source: &str, saved: Option<String>, world: World, panel: Scale) -> Result<Engine, String> {
        let io = Rc::new(Io {
            world: RefCell::new(world),
            effects: RefCell::default(),
            warnings: RefCell::default(),
            page: RefCell::default(),
            saved: RefCell::new(saved),
            in_press: Cell::new(false),
            until: Cell::new(Instant::now() + LOAD_LIMIT),
        });
        let runtime = Runtime::new().map_err(|e| e.to_string())?;
        runtime.set_memory_limit(MEMORY);
        runtime.set_max_stack_size(STACK);
        let watch = Rc::clone(&io);
        runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() > watch.until.get())));
        let context = Context::full(&runtime).map_err(|e| e.to_string())?;
        let hooks = context.with(|ctx| {
            let make: Function = ctx.eval(include_str!("host.js")).catch(&ctx).map_err(|e| e.to_string())?;
            let made: Object = make.call((functions(&ctx, &io).map_err(|e| e.to_string())?,)).catch(&ctx).map_err(|e| e.to_string())?;
            ["begun", "draw", "press", "type", "turn", "answer"]
                .map(|name| made.get(name).map(|hook: Function| (name, Persistent::save(&ctx, hook))))
                .into_iter()
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())
        })?;
        let mut engine = Engine { hooks, context, _runtime: runtime, io, took: Duration::ZERO, panel };
        engine.timed(LOAD_LIMIT, |ctx| {
            ctx.eval::<(), _>("var app;")?;
            let mut options = EvalOptions::default();
            options.strict = false;
            options.filename = Some("app.js".into());
            ctx.eval_with_options::<(), _>(source, options)
        })?;
        engine.hook("begun", ())?;
        Ok(engine)
    }

    /// Calls the script, and has it draw.
    pub(crate) fn run(&mut self, call: Call, world: World) -> Outcome {
        let shown = world.shown;
        self.io.world.replace(world);
        self.took = Duration::ZERO;
        self.io.in_press.set(matches!(call, Call::Press(_)));
        let called = match call {
            Call::Press(name) => self.hook("press", (name,)),
            Call::Type(text) => self.hook("type", (text,)),
            Call::Turn => self.hook("turn", ()),
            Call::Answer(text) => self.hook("answer", (text,)),
            Call::Look => Ok(()),
        };
        self.io.in_press.set(false);
        let effects = self.io.effects.take();
        let page = called.and_then(|()| shown.then(|| self.draw()).transpose());
        // A drawing changes nothing. What else it asked for is done all the same.
        let effects = effects.into_iter().chain(self.io.effects.take()).collect();
        Outcome { effects, page, warnings: self.io.warnings.take(), took: self.took }
    }

    fn draw(&mut self) -> Result<Picture, String> {
        self.io.page.take();
        self.hook("draw", ()).map_err(|e| format!("in draw: {e}"))?;
        Ok(self.io.page.take().painted(self.panel))
    }

    fn hook<A: for<'js> IntoArgs<'js>>(&mut self, name: &'static str, args: A) -> Result<(), String> {
        let hook = self.hooks.get(name).cloned().ok_or(name)?;
        self.timed(LIMIT, |ctx| hook.restore(ctx)?.call::<A, ()>(args))
    }

    fn timed(&mut self, limit: Duration, run: impl FnOnce(&Ctx<'_>) -> rquickjs::Result<()>) -> Result<(), String> {
        let begun = Instant::now();
        self.io.until.set(begun + limit);
        let done = self.context.with(|ctx| run(&ctx).catch(&ctx).map_err(said));
        let took = begun.elapsed();
        self.took = self.took.max(took);
        // It may be megabytes long.
        let done = done.map_err(|e| e.chars().take(LONGEST_ERROR).collect::<String>());
        done.map_err(|e| if took >= limit { format!("stopped, it took longer than {} ms. {e}", limit.as_millis()) } else { e })
    }
}

/// What was thrown, in words.
fn said(thrown: CaughtError<'_>) -> String {
    match thrown {
        // With no memory left there is no error either.
        CaughtError::Value(value) if value.is_null() => "out of memory, or null was thrown".into(),
        CaughtError::Value(value) => match value.as_string().and_then(|text| text.to_string().ok()) {
            Some(text) => text,
            None => format!("{} was thrown, which is no Error", value.type_name()),
        },
        thrown => thrown.to_string().trim().to_owned(),
    }
}

impl Io {
    fn sound(&self, kind: &str, key: f64, wait_ms: f64) -> bool {
        let Some(kind) = INSTRUMENTS.into_iter().find(|name| *name == kind) else { return false };
        if !(f64::from(*KEYS.start())..=f64::from(*KEYS.end())).contains(&key) || !(0.0..=LONGEST_WAIT_MS).contains(&wait_ms) {
            return false;
        }
        let waiting = self.effects.borrow().iter().filter(|e| matches!(e, Effect::Sound { .. })).count();
        if self.world.borrow().notes + waiting >= MOST_NOTES {
            self.warn(format!("more than {MOST_NOTES} notes wait, and the last ones are left out"));
            return true;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // both are in range
        let (key, wait_ms) = (key.round() as i32, wait_ms as u64);
        let at_ms = self.world.borrow().now_ms + wait_ms;
        self.effect(Effect::Sound { kind, key, at_ms });
        true
    }

    fn save(&self, text: String) -> bool {
        let fits = text.len() <= MOST_SAVED;
        if fits && self.saved.borrow().as_ref() != Some(&text) {
            self.saved.replace(Some(text.clone()));
            self.effects.borrow_mut().retain(|e| !matches!(e, Effect::Save(_)));
            self.effect(Effect::Save(text));
        }
        fits
    }

    fn hush(&self) {
        self.effects.borrow_mut().retain(|e| !matches!(e, Effect::Sound { .. } | Effect::Hush));
        self.effect(Effect::Hush);
    }

    fn devices(&self) -> String {
        let shown = |d: &Device| json!({ "id": d.id, "name": d.name, "kind": d.kind, "takes": d.takes });
        Value::from(self.world.borrow().devices.iter().map(shown).collect::<Vec<_>>()).to_string()
    }

    fn read(&self, id: String) -> String {
        let world = self.world.borrow();
        if !world.devices.iter().any(|d| d.id == id) {
            self.warn(format!("host.read: there is no device {:?}", short(&id)));
            return "{}".into();
        }
        let known = world.readings.get(&id).map_or_else(|| "null".to_owned(), |known| json!(known).to_string());
        let effect = Effect::Read(id);
        // A page may read the same device for every line of it.
        if !self.effects.borrow().contains(&effect) {
            self.effect(effect);
        }
        known
    }

    /// Answers in words for the script.
    fn tell(&self, id: String, message: String, body: &str) -> String {
        let told = || -> Result<Effect, String> {
            let mut world = self.world.borrow_mut();
            let device = world.devices.iter().find(|d| d.id == id).ok_or("there is no such device")?;
            if !device.takes.contains(&message) {
                return Err(format!("this device does not take {message}"));
            }
            if body.len() > LONGEST_BODY {
                return Err(format!("a body has {LONGEST_BODY} letters at most"));
            }
            let body = allowed(&message, &serde_json::from_str(body).unwrap_or_default())?;
            world.commands = match world.commands {
                Ok(0) => Err("these are too many commands after one click"),
                Ok(left) => Ok(left - 1),
                no => no,
            };
            world.commands?;
            Ok(Effect::Tell { device: id.clone(), message: message.clone(), body })
        };
        match told() {
            Ok(effect) => {
                self.effect(effect);
                "sent".into()
            }
            Err(why) => {
                self.warn(format!("host.tell was refused: {why}"));
                format!("refused: {why}")
            }
        }
    }

    fn ask(&self, question: String, picture: bool) -> String {
        let letters = question.chars().count();
        let why = if !self.in_press.get() {
            "only when a button was clicked"
        } else if std::mem::replace(&mut self.world.borrow_mut().asking, true) {
            "one question at a time"
        } else if !(1..=LONGEST_QUESTION).contains(&letters) {
            self.world.borrow_mut().asking = false;
            "a question has 1 to 4000 letters"
        } else {
            self.effect(Effect::Ask { question, picture });
            return "asked".into();
        };
        self.warn(format!("host.ask was refused: {why}"));
        format!("refused: {why}")
    }

    fn effect(&self, effect: Effect) {
        self.effects.borrow_mut().push(effect);
    }

    fn warn(&self, warning: String) {
        let mut warnings = self.warnings.borrow_mut();
        let warning = short(&warning).to_owned();
        if warnings.len() < 20 && !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }

    /// Lets `draw` add to the page, unless that has too much on it.
    fn part(&self, draw: impl FnOnce(&mut Page)) -> rquickjs::Result<()> {
        let mut page = self.page.borrow_mut();
        if page.parts.len() >= MOST_PARTS {
            return Err(rquickjs::Error::new_from_js_message("drawing", "page", format!("more than {MOST_PARTS} parts in one drawing")));
        }
        draw(&mut page);
        Ok(())
    }
}

/// What `host.js` calls.
fn functions<'js>(ctx: &Ctx<'js>, io: &Rc<Io>) -> rquickjs::Result<Object<'js>> {
    let made = Object::new(ctx.clone())?;
    made.set("width", WIDTH)?;
    made.set("height", HEIGHT)?;
    macro_rules! function {
        ($name:literal, |$io:ident $(, $arg:ident: $kind:ty)*| $does:expr) => {{
            let $io = Rc::clone(io);
            made.set($name, Function::new(ctx.clone(), move |$($arg: $kind),*| $does)?)?;
        }};
    }
    #[allow(clippy::cast_precision_loss)] // milliseconds of a run
    {
        function!("now", |io| io.world.borrow().now_ms as f64);
    }
    function!("time", |io| {
        let w = io.world.borrow().wall;
        json!({ "year": w.year, "month": w.month, "day": w.day, "weekday": w.weekday, "hour": w.hour, "minute": w.minute, "second": w.second })
            .to_string()
    });
    function!("sound", |io, kind: String, key: f64, wait_ms: f64| io.sound(&kind, key, wait_ms));
    function!("hush", |io| io.hush());
    function!("save", |io, text: String| io.save(text));
    function!("load", |io| io.saved.borrow().clone());
    function!("devices", |io| io.devices());
    function!("read", |io, id: String| io.read(id));
    function!("tell", |io, id: String, message: String, body: String| io.tell(id, message, &body));
    function!("ask", |io, question: String, picture: bool| io.ask(question, picture));
    function!("rect", |io, x: f64, y: f64, w: f64, h: f64, color: String| io.part(|page| page.rect([x, y, w, h], &color)));
    function!("line", |io, x1: f64, y1: f64, x2: f64, y2: f64, color: String| io.part(|page| page.line([x1, y1, x2, y2], &color)));
    function!("text", |io, x: f64, y: f64, size: f64, color: String, text: String| io.part(|page| page.text([x, y, size], &color, &text)));
    made.set("button", {
        let io = Rc::clone(io);
        // Seven is as many as a function takes.
        Function::new(ctx.clone(), move |name: String, x: f64, y: f64, w: f64, h: f64, lit: bool, label: String| {
            io.part(|page| page.button(&name, [x, y, w, h], lit, &label))
        })?
    })?;
    Ok(made)
}
