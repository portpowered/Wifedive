//! The `wifedive` binary as people run it: the grid game without a model, the desktop refusals (on
//! macOS, on Windows with the model, and on Linux without an X11 display or a display grant), the
//! guarded Linux desktop against a private Xvfb, `check`, and saved sessions. Temporary store
//! folders only; the calls talk to the fake model server on loopback.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use portos_testkit::skydive::{FakeSkydive, Script};

/// The longest a run may take.
const RUN_LIMIT: Duration = Duration::from_secs(90);

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_wifedive"));
    // Nothing from the environment: the store is always named by the test.
    c.env_remove("SKYDIVE_STORE").env_remove("SKYDIVE_ERROR_FORMAT").env("RUST_LOG", "warn");
    c
}

/// Waits for `child`, killing it past [`RUN_LIMIT`]: no child outlives a test.
fn finish(mut child: Child) -> Output {
    let deadline = Instant::now() + RUN_LIMIT;
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!("the run did not end within {RUN_LIMIT:?}: {}", String::from_utf8_lossy(&out.stderr));
        }
        std::thread::sleep(Duration::from_millis(50)); // a poll interval inside a deadline loop
    }
    child.wait_with_output().unwrap()
}

fn run_env(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = bin();
    c.args(args).envs(env.iter().copied()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    finish(c.spawn().unwrap())
}

/// A run with no display in its environment, as in a pure Wayland session when `wayland` is set.
#[cfg(target_os = "linux")]
fn run_without_display(args: &[&str], wayland: bool) -> Output {
    let mut c = bin();
    c.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY").env_remove("XDG_SESSION_TYPE").env("SKYDIVE_ERROR_FORMAT", "json");
    if wayland {
        c.env("WAYLAND_DISPLAY", "wayland-0");
    }
    c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    finish(c.spawn().unwrap())
}

/// The error line of a run with `SKYDIVE_ERROR_FORMAT=json`.
fn error_json(out: &Output) -> serde_json::Value {
    let line = String::from_utf8_lossy(&out.stderr).lines().find(|l| l.starts_with('{')).map(str::to_owned).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn run(args: &[&str]) -> Output {
    run_env(args, &[])
}

fn text(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

fn ok(out: &Output) -> String {
    let t = text(out);
    assert!(out.status.success(), "the run failed: {t}");
    t
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn public_command_is_wifedive() {
    assert!(option_env!("CARGO_BIN_EXE_skydive").is_none());
    assert_eq!(ok(&run(&["--version"])).trim(), concat!("wifedive ", env!("CARGO_PKG_VERSION")));
    assert!(ok(&run(&["run", "--help"])).contains("Usage: wifedive run"));
}

#[test]
fn the_grid_plays_without_a_model_and_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&["run", "--grid", "--no-agent", "--store", tmp.path().to_str().unwrap()]);
    let t = ok(&out);
    assert!(t.contains("3 doors reached"), "{t}");
    assert_eq!(entries(tmp.path()), 0, "nothing is written without --session");
}

#[test]
fn run_needs_grid_or_desktop() {
    let out = run(&["run"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
}

#[cfg(target_os = "macos")]
#[test]
fn desktop_is_refused_on_macos_with_its_own_code_and_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let out = run_env(&["run", "--desktop", "--session", "d", "--store", store], &[("SKYDIVE_ERROR_FORMAT", "json")]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(4), "{t}");
    assert!(t.contains("desktop control is not available on macOS yet"), "{t}");
    let v = error_json(&out);
    assert_eq!(
        (v["error"]["reason"].as_str(), v["error"]["type"].as_str(), v["exit"].as_u64()),
        (Some("PLATFORM_UNSUPPORTED"), Some("UNSUPPORTED"), Some(4))
    );
    assert_eq!(entries(tmp.path()), 0, "refused before the session was opened");
}

#[cfg(target_os = "linux")]
#[test]
fn desktop_under_pure_wayland_is_refused_before_anything_is_opened() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let out = run_without_display(&["run", "--desktop", "--no-agent", "--session", "d", "--store", store], true);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(4), "{t}");
    assert!(t.contains("desktop capture on Wayland is not supported yet; run under Xorg/Xwayland or set DISPLAY"), "{t}");
    let v = error_json(&out);
    assert_eq!((v["error"]["reason"].as_str(), v["error"]["type"].as_str()), (Some("PLATFORM_UNSUPPORTED"), Some("UNSUPPORTED")));
    assert_eq!(entries(tmp.path()), 0, "refused before the session was opened");
    // No display at all: the capture is unavailable, exit 1. Where systemd-logind reports logins
    // of this user but no local X11 one (an SSH shell), the reason says so.
    let out = run_without_display(&["run", "--desktop", "--no-agent", "--session", "d", "--store", store], false);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let reason = error_json(&out)["error"]["reason"].as_str().map(str::to_owned);
    assert!(matches!(reason.as_deref(), Some("SCREEN_CAPTURE_UNAVAILABLE" | "NO_INTERACTIVE_SESSION")), "{reason:?}");
    assert_eq!(entries(tmp.path()), 0, "refused before the session was opened");
}

/// Under X11 (a private Xvfb; skipped where there is none), one capture is reported and no input is sent.
#[cfg(target_os = "linux")]
#[test]
fn desktop_without_the_model_captures_the_x11_screen_once() {
    let Some(xvfb) = portos_linux_desktop::fixture::Xvfb::start(800, 600) else { return };
    let display = xvfb.session().display.clone();
    let tmp = tempfile::tempdir().unwrap();
    let t = ok(&run_env(&["run", "--desktop", "--no-agent", "--store", tmp.path().to_str().unwrap()], &[("DISPLAY", display.as_str())]));
    assert!(t.contains("desktop: captured the screen into a ") && t.contains("no input was sent"), "{t}");
    assert_eq!(entries(tmp.path()), 0, "nothing is written without --session");
}

#[cfg(windows)]
#[test]
fn desktop_with_the_model_is_refused_until_it_has_a_policy_layer() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let out = run_env(&["run", "--desktop", "--session", "d", "--store", store], &[("SKYDIVE_ERROR_FORMAT", "json")]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(2), "{t}");
    assert!(t.contains("portos wifedive") && t.contains("--no-agent"), "{t}");
    let v = error_json(&out);
    assert_eq!((v["error"]["reason"].as_str(), v["error"]["type"].as_str()), (Some("DESKTOP_POLICY_MISSING"), Some("UNSUPPORTED")));
    assert_eq!(entries(tmp.path()), 0, "refused before the session was opened");
}

