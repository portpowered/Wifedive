//! `portos-fake-voice generate --text=<text> --output-path <file> ..`: a stand-in for the `pocket-tts`
//! program, for tests of the droid's voice. No model: every text is a tone, 5 ms a character, in a
//! WAV file like the real one's.
//!
//! A text that starts with `hang` never ends (for a minute, should a test leave it behind), with
//! `crash` it exits 3, and with `garbage` it leaves a file that is no sound. For `hang` its process id
//! is first written beside the output file, as `voice.pid`.
//!
//! Its environment and its other arguments are written beside the output file, as `voice.json`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

const RATE: u32 = 24_000;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (mut text, mut out, mut others) = (None, None, Vec::new());
    while let Some(arg) = args.next() {
        if let Some(words) = arg.strip_prefix("--text=") {
            text = Some(words.to_owned());
        } else if arg == "--output-path" {
            out = args.next().map(PathBuf::from);
        } else {
            others.push(arg);
        }
    }
    let (Some(text), Some(out)) = (text, out) else {
        return ExitCode::from(2);
    };
    let env: Vec<String> = std::env::vars().map(|(name, _)| name).collect();
    if std::fs::write(out.with_file_name("voice.json"), serde_json::json!({"args": others, "env": env}).to_string()).is_err() {
        return ExitCode::from(2);
    }
    let file = match text.split_whitespace().next() {
        Some("crash") => return ExitCode::from(3),
        Some("garbage") => b"not a sound".to_vec(),
        Some("hang") => {
            // Named only once whole, so that a test never reads half of it.
            let pid = out.with_file_name("voice.pid");
            let _ = std::fs::write(pid.with_extension("tmp"), std::process::id().to_string());
            let _ = std::fs::rename(pid.with_extension("tmp"), pid);
            std::thread::sleep(Duration::from_secs(60)); // what is being simulated
            return ExitCode::FAILURE;
        }
        _ => tone(text.chars().count()),
    };
    if std::fs::write(out, file).is_ok() { ExitCode::SUCCESS } else { ExitCode::from(2) }
}

/// 480 Hz, 5 ms for each of `characters`, as a WAV file.
fn tone(characters: usize) -> Vec<u8> {
    let sound: Vec<u8> = (0..characters * 120).flat_map(|i| (if i % 50 < 25 { 4000_i16 } else { -4000 }).to_le_bytes()).collect();
    let len = u32::try_from(sound.len()).unwrap_or(u32::MAX);
    let mut file = b"RIFF".to_vec();
    file.extend((36 + len).to_le_bytes());
    file.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    file.extend(RATE.to_le_bytes());
    file.extend((RATE * 2).to_le_bytes());
    file.extend(b"\x02\0\x10\0data");
    file.extend(len.to_le_bytes());
    file.extend(sound);
    file
}
