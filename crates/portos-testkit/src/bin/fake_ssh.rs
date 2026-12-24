//! `portos-fake-ssh`: a stand-in for `ssh` in `skydive-roborock join`'s tests. It never opens a
//! network connection.
//!
//! `portos-fake-ssh [-<option>...] <target> <command>` takes the command `join` would run on the
//! VM (`docker exec -i <container> skydive-roborock <args...> answer`, words quoted for a POSIX
//! shell), drops the `docker exec -i <container>` part and runs the rest here, with
//! `skydive-roborock` replaced by the program `PORTOS_FAKE_SSH_PROGRAM` names. Its standard output
//! and error are the child's; its standard input is copied to the child's, and when it ends the
//! child's is closed too, as the far end of a real SSH session sees. A child still running 20 s
//! after that is killed: nothing outlives the test.
//!
//! Options are taken as ssh takes them: `-o <option>` (and `-p`, `-l`, `-i`, `-F`, `-J` with their
//! value) or a flag such as `-T`. With `PORTOS_FAKE_SSH_LOG` set, it appends `options <options>`,
//! `target <target>`, `command <command>` and, once the child has ended, `exit <code>` lines to
//! that file. With `PORTOS_FAKE_SSH_SPOIL_ICE` set, it changes the ICE password in the far run's
//! answer line on its way out, so the swap works but media never connects. It exits with the
//! child's code (255 for its own failures, as ssh does).

use std::io::{BufRead, Read, Write};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long the child may run after its input has ended: less than the 30 s `join` waits before
/// it kills this program, so the child is never left behind.
const GRACE: Duration = Duration::from_secs(20);

/// ssh's options that take a value (the ones `join` or a test may pass).
const WITH_VALUE: [&str; 6] = ["-o", "-p", "-l", "-i", "-F", "-J"];

fn log(line: &str) {
    if let Some(path) = std::env::var_os("PORTOS_FAKE_SSH_LOG")
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

/// Splits a POSIX shell command made of plain words and single-quoted parts.
fn split(command: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => words.extend(word.take()),
            '\'' => {
                let w = word.get_or_insert_with(String::new);
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => w.push(c),
                        None => return Err("an unclosed quote".into()),
                    }
                }
            }
            '\\' => word.get_or_insert_with(String::new).push(chars.next().ok_or("a trailing backslash")?),
            '"' | '$' | '`' | ';' | '&' | '|' | '<' | '>' | '(' | ')' => return Err(format!("{c} needs quoting")),
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    words.extend(word);
    Ok(words)
}

/// The line with every character of its `a=ice-pwd:` value changed (still a valid ICE password).
fn spoil_ice(line: &str) -> String {
    const KEY: &str = "a=ice-pwd:";
    let Some(start) = line.find(KEY).map(|i| i + KEY.len()) else {
        return line.to_owned();
    };
    let end = line[start..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '+' || c == '/')).map_or(line.len(), |i| start + i);
    let spoiled: String = line[start..end].chars().map(|c| if c == 'a' { 'b' } else { 'a' }).collect();
    format!("{}{spoiled}{}", &line[..start], &line[end..])
}

fn fail(why: &str) -> ExitCode {
    eprintln!("portos-fake-ssh: {why}");
    log(&format!("error {why}"));
    ExitCode::from(255)
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1).peekable();
    let mut options = Vec::new();
    while let Some(option) = args.next_if(|a| a.starts_with('-')) {
        if WITH_VALUE.contains(&option.as_str()) {
            let Some(value) = args.next() else {
                return fail(&format!("{option} needs a value"));
            };
            options.push(format!("{option} {value}"));
        } else {
            options.push(option);
        }
    }
    let args: Vec<String> = args.collect();
    let [target, command] = args.as_slice() else {
        return fail("usage: portos-fake-ssh [-<option> [value]...] <target> <command>");
    };
    log(&format!("options {}", options.join(" ")));
    log(&format!("target {target}"));
    log(&format!("command {command}"));
    let words = match split(command) {
        Ok(w) => w,
        Err(e) => return fail(&e),
    };
    let rest = match words.as_slice() {
        [docker, exec, i, _container, program, rest @ ..]
            if docker == "docker" && exec == "exec" && i == "-i" && program == "skydive-roborock" =>
        {
            rest
        }
        _ => return fail("not `docker exec -i <container> skydive-roborock ...`"),
    };
    let Some(program) = std::env::var_os("PORTOS_FAKE_SSH_PROGRAM") else {
        return fail("PORTOS_FAKE_SSH_PROGRAM is not set");
    };
    let spoil = std::env::var_os("PORTOS_FAKE_SSH_SPOIL_ICE").is_some();
    let stdout = if spoil { Stdio::piped() } else { Stdio::inherit() };
    let mut child = match Command::new(program).args(rest).stdin(Stdio::piped()).stdout(stdout).stderr(Stdio::inherit()).spawn() {
        Ok(c) => c,
        Err(e) => return fail(&format!("cannot start the program: {e}")),
    };
    // Copies the child's lines out, the answer's ICE password changed; ends with the child.
    let copier = child.stdout.take().map(|from| {
        std::thread::spawn(move || {
            let mut out = std::io::stdout();
            for line in std::io::BufReader::new(from).lines().map_while(Result::ok) {
                let line = if line.contains("\"skydive\":\"answer\"") { spoil_ice(&line) } else { line };
                if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                    break;
                }
            }
        })
    });
    let Some(mut to_child) = child.stdin.take() else {
        return fail("no input pipe");
    };
    // Copies this input to the child's; dropping the pipe at the end closes the child's.
    let (ended_tx, ended) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut input = std::io::stdin();
        let mut buf = [0u8; 4096];
        loop {
            match input.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if to_child.write_all(&buf[..n]).and_then(|()| to_child.flush()).is_err() {
                        break;
                    }
                }
            }
        }
        drop(to_child);
        let _ = ended_tx.send(());
    });
    let mut deadline: Option<Instant> = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if deadline.is_none() && ended.try_recv().is_ok() {
            deadline = Some(Instant::now() + GRACE);
        }
        if deadline.is_some_and(|d| Instant::now() > d) {
            let _ = child.kill();
            break child.wait().ok();
        }
        // A poll interval inside a deadline loop.
        std::thread::sleep(Duration::from_millis(20));
    };
    if let Some(copier) = copier {
        let _ = copier.join();
    }
    let code = status.and_then(|s| s.code()).unwrap_or(255);
    log(&format!("exit {code}"));
    ExitCode::from(u8::try_from(code).unwrap_or_else(|_| {
        // A crash on Windows (0xC0000005 and the like): told, since the 255 hides it.
        eprintln!("portos-fake-ssh: the program ended with code {code:#010x}");
        255
    }))
}