/// On Linux the model needs a display grant, refused before anything is opened; the grant is only
/// for a desktop run with the model.
#[cfg(target_os = "linux")]
#[test]
fn desktop_with_the_model_needs_a_display_grant() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let out = run_env(&["run", "--desktop", "--session", "d", "--store", store], &[("SKYDIVE_ERROR_FORMAT", "json")]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(2), "{t}");
    assert!(t.contains("--display-grant primary"), "{t}");
    let v = error_json(&out);
    assert_eq!((v["error"]["reason"].as_str(), v["error"]["type"].as_str()), (Some("DISPLAY_GRANT_REQUIRED"), Some("DENIED")));
    assert_eq!(entries(tmp.path()), 0, "refused before the session was opened");
    for args in [
        &["run", "--grid", "--no-agent", "--display-grant", "primary"][..],
        &["run", "--desktop", "--no-agent", "--display-grant", "primary"],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{}", text(&out));
        assert!(text(&out).contains("--display-grant is only for"), "{}", text(&out));
    }
}

/// The guarded desktop end to end on a private Xvfb (D2, scripted): the fake model server takes the
/// capture over WebRTC and sends one `press "a"`; it reaches the focused disposable window through
/// the guarded input. A monitor the display does not have is refused before the call.
#[cfg(target_os = "linux")]
#[test]
fn the_model_drives_a_disposable_window_on_the_granted_monitor() {
    use portos_linux_desktop::fixture::Xvfb;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, EventMask, InputFocus, MapState, WindowClass};

    let Some(xvfb) = Xvfb::start(1024, 768) else { return };
    let display = xvfb.session().display.clone();
    let env = [("DISPLAY", display.as_str()), ("SKYDIVE_ERROR_FORMAT", "json")];
    let out =
        run_env(&["run", "--desktop", "--display-grant", "monitor:HDMI-9", "--seconds", "5", "--test-server", "http://127.0.0.1:9"], &env);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert_eq!(error_json(&out)["error"]["reason"].as_str(), Some("DISPLAY_GRANT_REQUIRED"));

    let (conn, n) = x11rb::connect(Some(&display)).unwrap();
    let root = conn.setup().roots[n].root;
    let win = conn.generate_id().unwrap();
    let aux = CreateWindowAux::new().background_pixel(0x10_60_30).event_mask(EventMask::KEY_PRESS);
    conn.create_window(0, win, root, 100, 100, 400, 300, 0, WindowClass::INPUT_OUTPUT, 0, &aux).unwrap();
    conn.map_window(win).unwrap();
    conn.flush().unwrap();
    let deadline = Instant::now() + RUN_LIMIT;
    while conn.get_window_attributes(win).unwrap().reply().unwrap().map_state != MapState::VIEWABLE {
        assert!(Instant::now() < deadline, "the window was not mapped");
        std::thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
    }
    conn.set_input_focus(InputFocus::POINTER_ROOT, win, x11rb::CURRENT_TIME).unwrap();
    conn.flush().unwrap();

    let fake = FakeSkydive::start(Script::press_a());
    let endpoint = fake.endpoint();
    let out = run_env(&["run", "--desktop", "--display-grant", "primary", "--seconds", "8", "--test-server", &endpoint], &env);
    let t = ok(&out);
    assert!(t.contains("the model may drive monitor") && t.contains("call ended"), "{t}");
    assert_eq!(fake.script_error(), None, "{t}");
    assert!(fake.script_finished(), "the fake got the command's result: {t}");
    assert!(!fake.video_frames().is_empty(), "the capture went over WebRTC: {t}");
    let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
    let map = conn.get_keyboard_mapping(min, max - min + 1).unwrap().reply().unwrap();
    let per = usize::from(map.keysyms_per_keycode);
    let mut pressed = Vec::new();
    while let Some(e) = conn.poll_for_event().unwrap() {
        if let Event::KeyPress(k) = e
            && k.event == win
        {
            pressed.push(map.keysyms[usize::from(k.detail - min) * per]);
        }
    }
    assert!(pressed.contains(&u32::from(b'a')), "`a` reached the disposable window: {pressed:x?}; {t}");
}

