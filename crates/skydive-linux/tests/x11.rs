//! The X11 desktop as Skydive's surface and input sink, against a private Xvfb each test starts
//! itself (skipped, saying why, off Linux or without Xvfb). Nothing touches the desktop the tests
//! run in.
//!
//! The surface starts with a picture; plain XTEST input moves the pointer and types, and a stop
//! refuses it. Guarded input (F12) stays inside the display grant, never drives this process's own
//! windows, yields to the person (letting go of what it holds) and ends for good when revoked.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

#[cfg(not(target_os = "linux"))]
#[test]
fn x11_tests_run_on_linux_only() {
    eprintln!("skipped: the X11 desktop tests run on Linux only");
}

#[cfg(target_os = "linux")]
mod linux {
    use std::time::{Duration, Instant};

    use portos_computer_use::DisplaySelection;
    use portos_linux_desktop::fixture::{Xvfb, press_as_person};
    use skydive::{Button, InputSink as _, Key, Size, Stop};
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{
        self, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, InputFocus, KeyButMask, PropMode, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    /// How long a test waits for the server to show what it asked.
    const LIMIT: Duration = Duration::from_secs(10);
    /// The surface is the screen's size, so surface pixels are screen pixels.
    const SCREEN: (u32, u32) = (640, 480);

    fn display() -> Option<(Xvfb, RustConnection, usize)> {
        let xvfb = Xvfb::start(SCREEN.0, SCREEN.1)?;
        let (conn, n) = x11rb::connect(Some(&xvfb.session().display)).expect("connect to the private Xvfb");
        Some((xvfb, conn, n))
    }

    /// A mapped window at `(x, y)`, `w`×`h`, that gets keys and clicks; `pid` as its
    /// `_NET_WM_PID`.
    fn window(conn: &RustConnection, n: usize, (x, y, w, h): (i16, i16, u16, u16), pid: Option<u32>) -> u32 {
        let root = conn.setup().roots[n].root;
        let id = conn.generate_id().unwrap();
        let aux = CreateWindowAux::new().background_pixel(0x20_40_60).event_mask(EventMask::KEY_PRESS | EventMask::BUTTON_PRESS);
        conn.create_window(0, id, root, x, y, w, h, 0, WindowClass::INPUT_OUTPUT, 0, &aux).unwrap();
        conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_CLASS, AtomEnum::STRING, b"disposable\0Disposable\0").unwrap();
        if let Some(pid) = pid {
            let atom = conn.intern_atom(false, b"_NET_WM_PID").unwrap().reply().unwrap().atom;
            conn.change_property32(PropMode::REPLACE, id, atom, AtomEnum::CARDINAL, &[pid]).unwrap();
        }
        conn.map_window(id).unwrap();
        conn.flush().unwrap();
        until("the window is mapped", || conn.get_window_attributes(id).unwrap().reply().unwrap().map_state == xproto::MapState::VIEWABLE);
        id
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + LIMIT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
        }
    }

    fn focus(conn: &RustConnection, win: u32) {
        conn.set_input_focus(InputFocus::POINTER_ROOT, win, x11rb::CURRENT_TIME).unwrap();
        // Input arrives on another connection: a round trip, not a flush, makes sure the server
        // has applied the focus first.
        assert_eq!(conn.get_input_focus().unwrap().reply().unwrap().focus, win);
    }

    fn pointer(conn: &RustConnection, n: usize) -> ((i32, i32), KeyButMask) {
        let p = conn.query_pointer(conn.setup().roots[n].root).unwrap().reply().unwrap();
        ((i32::from(p.root_x), i32::from(p.root_y)), p.mask)
    }

    /// The first keysyms of the keys pressed in `win`, Shift left out, until `count` arrived.
    fn keys_seen(conn: &RustConnection, win: u32, count: usize) -> Vec<char> {
        let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let reply = conn.get_keyboard_mapping(min, max - min + 1).unwrap().reply().unwrap();
        let per = usize::from(reply.keysyms_per_keycode);
        let map = |code: u8| reply.keysyms.get(usize::from(code - min) * per).copied().unwrap_or(0);
        let mut seen = Vec::new();
        until("the key presses arrive", || {
            while let Some(e) = conn.poll_for_event().unwrap() {
                if let Event::KeyPress(e) = e
                    && e.event == win
                    && map(e.detail) != 0xffe1
                {
                    seen.push(char::from_u32(map(e.detail)).unwrap_or('?'));
                }
            }
            seen.len() >= count
        });
        seen
    }

    #[test]
    fn the_desktop_surface_starts_with_a_picture_and_xtest_moves_the_pointer_and_types() {
        let Some((xvfb, conn, n)) = display() else { return };
        let win = window(&conn, n, (300, 300, 100, 100), None);
        let desktop = skydive_linux::desktop_on(xvfb.session(), Size::new(1920, 1080)).expect("desktop");
        assert_eq!(desktop.capture.counts(), (1, 0), "the first picture is taken at once");
        assert_eq!(desktop.size(), Size::new(SCREEN.0, SCREEN.1));
        let stop = Stop::new();
        let mut input = desktop.input(stop.clone()).expect("XTEST input");
        for (x, y) in [(10, 20), (320, 160), (639, 479)] {
            input.pointer(x, y).unwrap();
            assert_eq!(pointer(&conn, n).0, (i32::try_from(x).unwrap(), i32::try_from(y).unwrap()));
        }
        focus(&conn, win);
        input.key(Key::letter('q').unwrap(), true).unwrap();
        input.key(Key::letter('q').unwrap(), false).unwrap();
        input.text("Hi!").unwrap();
        assert_eq!(keys_seen(&conn, win, 4), ['q', 'h', 'i', '1']);
        // The stop control refuses every input from then on.
        stop.stop();
        assert!(input.pointer(1, 1).is_err(), "input after the stop is refused");
        assert!(input.key(Key::ENTER, true).is_err());
    }

    #[test]
    fn guarded_input_needs_a_granted_monitor_and_never_drives_its_own_windows() {
        let Some((xvfb, conn, n)) = display() else { return };
        let other = window(&conn, n, (20, 20, 200, 200), None);
        let own = window(&conn, n, (300, 20, 200, 200), Some(std::process::id()));
        let desktop = skydive_linux::desktop_on(xvfb.session(), Size::new(1920, 1080)).unwrap();
        // A monitor the display does not have: refused before anything is sent.
        let err = desktop.guarded_input(DisplaySelection::Monitor("HDMI-9".into()), Stop::new()).err().expect("refused");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(err.to_string().starts_with("DISPLAY_GRANT_REQUIRED"), "{err}");
        let mut input = desktop.guarded_input(DisplaySelection::Primary, Stop::new()).expect("guarded input");
        assert_eq!(input.granted().map(|(_, area)| area), Some((0, 0, SCREEN.0, SCREEN.1)));
        // Another program's window: allowed.
        input.pointer(100, 100).unwrap();
        input.button(Button::Left, true).unwrap();
        input.button(Button::Left, false).unwrap();
        focus(&conn, other);
        input.text("ok").unwrap();
        assert_eq!(keys_seen(&conn, other, 2), ['o', 'k']);
        // This process's own window: neither clicked nor typed into, and nothing moves.
        let err = input.pointer(400, 100).unwrap_err();
        assert!(err.0.starts_with("OWN_WINDOW"), "{err}");
        assert_eq!(pointer(&conn, n).0, (100, 100), "the pointer did not move");
        focus(&conn, own);
        let err = input.text("no").unwrap_err();
        assert!(err.0.starts_with("OWN_WINDOW"), "{err}");
    }

    #[test]
    fn the_person_takes_over_and_held_input_is_let_go_at_once() {
        let Some((xvfb, conn, n)) = display() else { return };
        let win = window(&conn, n, (20, 20, 300, 300), None);
        let desktop = skydive_linux::desktop_on(xvfb.session(), Size::new(1920, 1080)).unwrap();
        let mut input = desktop.guarded_input(DisplaySelection::Primary, Stop::new()).unwrap();
        input.pointer(100, 100).unwrap();
        input.button(Button::Left, true).unwrap();
        assert!(pointer(&conn, n).1.contains(KeyButMask::BUTTON1), "the agent holds the button");
        // The person presses a key on their own keyboard: the button is let go without a step.
        let started = Instant::now();
        press_as_person(xvfb.session(), conn.setup().min_keycode + 30).unwrap();
        until("the held button is let go", || !pointer(&conn, n).1.contains(KeyButMask::BUTTON1));
        eprintln!("held input let go {} ms after the person's key", started.elapsed().as_millis());
        assert_eq!(input.interruptions(), 1);
        // Every step is refused while the person is active, and nothing is sent.
        let err = input.pointer(200, 200).unwrap_err();
        assert!(err.0.starts_with("USER_ACTIVE"), "{err}");
        assert_eq!(pointer(&conn, n).0, (100, 100));
        focus(&conn, win);
        assert!(input.text("x").unwrap_err().0.starts_with("USER_ACTIVE"));
        // Once they have been still for the quiet period, the agent may act again.
        let deadline = Instant::now() + LIMIT;
        while input.pointer(200, 200).is_err() {
            assert!(Instant::now() < deadline, "the agent never got its turn back");
            std::thread::sleep(Duration::from_millis(50)); // a poll interval inside a deadline loop
        }
        assert!(started.elapsed() >= portos_computer_use::takeover::DEFAULT_QUIET, "not before the quiet period");
        assert_eq!(pointer(&conn, n).0, (200, 200));
    }

    #[test]
    fn revoking_the_grant_lets_go_and_ends_input_for_good() {
        let Some((xvfb, conn, n)) = display() else { return };
        let win = window(&conn, n, (20, 20, 300, 300), None);
        let desktop = skydive_linux::desktop_on(xvfb.session(), Size::new(1920, 1080)).unwrap();
        let mut input = desktop.guarded_input(DisplaySelection::Primary, Stop::new()).unwrap();
        let revoke = input.revoke_handle();
        focus(&conn, win);
        input.key(Key::SHIFT, true).unwrap();
        assert!(pointer(&conn, n).1.contains(KeyButMask::SHIFT), "the agent holds Shift");
        std::thread::spawn(move || revoke.revoke()).join().unwrap();
        assert!(!pointer(&conn, n).1.contains(KeyButMask::SHIFT), "Shift is let go on revocation");
        for _ in 0..2 {
            let err = input.pointer(50, 50).unwrap_err();
            assert!(err.0.starts_with("DISPLAY_GRANT_REQUIRED"), "{err}");
        }
        assert!(input.key(Key::ENTER, true).unwrap_err().0.starts_with("DISPLAY_GRANT_REQUIRED"));
    }
}
