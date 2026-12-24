//! The Linux desktop against a real X server: each test starts its own Xvfb (`fixture::Xvfb`) and
//! skips, saying why, off Linux or when Xvfb is not installed. Nothing touches the desktop the
//! tests run in.
//!
//! Capture must return the screen's size with the colours of windows the test draws, and MIT-SHM
//! capture must reuse one buffer and allocate next to nothing a picture. The observer must list,
//! hit-test and focus the test's windows; XTEST must move the pointer and type into the focused
//! window; the activity monitor must hear a key from the "physical" keyboard and never XTEST input.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

#[cfg(not(target_os = "linux"))]
#[test]
fn x11_tests_run_on_linux_only() {
    eprintln!("skipped: the X11 desktop tests run on Linux only");
}

#[cfg(target_os = "linux")]
mod linux {
    #![allow(unsafe_code)]

    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use portos_linux_desktop::fixture::{Xvfb, press_as_person};
    use portos_linux_desktop::{ActivityMonitor, Image, Injector, Observer, Physical, Rect, Screen};
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass};
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    /// How long a test waits for the server to show what it asked.
    const LIMIT: Duration = Duration::from_secs(10);

    /// Counts this thread's allocations, so a test can measure what one capture allocates.
    struct Counting;

    thread_local! {
        static ALLOCATED: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    }

    // SAFETY: every call is passed to the system allocator unchanged; the count is a thread-local
    // `Cell` with a const initializer, which neither allocates nor re-enters the allocator.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = ALLOCATED.try_with(|c| {
                let (n, bytes) = c.get();
                c.set((n + 1, bytes + layout.size() as u64));
            });
            // SAFETY: the caller's layout, as `GlobalAlloc::alloc` requires.
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: `ptr` came from `System.alloc` with this layout (above).
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    fn allocated() -> (u64, u64) {
        ALLOCATED.with(Cell::get)
    }

    /// A private Xvfb and a connection to it for the test's own windows.
    fn display(width: u32, height: u32) -> Option<(Xvfb, RustConnection, usize)> {
        let xvfb = Xvfb::start(width, height)?;
        let (conn, n) = x11rb::connect(Some(&xvfb.session().display)).expect("connect to the private Xvfb");
        Some((xvfb, conn, n))
    }

    /// A mapped window of `colour` (0xRRGGBB) at `(x, y)`, `w`×`h`, named like an application's:
    /// `WM_CLASS` `class`, `_NET_WM_PID` `pid` when given.
    fn window(conn: &RustConnection, n: usize, (x, y, w, h): (i16, i16, u16, u16), colour: u32, class: &str, pid: Option<u32>) -> u32 {
        let root = conn.setup().roots[n].root;
        let id = conn.generate_id().unwrap();
        let events = EventMask::KEY_PRESS | EventMask::BUTTON_PRESS | EventMask::EXPOSURE;
        let aux = CreateWindowAux::new().background_pixel(colour).event_mask(events);
        conn.create_window(0, id, root, x, y, w, h, 0, WindowClass::INPUT_OUTPUT, 0, &aux).unwrap();
        let wm_class = format!("{}\0{class}\0", class.to_lowercase());
        conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_CLASS, AtomEnum::STRING, wm_class.as_bytes()).unwrap();
        conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_NAME, AtomEnum::STRING, format!("{class} window").as_bytes()).unwrap();
        if let Some(pid) = pid {
            let atom = conn.intern_atom(false, b"_NET_WM_PID").unwrap().reply().unwrap().atom;
            conn.change_property32(PropMode::REPLACE, id, atom, AtomEnum::CARDINAL, &[pid]).unwrap();
        }
        conn.map_window(id).unwrap();
        conn.flush().unwrap();
        wait_viewable(conn, id);
        id
    }

    fn wait_viewable(conn: &RustConnection, id: u32) {
        let deadline = Instant::now() + LIMIT;
        while conn.get_window_attributes(id).unwrap().reply().unwrap().map_state != xproto::MapState::VIEWABLE {
            assert!(Instant::now() < deadline, "the window was not mapped");
            std::thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
        }
    }

    /// The BGRX pixel at `(x, y)` of a capture, as 0xRRGGBB.
    fn rgb_at(image: &Image<'_>, x: u32, y: u32) -> u32 {
        let p = &image.pixels[y as usize * image.stride + x as usize * 4..][..4];
        u32::from(p[2]) << 16 | u32::from(p[1]) << 8 | u32::from(p[0])
    }

    #[test]
    fn capture_shows_the_screen_at_its_size_with_the_windows_drawn() {
        let Some((xvfb, conn, n)) = display(640, 480) else { return };
        window(&conn, n, (40, 30, 120, 90), 0xff_00_00, "Red", None);
        window(&conn, n, (200, 60, 80, 50), 0x00_ff_00, "Green", None);
        let mut screen = Screen::open(xvfb.session()).expect("open the X11 screen");
        let deadline = Instant::now() + LIMIT;
        loop {
            let image = screen.grab().expect("grab");
            assert_eq!((image.width, image.height), (640, 480), "the picture is the screen's size");
            let seen = (rgb_at(&image, 100, 75), rgb_at(&image, 240, 85), rgb_at(&image, 41, 31));
            if seen == (0xff_00_00, 0x00_ff_00, 0xff_00_00) {
                break;
            }
            assert!(Instant::now() < deadline, "the windows did not show: {seen:06x?}");
            std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
        }
        // A rectangle of the screen: the green window alone, and one clipped at the screen's edge.
        let image = screen.grab_rect(Rect { x: 200, y: 60, width: 80, height: 50 }).unwrap();
        assert_eq!((image.width, image.height, rgb_at(&image, 0, 0), rgb_at(&image, 79, 49)), (80, 50, 0x00_ff_00, 0x00_ff_00));
        let image = screen.grab_rect(Rect { x: 600, y: -10, width: 100, height: 30 }).unwrap();
        assert_eq!((image.width, image.height), (40, 20));
        assert!(screen.grab_rect(Rect { x: 700, y: 0, width: 10, height: 10 }).is_err(), "off screen");
        assert_eq!(screen.size(), (640, 480));
    }

    #[test]
    fn shared_memory_capture_reuses_one_buffer_and_allocates_next_to_nothing() {
        let Some(xvfb) = Xvfb::start(1280, 720) else { return };
        let screen = Screen::open(xvfb.session()).expect("open the X11 screen");
        if !screen.shared_memory() {
            eprintln!("note: this X server has no usable MIT-SHM; only GetImage is measured");
        }
        let shared = screen.shared_memory();
        let (_, per_bytes) = measure(screen);
        if shared {
            assert!(per_bytes < 4096, "MIT-SHM capture allocates {per_bytes} bytes a picture");
        }
        // Plain GetImage: the connection reads each reply into a new buffer of the frame's size.
        let (frame_bytes, per_bytes_plain) = measure(Screen::open(xvfb.session()).unwrap().without_shared_memory());
        assert!(per_bytes_plain < frame_bytes * 2, "GetImage capture allocates {per_bytes_plain} bytes a picture");
    }

    /// Captures 60 pictures and says how long they took and what they allocated: the frame's size
    /// in bytes and the bytes allocated a picture.
    fn measure(mut screen: Screen) -> (u64, u64) {
        const PICTURES: u32 = 60;
        let shared = screen.shared_memory();
        let first = screen.grab().unwrap();
        let (ptr, (w, h)) = (first.pixels.as_ptr() as usize, (first.width, first.height));
        let frame_bytes = u64::from(w) * u64::from(h) * 4;
        let cpu = cpu_time();
        let (n0, bytes0) = allocated();
        let started = Instant::now();
        for _ in 0..PICTURES {
            let f = screen.grab().unwrap();
            assert_eq!((f.width, f.height), (w, h));
            if shared {
                assert_eq!(f.pixels.as_ptr() as usize, ptr, "every picture lands in the same buffer");
            }
        }
        let took = started.elapsed();
        let cpu = cpu_time().saturating_sub(cpu);
        let (n1, bytes1) = allocated();
        let (per_n, per_bytes) = ((n1 - n0) / u64::from(PICTURES), (bytes1 - bytes0) / u64::from(PICTURES));
        eprintln!(
            "{w}x{h} through {}: {:.1} ms a picture ({:.0} pictures/s flat out), {:.1} ms CPU a picture, \
             {per_n} allocations ({per_bytes} bytes) a picture; a frame is {frame_bytes} bytes",
            if shared { "MIT-SHM" } else { "GetImage" },
            took.as_secs_f64() * 1000.0 / f64::from(PICTURES),
            f64::from(PICTURES) / took.as_secs_f64(),
            cpu.as_secs_f64() * 1000.0 / f64::from(PICTURES),
        );
        (frame_bytes, per_bytes)
    }

    /// This process's CPU time (user and system), from `/proc/self/stat`.
    fn cpu_time() -> Duration {
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
        let after = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
        let fields: Vec<u64> = after.split_whitespace().filter_map(|f| f.parse().ok()).collect();
        // utime and stime are fields 14 and 15 (1-based); after the `)` they are the 12th and 13th,
        // and the state letter (not a number) is skipped by `filter_map`.
        let ticks = fields.get(10).copied().unwrap_or(0) + fields.get(11).copied().unwrap_or(0);
        Duration::from_millis(ticks * 10) // USER_HZ is 100 on Linux
    }

    #[test]
    fn the_observer_lists_hit_tests_and_focuses_the_windows() {
        let Some((xvfb, conn, n)) = display(800, 600) else { return };
        let back = window(&conn, n, (10, 10, 300, 200), 0x33_33_33, "Back", None);
        let front = window(&conn, n, (100, 100, 200, 150), 0x66_66_66, "Front", Some(std::process::id()));
        let observer = Observer::open(xvfb.session()).unwrap();
        let all = observer.top_level().unwrap();
        let ids: Vec<u32> = all.iter().map(|w| w.id).collect();
        assert_eq!(ids, [front, back], "the window in front first");
        // `_NET_WM_PID` names the executable; without it, the `WM_CLASS` class.
        let me = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!((all[0].app_id.as_str(), all[0].pid), (me.as_str(), Some(std::process::id())));
        assert_eq!((all[1].app_id.as_str(), all[1].title.as_str()), ("Back", "Back window"));
        assert_eq!(all[1].rect, Rect { x: 10, y: 10, width: 300, height: 200 });
        // The window under a point: the one in front where they overlap.
        assert_eq!(observer.window_at(150, 150).unwrap().map(|w| w.id), Some(front));
        assert_eq!(observer.window_at(20, 20).unwrap().map(|w| w.id), Some(back));
        assert_eq!(observer.window_at(700, 500).unwrap(), None);
        // Focus without a window manager: raised and given the keyboard.
        assert!(observer.focus(back).unwrap());
        assert_eq!(observer.focused().unwrap().map(|w| w.id), Some(back));
        assert_eq!(observer.window_at(150, 150).unwrap().map(|w| w.id), Some(back), "raised above the other");
        // One monitor, the whole screen, reported as primary.
        let monitors = observer.monitors().unwrap();
        assert_eq!(monitors.len(), 1, "{monitors:?}");
        assert!(monitors[0].primary);
        assert_eq!(monitors[0].rect, Rect { x: 0, y: 0, width: 800, height: 600 });
        // The observer asks on its own connection: the server has closed the window once this returns.
        conn.destroy_window(back).unwrap().check().unwrap();
        assert_eq!(observer.window(back).unwrap(), None, "a closed window is gone");
    }

    #[test]
    fn xtest_moves_the_pointer_types_into_the_focused_window_and_lets_go_on_release() {
        let Some((xvfb, conn, n)) = display(640, 480) else { return };
        let win = window(&conn, n, (300, 300, 100, 100), 0x00_00_ff, "Typing", None);
        let root = conn.setup().roots[n].root;
        let mut inj = Injector::open(xvfb.session()).expect("XTEST");
        inj.move_to(123, 45).unwrap();
        assert_eq!(inj.pointer().unwrap(), (123, 45));
        conn.set_input_focus(xproto::InputFocus::POINTER_ROOT, win, x11rb::CURRENT_TIME).unwrap();
        // The injector has its own connection: a round trip makes sure the server has applied the
        // focus before the first key arrives, as a flush alone does not.
        assert_eq!(conn.get_input_focus().unwrap().reply().unwrap().focus, win);
        for c in "Hi!".chars() {
            inj.type_keysym(portos_linux_desktop::keys::char_keysym(c)).unwrap();
        }
        // H (Shift, h), i, ! (Shift, 1): the first keysyms of the pressed keys, Shift left out.
        let map = keymap(&conn);
        let mut seen = Vec::new();
        let deadline = Instant::now() + LIMIT;
        while seen.len() < 3 {
            match conn.poll_for_event().unwrap() {
                Some(Event::KeyPress(e)) if e.event == win && map(e.detail) != 0xffe1 => {
                    seen.push(char::from_u32(map(e.detail)).unwrap_or('?'));
                }
                Some(_) => {}
                None => {
                    assert!(Instant::now() < deadline, "the key presses did not arrive: {seen:?}");
                    std::thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
                }
            }
        }
        assert_eq!(seen, ['h', 'i', '1']);
        // A held button is let go on release_all.
        inj.button(1, true).unwrap();
        assert!(inj.holds());
        let mask = |conn: &RustConnection| conn.query_pointer(root).unwrap().reply().unwrap().mask;
        assert!(mask(&conn).contains(xproto::KeyButMask::BUTTON1));
        inj.release_all();
        assert!(!inj.holds());
        assert!(!mask(&conn).contains(xproto::KeyButMask::BUTTON1), "the button is up again");
    }

    /// The first keysym of each keycode.
    fn keymap(conn: &RustConnection) -> impl Fn(u8) -> u32 {
        let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let reply = conn.get_keyboard_mapping(min, max - min + 1).unwrap().reply().unwrap();
        let per = usize::from(reply.keysyms_per_keycode);
        move |code| reply.keysyms.get(usize::from(code - min) * per).copied().unwrap_or(0)
    }

    #[test]
    fn the_activity_monitor_hears_the_person_and_never_xtest() {
        let Some(xvfb) = Xvfb::start(640, 480) else { return };
        let heard = Arc::new(Mutex::new(Vec::new()));
        let h = Arc::clone(&heard);
        let monitor = ActivityMonitor::start(xvfb.session(), move |p| h.lock().unwrap().push(p)).expect("XInput2");
        // XTEST input, ours: keys, buttons, a long move. None of it is the person.
        let mut inj = Injector::open(xvfb.session()).unwrap();
        let a = inj.place(u32::from(b'a')).unwrap().keycode;
        inj.key(a, true).unwrap();
        inj.key(a, false).unwrap();
        inj.button(1, true).unwrap();
        inj.button(1, false).unwrap();
        inj.move_to(10, 10).unwrap();
        inj.move_to(400, 300).unwrap();
        // Then a key from the physical keyboard device: heard, and only it.
        press_as_person(xvfb.session(), a).unwrap();
        let deadline = Instant::now() + LIMIT;
        while !heard.lock().unwrap().contains(&Physical::Key) {
            assert!(Instant::now() < deadline, "the person's key was not heard");
            std::thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
        }
        drop(monitor); // joins the monitor thread: nothing more is heard
        assert_eq!(*heard.lock().unwrap(), [Physical::Key], "XTEST input is never the person");
    }
}