#[test]
fn check_says_what_it_covers_and_what_not() {
    let tmp = tempfile::tempdir().unwrap();
    let t = ok(&run(&["check", "--store", tmp.path().join("none").to_str().unwrap()]));
    assert!(t.contains("grid game") && t.contains("desktop control") && t.contains("session store"), "{t}");
    assert!(t.contains("not checked yet"), "{t}");
    if cfg!(windows) {
        assert!(t.contains("✓ desktop control"), "{t}");
    } else if cfg!(target_os = "macos") {
        assert!(t.contains("✗ desktop control"), "{t}");
    }
    assert!(!tmp.path().join("none").exists(), "check writes nothing");
}

#[cfg(target_os = "linux")]
#[test]
fn check_on_linux_names_the_display_or_why_there_is_none() {
    let store = tempfile::tempdir().unwrap();
    let none = store.path().join("none");
    let t = ok(&run_without_display(&["check", "--store", none.to_str().unwrap()], true));
    assert!(t.contains("✗ desktop control") && t.contains("Wayland is not supported yet"), "{t}");
    // A display nobody serves: named, with why it cannot be used.
    let t = ok(&run_env(&["check", "--store", none.to_str().unwrap()], &[("DISPLAY", ":65530")]));
    assert!(t.contains("✗ desktop control") && t.contains("X11 display :65530"), "{t}");
    // A private Xvfb: named, with its monitors, and what the model may do there.
    let Some(xvfb) = portos_linux_desktop::fixture::Xvfb::start(640, 480) else { return };
    let display = xvfb.session().display.clone();
    let t = ok(&run_env(&["check", "--store", none.to_str().unwrap()], &[("DISPLAY", display.as_str())]));
    assert!(
        t.contains("✓ desktop control") && t.contains(&format!("display {display}; monitors: ")) && t.contains("--display-grant"),
        "{t}"
    );
}

