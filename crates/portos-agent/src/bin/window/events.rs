//! The avatar's native event loop. Shortcut registration lives and ends on this thread.
use super::{Size, Spot, User, act, inner, keyboard, keys, renderer_bytes, show, sized, sooner};
use portos_agent::memory::{Guard, Limits};
use std::path::PathBuf;
use std::time::Instant;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::Window;
use wry::WebView;

pub(super) fn run(event_loop: EventLoop<User>, window: Window, webview: WebView, state_dir: PathBuf, wifedive: bool) -> ! {
    #[cfg(windows)]
    let (mut hotkey, presses) = (portos_agent::hotkey::Hotkey::default(), event_loop.create_proxy());
    let fronts = event_loop.create_proxy();
    let mut keyboard = wifedive.then(|| keyboard::Keyboard::watch(move |ours| drop(fronts.send_event(User::Front(ours)))));
    // When to come back to the keyboard (focus_back::Handback::turn).
    let mut retry: Option<Instant> = None;
    // The character's shapes (from the page), and the window's size in
    // logical pixels, kept as it changes so a move to a monitor with
    // another scale keeps it.
    let mut ratios = None;
    let mut size = inner(&window);
    let mut guard = Guard::new(Limits::default());
    let mut spot = Spot::default();
    event_loop.run(move |event, _, flow| {
        #[cfg(windows)]
        if wifedive {
            shortcut(&event, &mut hotkey, &presses, &webview);
        }
        *flow = spot.flush(&state_dir, matches!(event, Event::LoopDestroyed));
        if retry.is_some_and(|at| Instant::now() >= at) {
            retry = None;
            if let Some(k) = keyboard.as_mut() {
                let steps = k.turn();
                keys(&window, &webview, k, steps, &mut retry);
            }
        }
        match event {
            // The page's spot, not the frame's: the one it opens at.
            Event::WindowEvent { event: WindowEvent::Moved(at), .. } => {
                if let Some(f) = spot.moved(window.inner_position().unwrap_or(at)) {
                    *flow = f;
                }
            }
            Event::UserEvent(User::Memory(report)) => act(&webview, guard.report(Instant::now(), report, renderer_bytes())),
            Event::UserEvent(User::Tick) => {
                let showing = window.is_visible() && !window.is_minimized();
                act(&webview, guard.tick(Instant::now(), renderer_bytes(), showing));
            }
            Event::UserEvent(User::Drag) => {
                spot.by_you = true;
                let _ = window.drag_window();
            }
            Event::UserEvent(User::Size(request)) => sized(&window, &state_dir, request, &mut ratios, &mut size),
            Event::WindowEvent { event: WindowEvent::Resized(physical), .. } => {
                let s = physical.to_logical::<f64>(window.scale_factor());
                if s.width > 0.0 && s.height > 0.0 {
                    size = Size { width: s.width, height: s.height };
                }
            }
            // Dragged to a monitor with another scale: the same logical size.
            Event::WindowEvent { event: WindowEvent::ScaleFactorChanged { scale_factor, new_inner_size }, .. } => {
                *new_inner_size = LogicalSize::new(size.width, size.height).to_physical(scale_factor);
            }
            Event::UserEvent(User::Show) => show(&window, keyboard.is_none()),
            Event::UserEvent(User::Minimize) => window.set_minimized(true),
            Event::UserEvent(User::Close) | Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *flow = ControlFlow::Exit,
            other => focus(&other, &window, &webview, &mut keyboard, &mut retry),
        }
        if let Some(at) = retry {
            *flow = sooner(*flow, at);
        }
    })
}

fn focus(
    event: &Event<'_, User>,
    window: &Window,
    webview: &WebView,
    keyboard: &mut Option<keyboard::Keyboard>,
    retry: &mut Option<Instant>,
) {
    let Some(k) = keyboard.as_mut() else { return };
    let steps = match event {
        Event::WindowEvent { event: WindowEvent::Focused(active), .. } | Event::UserEvent(User::Front(active)) => k.hand.focused(*active),
        Event::UserEvent(User::Typing(on)) => k.hand.typing(*on),
        _ => return,
    };
    keys(window, webview, k, steps, retry);
}

#[cfg(windows)]
fn shortcut(
    event: &Event<'_, User>,
    hotkey: &mut portos_agent::hotkey::Hotkey,
    presses: &tao::event_loop::EventLoopProxy<User>,
    webview: &WebView,
) {
    match event {
        Event::UserEvent(User::Hotkey(target)) => {
            let proxy = presses.clone();
            let target = *target;
            let result = hotkey.follow(target, move |press| {
                if let Some(target) = target {
                    drop(proxy.send_event(User::Press(target, press)));
                }
            });
            if let (Some(target), Some(result)) = (target, result) {
                let report = portos_agent::hotkey::registration_report(target, result);
                let _ = webview.evaluate_script(&format!("window.portosHotkeyReport?.({report})"));
            }
        }
        Event::UserEvent(User::Press(target, press)) if hotkey.owns(*target) => {
            let _ = webview.evaluate_script(&portos_agent::hotkey::press_script(*press));
        }
        Event::LoopDestroyed => {
            hotkey.follow(None, |_| {});
        }
        _ => {}
    }
}
