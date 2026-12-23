//! The X11 desktop against a real X server: run under Xvfb (`xvfb-run -a cargo test -p
//! skydive-linux`). Every test skips, saying why, off Linux or when `DISPLAY` is not set.
//!
//! Capture must return the screen's size with the colours of windows the test draws; XTEST input
//! must put the pointer where it was asked and type into a focused window; MIT-SHM capture must
//! reuse one buffer and allocate next to nothing a picture.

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
    use std::time::{Duration, Instant};

    use skydive::{Frame, InputSink as _, Key, Size, Stop};
    use skydive_linux::Screen;
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{self, ConnectionExt as _, CreateWindowAux, EventMask, InputFocus, WindowClass};
    use x11rb::rust_connection::RustConnection;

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

    /// An X connection for the test's own windows, or `None` (and why) when there is no display.
    fn display() -> Option<(RustConnection, usize)> {
        if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
            eprintln!("skipped: DISPLAY is not set (run under xvfb-run -a)");
            return None;
        }
        Some(x11rb::connect(None).expect("connect to DISPLAY"))
    }

    /// A mapped window of `colour` (0xRRGGBB) at `(x, y)`, `w`×`h`, with no frame (Xvfb has no
    /// window manager; `override_redirect` keeps one from moving it if there is).
    fn window(conn: &RustConnection, screen: usize, (x, y, w, h): (i16, i16, u16, u16), colour: u32, events: EventMask) -> u32 {
        let root = conn.setup().roots[screen].root;
        let id = conn.generate_id().unwrap();
        let aux = CreateWindowAux::new().background_pixel(colour).override_redirect(1).event_mask(events);
        conn.create_window(0, id, root, x, y, w, h, 0, WindowClass::INPUT_OUTPUT, 0, &aux).unwrap();
        conn.map_window(id).unwrap();
        conn.flush().unwrap();
        id
    }

    /// The BGRX pixel at `(x, y)` of a frame, as 0xRRGGBB.
    fn rgb_at(frame: &Frame<'_>, x: u32, y: u32) -> u32 {
        let Frame::Bgra { stride, pixels, .. } = *frame else { panic!("X11 capture gives BGRX frames") };
        let p = &pixels[y as usize * stride + x as usize * 4..][..4];
        u32::from(p[2]) << 16 | u32::from(p[1]) << 8 | u32::from(p[0])
    }

    fn size_of(frame: &Frame<'_>) -> (u32, u32) {
        match *frame {
            Frame::Rgba { width, height, .. } | Frame::Bgra { width, height, .. } => (width, height),
        }
    }

    #[test]
    fn capture_shows_the_screen_at_its_size_with_the_windows_drawn() {
        let Some((conn, n)) = display() else { return };
        let root = &conn.setup().roots[n];
        let (sw, sh) = (u32::from(root.width_in_pixels), u32::from(root.height_in_pixels));
        let red = window(&conn, n, (40, 30, 120, 90), 0xff_00_00, EventMask::NO_EVENT);
        let green = window(&conn, n, (200, 60, 80, 50), 0x00_ff_00, EventMask::NO_EVENT);
        let mut screen = Screen::open().expect("open the X11 screen");
        let deadline = Instant::now() + LIMIT;
        loop {
            let frame = screen.grab().expect("grab");
            assert_eq!(size_of(&frame), (sw, sh), "the frame is the screen's size");
            let seen = (rgb_at(&frame, 100, 75), rgb_at(&frame, 240, 85), rgb_at(&frame, 41, 31));
            if seen == (0xff_00_00, 0x00_ff_00, 0xff_00_00) {
                break;
            }
            assert!(Instant::now() < deadline, "the windows did not show: {seen:06x?}");
            std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
        }
        assert_eq!(screen.size(), Size::new(sw, sh));
        eprintln!("captured {sw}x{sh} through {}", if screen.shared_memory() { "MIT-SHM" } else { "GetImage" });
        conn.destroy_window(red).unwrap();
        conn.destroy_window(green).unwrap();
        conn.flush().unwrap();
    }

    #[test]
    fn shared_memory_capture_reuses_one_buffer_and_allocates_next_to_nothing() {
        let Some(_) = display() else { return };
        let screen = Screen::open().expect("open the X11 screen");
        if !screen.shared_memory() {
            eprintln!("note: this X server has no usable MIT-SHM; only GetImage is measured");
        }
        let shared = screen.shared_memory();
        let (_, per_bytes) = measure(screen);
        if shared {
            assert!(per_bytes < 4096, "MIT-SHM capture allocates {per_bytes} bytes a picture");
        }
        // Plain GetImage: the connection reads each reply into a new buffer of the frame's size.
        let (frame_bytes, per_bytes_plain) = measure(Screen::open().unwrap().without_shared_memory());
        assert!(per_bytes_plain < frame_bytes * 2, "GetImage capture allocates {per_bytes_plain} bytes a picture");
    }

    /// Captures 60 pictures and says how long they took and what they allocated: the frame's size
    /// in bytes and the bytes allocated a picture.
    fn measure(mut screen: Screen) -> (u64, u64) {
        const PICTURES: u32 = 60;
        let shared = screen.shared_memory();
        let first = screen.grab().unwrap();
        let (ptr, (w, h)) = (pixels_ptr(&first), size_of(&first));
        let frame_bytes = u64::from(w) * u64::from(h) * 4;
        let cpu = cpu_time();
        let (n0, bytes0) = allocated();
        let started = Instant::now();
        for _ in 0..PICTURES {
            let f = screen.grab().unwrap();
            assert_eq!(size_of(&f), (w, h));
            if shared {
                assert_eq!(pixels_ptr(&f), ptr, "every picture lands in the same buffer");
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

    fn pixels_ptr(frame: &Frame<'_>) -> usize {
        match *frame {
            Frame::Rgba { pixels, .. } | Frame::Bgra { pixels, .. } => pixels.as_ptr() as usize,
        }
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
    fn the_desktop_surface_starts_with_a_picture_and_xtest_moves_the_pointer() {
        let Some((conn, n)) = display() else { return };
        let root = conn.setup().roots[n].root;
        let desktop = skydive_linux::desktop(Size::new(1920, 1080)).expect("desktop");
        assert_eq!(desktop.capture.counts(), (1, 0), "the first picture is taken at once");
        let size = desktop.size();
        assert!(size.width >= 64 && size.height >= 64, "{size:?}");
        let stop = Stop::new();
        let mut input = desktop.input(stop.clone()).expect("XTEST input");
        for (x, y) in [(10, 20), (size.width / 2, size.height / 3), (size.width - 1, size.height - 1)] {
            input.pointer(x, y).unwrap();
            let want = screen_point(&conn, n, size, x, y);
            let deadline = Instant::now() + LIMIT;
            loop {
                let p = conn.query_pointer(root).unwrap().reply().unwrap();
                if (i32::from(p.root_x), i32::from(p.root_y)) == want {
                    break;
                }
                assert!(Instant::now() < deadline, "the pointer is at {},{}, not {want:?}", p.root_x, p.root_y);
                std::thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
            }
        }
        // The stop control refuses every input from then on.
        stop.stop();
        assert!(input.pointer(1, 1).is_err(), "input after the stop is refused");
        assert!(input.key(Key::ENTER, true).is_err());
    }

    /// The screen point the surface pixel `(x, y)` lands on: the centre of the screen pixels it
    /// covers (the screen fills the surface).
    fn screen_point(conn: &RustConnection, n: usize, surface: Size, x: u32, y: u32) -> (i32, i32) {
        let s = &conn.setup().roots[n];
        let (w, h) = (u64::from(s.width_in_pixels), u64::from(s.height_in_pixels));
        let axis = |v: u32, len: u32, extent: u64| ((2 * u64::from(v) + 1) * extent / (2 * u64::from(len))).min(extent - 1);
        (i32::try_from(axis(x, surface.width, w)).unwrap(), i32::try_from(axis(y, surface.height, h)).unwrap())
    }

    #[test]
    fn xtest_keys_and_text_reach_the_focused_window() {
        let Some((conn, n)) = display() else { return };
        let events = EventMask::KEY_PRESS | EventMask::EXPOSURE;
        let win = window(&conn, n, (300, 300, 100, 100), 0x00_00_ff, events);
        let desktop = skydive_linux::desktop(Size::new(1920, 1080)).expect("desktop");
        let stop = Stop::new();
        let mut input = desktop.input(stop).expect("XTEST input");
        // Wait until the window is viewable before giving it the keyboard.
        let deadline = Instant::now() + LIMIT;
        while conn.get_window_attributes(win).unwrap().reply().unwrap().map_state != xproto::MapState::VIEWABLE {
            assert!(Instant::now() < deadline, "the window was not mapped");
            std::thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
        }
        conn.set_input_focus(InputFocus::POINTER_ROOT, win, x11rb::CURRENT_TIME).unwrap();
        conn.flush().unwrap();
        let map = keymap(&conn);
        input.key(Key::letter('q').unwrap(), true).unwrap();
        input.key(Key::letter('q').unwrap(), false).unwrap();
        input.text("Hi!").unwrap();
        // q, then H (Shift, h), i, ! (Shift, 1): the keysyms of the pressed keys, Shift left out.
        let want = ["q", "h", "i", "1"];
        let mut seen = Vec::new();
        let deadline = Instant::now() + LIMIT;
        while seen.len() < want.len() {
            match conn.poll_for_event().unwrap() {
                Some(Event::KeyPress(e)) if e.event == win => {
                    let sym = map(e.detail);
                    if sym != 0xffe1 {
                        seen.push(char::from_u32(sym).map_or_else(|| format!("{sym:#x}"), String::from));
                    }
                }
                Some(_) => {}
                None => {
                    assert!(Instant::now() < deadline, "the key presses did not arrive: {seen:?}");
                    std::thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
                }
            }
        }
        assert_eq!(seen, want);
        conn.destroy_window(win).unwrap();
        conn.flush().unwrap();
    }

    /// The first keysym of each keycode.
    fn keymap(conn: &RustConnection) -> impl Fn(u8) -> u32 {
        let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let reply = conn.get_keyboard_mapping(min, max - min + 1).unwrap().reply().unwrap();
        let per = usize::from(reply.keysyms_per_keycode);
        move |code| reply.keysyms.get(usize::from(code - min) * per).copied().unwrap_or(0)
    }
}