#[test]
fn sessions_are_listed_shown_and_refused_while_in_use() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let first = ok(&run(&["run", "--grid", "--no-agent", "--session", "practice", "--store", store]));
    assert!(first.contains("new session \"practice\""), "{first}");
    let listed = ok(&run(&["sessions", "--store", store]));
    assert!(listed.contains("NAME") && listed.contains("TASKS (open/done)"), "{listed}");
    assert!(listed.lines().any(|l| l.starts_with("practice") && l.contains(" 1 ")), "{listed}");
    let shown = ok(&run(&["sessions", "show", "practice", "--store", store]));
    assert!(shown.contains("session \"practice\": 1 runs") && shown.contains("script_done"), "{shown}");
    let missing = run(&["sessions", "show", "nope", "--store", store]);
    assert_eq!(missing.status.code(), Some(2), "{}", text(&missing));

    // Another run holds it: refused with its own code, before the game starts.
    let held = skydive::Store::on(&tmp.path().join("practice")).unwrap();
    let busy = run(&["run", "--grid", "--no-agent", "--session", "practice", "--store", store]);
    let t = text(&busy);
    assert_eq!(busy.status.code(), Some(5), "{t}");
    assert!(t.contains("in use by another run") && !t.contains("doors reached"), "{t}");
    drop(held);

    let removed = ok(&run(&["sessions", "rm", "practice", "--yes", "--store", store]));
    assert!(removed.contains("removed session \"practice\""), "{removed}");
}

#[test]
fn the_grid_call_opens_and_ends_against_the_test_server() {
    let fake = FakeSkydive::start(Script::input_text());
    let endpoint = fake.endpoint();
    let out = run(&["run", "--grid", "--seconds", "3", "--test-server", &endpoint]);
    let t = ok(&out);
    assert!(t.contains("the call is open") && t.contains("call ended"), "{t}");
    assert!(fake.offers() >= 1, "{t}");
}

/// `wifedive test` takes its spans in whole seconds, within limits: a zero span is a usage error.
#[test]
fn the_self_test_refuses_a_zero_capture_span() {
    let out = run(&["test", "--seconds", "0"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
}

/// On a private Xvfb, `wifedive test` binds to `DISPLAY`, captures, and skips what sends input; with
/// `--input` the guarded XTEST moves land there and are not taken for a person's.
#[cfg(target_os = "linux")]
#[test]
fn the_self_test_checks_a_private_x11_display() {
    let Some(xvfb) = portos_linux_desktop::fixture::Xvfb::start(800, 600) else { return };
    let display = xvfb.session().display.clone();
    let t = ok(&run_env(&["test", "--seconds", "1"], &[("DISPLAY", display.as_str())]));
    for line in ["✓ session", "✓ monitors", "✓ capture", "· guarded input", "· takeover", "0 failed"] {
        assert!(t.contains(line), "no {line:?} in {t}");
    }
    assert!(t.contains("pictures of 800×600"), "{t}");
    let t = ok(&run_env(&["test", "--seconds", "1", "--input"], &[("DISPLAY", display.as_str())]));
    assert!(t.contains("✓ guarded input") && t.contains("· takeover"), "{t}");
}

/// With no display at all the session check fails, and the run exits 1 with `SELF_TEST_FAILED`.
#[cfg(target_os = "linux")]
#[test]
fn the_self_test_without_a_display_fails_with_its_reason() {
    let out = run_without_display(&["test", "--seconds", "1"], false);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("✗ session"), "{}", text(&out));
    assert_eq!(error_json(&out)["error"]["reason"], "SELF_TEST_FAILED");
}

#[test]
fn application_run_persists_media_and_reopens_the_same_session() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let args = ["run", "--application", "ring-camera", "--no-agent", "--session-id", "room", "--store", store];
    assert_eq!(run(&args).status.code(), Some(2));
    assert_eq!(entries(tmp.path()), 0);
    ok(&run(&[args.as_slice(), &["--simulate", "--record", "--snapshot", "--timings"]].concat()));
    let session = tmp.path().join("room");
    let memory = session.join("memories");
    let board = std::fs::read(memory.join("board.json")).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&board).unwrap();
    assert!(memory.join(v["pictures"][0].as_str().unwrap()).is_file());
    assert!(memory.join(v["clips"][0].as_str().unwrap()).join("timeline.jsonl").is_file());
    assert!(std::fs::read_to_string(memory.join("timings.jsonl")).unwrap().contains("client_render_us"));
    ok(&run(&["run", "--application", "notes", "--no-agent", "--session-id", "room", "--store", store]));
    assert_eq!(board, std::fs::read(memory.join("board.json")).unwrap());
    let runs = std::fs::read_to_string(session.join("runs.jsonl")).unwrap();
    assert_eq!(runs.lines().count(), 2);
    assert!(runs.contains(v["clips"][0].as_str().unwrap()));
}

