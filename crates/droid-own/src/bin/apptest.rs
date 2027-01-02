//! Tries out an app that a droid has made (see `droid_own::GUIDE`). It says what happened and ends with PASSED, or
//! with FAILED and why, and then it exits with 1.

use std::process::ExitCode;

use droid_own::{Trial, try_out};

const USAGE: &str = "apptest app.js [step...]
Steps: home:1|2|3 (only first) click:NAME type:TEXT (\\n is Enter, \\b is Backspace) wait:MS answer:TEXT noanswer
       stop reload buttons picture:FILE.png sound:FILE.wav
Without steps it clicks each button once and writes start.png and end.png.
apptest app.js all   clicks each button in every home, as is done before the app is used";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((file, steps)) = args.split_first().filter(|(file, _)| !file.starts_with('-')) else {
        println!("{USAGE}");
        return ExitCode::from(2);
    };
    let tried = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}")).and_then(|source| run(&source, steps));
    match tried {
        Ok(0) => println!("PASSED"),
        Ok(warnings) => println!("PASSED, with {warnings} warnings"),
        Err(why) => {
            println!("FAILED {why}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// Answers with how many warnings there were.
fn run(source: &str, steps: &[String]) -> Result<usize, String> {
    if steps == ["all"] {
        let warnings = try_out(source, None)?;
        for warning in &warnings {
            println!("warning {warning}");
        }
        return Ok(warnings.len());
    }
    let (home, steps) = match steps.split_first().and_then(|(first, rest)| Some((first.strip_prefix("home:")?, rest))) {
        Some((home, rest)) => (home.parse().map_err(|_| "home takes 1, 2 or 3")?, rest),
        None => (1, steps),
    };
    let mut trial = Trial::new(source, home)?;
    let done = walk(&mut trial, steps);
    for warning in trial.warnings() {
        println!("warning {warning}");
    }
    for what in trial.log() {
        println!("{what}");
    }
    let loudest = trial.sound().iter().map(|s| s.unsigned_abs()).max().unwrap_or_default();
    let saved: String = trial.saved().unwrap_or("nothing").chars().take(300).collect();
    println!("sound: {}; saved: {saved}; slowest call: {:?}", if loudest > 0 { "yes" } else { "none" }, trial.slowest());
    done.map(|()| trial.warnings().len())
}

fn walk(trial: &mut Trial, steps: &[String]) -> Result<(), String> {
    if steps.is_empty() {
        println!("buttons: {:?}", trial.names());
        trial.step("picture:start.png")?;
        trial.click_all()?;
        trial.step("picture:end.png")?;
    }
    for step in steps {
        if let Some(says) = trial.step(step)? {
            println!("{says}");
        }
    }
    Ok(())
}
