//! Ten apps that a model wrote from the guide, each used the way it was asked for.
#![allow(clippy::unwrap_used, clippy::panic)]

use droid_own::{Trial, try_out};
use serde_json::json;

macro_rules! app {
    ($name:literal) => {
        include_str!(concat!("apps/", $name, ".js"))
    };
}

/// Does the steps, and answers with the trial.
fn used(source: &str, home: u32, steps: &[&str]) -> Trial {
    let mut trial = Trial::new(source, home).unwrap();
    for step in steps {
        trial.step(step).unwrap_or_else(|e| panic!("{step}: {e}"));
    }
    trial
}

fn loudest(sound: &[i16]) -> u16 {
    sound.iter().map(|s| s.unsigned_abs()).max().unwrap_or_default()
}

macro_rules! passes {
    ($($test:ident: $name:literal),* $(,)?) => {
        $(#[test]
        fn $test() {
            assert_eq!(try_out(app!($name), None).unwrap(), Vec::<String>::new());
        })*
    };
}

passes! {
    the_guitar_passes_in_every_home: "01-guitar",
    the_timer_passes_in_every_home: "02-timer",
    the_memory_game_passes_in_every_home: "03-memory",
    the_lights_pass_in_every_home: "04-lights",
    the_thermostat_passes_in_every_home: "05-thermostat",
    the_board_passes_in_every_home: "06-board",
    the_light_show_passes_in_every_home: "07-show",
    the_translator_passes_in_every_home: "08-translator",
    what_is_this_passes_in_every_home: "09-what",
    movie_night_passes_in_every_home: "10-movie",
}

/// Every light of home 1, by name.
const LIGHTS: [&str; 4] = ["Kitchen lamp", "Sofa lamp", "Hall light", "Porch"];

fn lit(trial: &Trial) -> Vec<Option<serde_json::Value>> {
    LIGHTS.iter().map(|name| trial.home().says(name, "power/power")).collect()
}

#[test]
fn the_guitar_sounds_and_remembers_its_chord() {
    let mut guitar = used(app!("01-guitar"), 1, &[]);
    assert_eq!(loudest(&guitar.sound()), 0);
    guitar.step("click:Am").unwrap();
    guitar.step("click:Down").unwrap();
    assert!(loudest(&guitar.sound()) > 1000);
    let before = guitar.saved().unwrap().to_owned();
    guitar.step("reload").unwrap();
    guitar.step("click:String1").unwrap();
    assert_eq!(guitar.saved(), Some(before.as_str()));
}

#[test]
fn the_timer_rings_until_it_is_stopped() {
    let mut timer = used(app!("02-timer"), 1, &["click:set10", "wait:9000"]);
    assert_eq!(loudest(&timer.sound()), 0);
    timer.step("wait:30000").unwrap();
    let rang = timer.sound().len();
    assert!(loudest(&timer.sound()[rang - 48_000..]) > 1000, "it still rings");
    timer.step("click:stop").unwrap();
    timer.step("wait:3000").unwrap();
    let all = timer.sound();
    assert_eq!(loudest(&all[all.len() - 48_000..]), 0);
}

#[test]
fn the_lights_all_go_off_in_a_large_home() {
    let mut lights = used(app!("04-lights"), 2, &["wait:3000", "click:allOff", "wait:5000"]);
    for name in ["Ceiling", "Bedside left", "Stairs", "Garden 2", "Nursery night light"] {
        assert_eq!(lights.home().says(name, "power/power"), Some(json!("OFF")), "{name}");
    }
    assert_eq!(lights.home().says("TV", "power/power"), Some(json!("ON")));
    lights.step("reload").unwrap();
}

#[test]
fn the_light_show_leaves_the_lights_as_they_were() {
    let mut show = used(app!("07-show"), 1, &["wait:3000"]);
    let before = lit(&show);
    show.step("click:start").unwrap();
    show.step("wait:10000").unwrap();
    assert!(loudest(&show.sound()) > 1000 && show.home().told().len() > 4);
    show.step("click:stop").unwrap();
    show.step("wait:5000").unwrap();
    assert_eq!(lit(&show), before);
    assert_eq!(show.home().says("Kitchen lamp", "brightness/brightness"), Some(json!(80)));
}

#[test]
fn stop_on_the_panel_ends_the_sound_and_the_commands_of_a_show() {
    let mut show = used(app!("07-show"), 1, &["wait:3000", "click:start", "wait:5000", "stop", "wait:1000"]);
    let told = show.home().told().len();
    show.step("wait:10000").unwrap();
    let all = show.sound();
    assert_eq!(loudest(&all[all.len() - 48_000 * 9..]), 0);
    assert_eq!(show.home().told().len(), told);
}

#[test]
fn a_question_gets_its_answer_or_none() {
    let mut what = used(app!("09-what"), 1, &["click:look"]);
    assert!(what.log()[0].contains("with the camera's picture"), "{:?}", what.log());
    what.step("answer:CAT\\nCats sleep most of the day.").unwrap();
    what.step("click:look").unwrap();
    what.step("noanswer").unwrap();
    assert_eq!(what.names(), ["look"]);
}

#[test]
fn movie_night_is_set_and_put_back() {
    let settings = |t: &Trial| {
        [("Sofa lamp", "brightness/brightness"), ("Thermostat", "thermostat/target-setpoint"), ("Living room speaker", "speaker/volume")]
            .map(|(name, of)| t.home().says(name, of).and_then(|v| v.as_f64()))
    };
    let mut movie = used(app!("10-movie"), 1, &["wait:3000", "type:Jaws"]);
    let before = settings(&movie);
    movie.step("click:apply").unwrap();
    movie.step("wait:3000").unwrap();
    assert_ne!(settings(&movie), before);
    movie.step("reload").unwrap();
    movie.step("click:restore").unwrap();
    movie.step("wait:3000").unwrap();
    assert_eq!(settings(&movie), before);
}