/// The race's timing test needs a report to write to, and a call with it opens, ends and reports.
#[test]
fn the_race_timing_test_reports_its_seed_and_hits() {
    let out = run(&["run", "--race", "--hold-test", "4"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let fake = FakeSkydive::start(Script::input_text());
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("race.json");
    ok(&run(&[
        "run",
        "--race",
        "--hold-test",
        "4",
        "--report",
        report.to_str().unwrap(),
        "--seconds",
        "3",
        "--test-server",
        &fake.endpoint(),
    ]));
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert_eq!(report["held"], serde_json::json!({"seed": 4, "hits": []}));
}

/// Only the race's timing test takes picture holds.
#[test]
fn picture_holds_need_the_timing_test() {
    let out = run(&["run", "--race", "--hold-picture-ms", "0,5"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
}

/// A rejected player may be disconnected before it finishes sending the request.
fn request(method: &str, url: &str) -> Vec<u8> {
    use std::io::{ErrorKind, Read as _, Write as _};
    let closed = |e: std::io::Error| {
        assert!(
            matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe | ErrorKind::NotConnected),
            "{e}"
        );
    };
    let (host, path) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let mut stream = std::net::TcpStream::connect(host).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let message = format!("{method} /{path} HTTP/1.1\r\nHost: {host}\r\nOrigin: https://www.gstatic.com\r\n\r\n");
    if let Err(e) = stream.write_all(message.as_bytes()) {
        closed(e);
    }
    // Even after a reset, check every byte the server sent.
    let mut reply = Vec::new();
    if let Err(e) = stream.read_to_end(&mut reply) {
        closed(e);
    }
    reply
}

/// The reply's head and body for an allowed player.
fn fetch(method: &str, url: &str) -> (String, Vec<u8>) {
    let reply = request(method, url);
    let end = reply.windows(4).position(|w| w == b"\r\n\r\n").expect("an allowed player gets response headers");
    let head = String::from_utf8(reply[..end].to_vec()).unwrap();
    let body = reply[end + 4..].to_vec();
    let expected = format!("Content-Length: {}", body.len());
    assert!(head.lines().any(|line| line == expected), "expected {expected} in {head}");
    (head, body)
}

struct StreamServer(Child);

impl Drop for StreamServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `wifedive stream` until its stream is ready: the running program and the stream's address.
fn streaming(to: &str, more: &[&str]) -> (StreamServer, String) {
    use std::io::BufRead as _;
    let mut c = bin();
    c.args(["stream", "--simulate", "--host", "127.0.0.1", "--to", to, "--seconds", "20"]).args(more);
    let mut child = StreamServer(c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap());
    let mut out = std::io::BufReader::new(child.0.stdout.as_mut().unwrap());
    let mut line = String::new();
    // The run ends by itself after its seconds, so this does too.
    out.read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["event"], "ready", "{line}");
    (child, ready["url"].as_str().unwrap().to_owned())
}

#[test]
fn a_camera_is_served_as_an_hls_stream() {
    let (_server, url) = streaming("127.0.0.1", &[]);
    let (head, list) = fetch("GET", &url);
    let list = String::from_utf8(list).unwrap();
    assert!(head.starts_with("HTTP/1.1 200") && head.contains("Access-Control-Allow-Origin: *"), "{head}");
    assert!(list.starts_with("#EXTM3U") && !list.contains("#EXT-X-ENDLIST"), "{list}");
    let base = url.strip_suffix("live.m3u8").unwrap();
    let segment = list.lines().find(|l| l.strip_suffix(".ts").is_some()).unwrap();
    let (head, data) = fetch("GET", &format!("{base}{segment}"));
    assert!(head.contains("Content-Type: video/mp2t"), "{head}");
    assert!(data.len() > 188 && data.len() % 188 == 0 && data.chunks(188).all(|p| p[0] == 0x47), "{} bytes", data.len());
    let (host, _) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    for (method, url, status) in [
        ("GET", format!("http://{host}/live.m3u8"), "404"),
        ("GET", format!("{base}999999.ts"), "404"),
        ("OPTIONS", url.clone(), "204"),
        ("POST", url.clone(), "405"),
    ] {
        let (head, _) = fetch(method, &url);
        assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{method} {url}: {head}");
    }
}

#[test]
fn a_stream_answers_only_the_player_it_is_for() {
    let (_server, url) = streaming("192.0.2.7", &["--max-size", "320x180"]);
    assert_eq!(request("GET", &url), Vec::<u8>::new());
}
