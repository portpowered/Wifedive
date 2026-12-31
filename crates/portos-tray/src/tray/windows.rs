//! The tray's windows: the setup page and the Droid settings window, each a
//! wry webview on the page's own protocol, and the tray icon's picture.

use super::{
    Agents, Arc, Cow, EventLoopWindowTarget, Home, ICON, Icon, Instant, LogicalSize, ORIGIN, PermissionKind, PermissionResponse, Proxy,
    Request, Response, User, WebContext, WebView, WebViewBuilder, Window, WindowBuilder, first_run, page, settings,
};

pub(super) fn icon() -> Result<Icon, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(ICON));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("the tray icon is too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let pixels = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => pixels.to_vec(),
        png::ColorType::Rgb => pixels.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect(),
        png::ColorType::GrayscaleAlpha => pixels.as_chunks::<2>().0.iter().flat_map(|&[g, a]| [g, g, g, a]).collect(),
        png::ColorType::Grayscale => pixels.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return Err("the tray icon is an indexed PNG".into()),
    };
    Icon::from_rgba(rgba, info.width, info.height).map_err(|e| e.to_string())
}

/// Opens a sign-in link in the user's browser (as `portos cloud link` does).
pub(super) fn open_url(url: &str) {
    if !page::is_plain_https(url) {
        return;
    }
    let mut c = if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler").arg(url);
        c
    } else {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    if let Ok(mut child) = c.spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// Shows `dir` in the file manager (made first if it is not there yet).
pub(super) fn open_folder(dir: &std::path::Path) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let program = if cfg!(windows) { "explorer.exe" } else { "open" };
    if let Ok(mut child) = std::process::Command::new(program).arg(dir).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// Opens a local file with its default program: a timeline page, in the browser.
pub(super) fn open_file(path: &std::path::Path) {
    let program = if cfg!(windows) { "explorer.exe" } else { "open" };
    if let Ok(mut child) = std::process::Command::new(program).arg(path).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// The page's files.
pub(super) fn serve(agents: &Agents, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let file = page::serve(request.uri().path(), agents);
    Response::builder()
        .status(file.status)
        .header("Content-Type", file.kind)
        .body(file.body)
        .unwrap_or_else(|_| Response::new(Cow::Borrowed(&b""[..])))
}

/// What the window shows (the page's `view`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum View {
    /// The first start and Setup...: starting, then the setup steps.
    Setup,
    /// Choose agent...: starting, then the agents.
    Agents,
    /// Port OS starting, or why it did not.
    Boot,
}

impl View {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Agents => "agents",
            Self::Boot => "boot",
        }
    }

    pub(super) fn title(self) -> String {
        match self {
            Self::Setup => format!("Set up {}", portos_config::PRODUCT_NAME),
            Self::Agents => "Choose your agent".to_owned(),
            Self::Boot => portos_config::PRODUCT_NAME.to_owned(),
        }
    }
}

pub(super) struct Setup {
    pub(super) grok: Option<super::grok::Job>,
    pub(super) completion: first_run::Completion,
    pub(super) window: Window,
    pub(super) webview: WebView,
    /// Kept as long as the webview (dropped after it): its data folder,
    /// [`first_run::webview_data_dir`], in the home.
    _context: WebContext,
    pub(super) view: View,
}

/// A window as `spec` says, with the title bar's usual buttons: minimize,
/// maximize (on macOS, full screen) and close.
pub(super) fn window_builder(title: &str, spec: page::Window) -> WindowBuilder {
    WindowBuilder::new()
        .with_title(title)
        .with_inner_size(LogicalSize::new(spec.size.0, spec.size.1))
        .with_min_inner_size(LogicalSize::new(spec.min_size.0, spec.min_size.1))
        .with_resizable(spec.resizable)
        .with_minimizable(true)
        .with_maximizable(spec.maximizable)
        .with_closable(true)
        .with_window_icon(window_icon())
}

/// The Port OS icon for a window's title bar and taskbar button: the one
/// the build script puts in `portos-tray.exe` (group 1). Without it the
/// window shows the system's blank one.
#[cfg(windows)]
pub(super) fn window_icon() -> Option<tao::window::Icon> {
    use tao::platform::windows::IconExtWindows;
    tao::window::Icon::from_resource(1, None).ok()
}

#[cfg(not(windows))]
pub(super) fn window_icon() -> Option<tao::window::Icon> {
    None
}

pub(super) fn open_setup(
    target: &EventLoopWindowTarget<User>,
    proxy: &Proxy,
    agents: &Arc<Agents>,
    home: &Home,
    view: View,
    generation: u64,
) -> Result<Setup, String> {
    let window = window_builder(&view.title(), page::SETUP_WINDOW).build(target).map_err(|e| e.to_string())?;
    let proxy = proxy.clone();
    let ipc = setup_ipc(generation, move |event| proxy.send(event));
    let agents = agents.clone();
    // Not the webview's default data folder, beside `portos-tray.exe` in the
    // install folder.
    let mut context = WebContext::new(Some(first_run::webview_data_dir(home)));
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_custom_protocol("portos".into(), move |_, request| serve(&agents, &request))
        .with_url(format!("{ORIGIN}setup.html?view={}", view.name()))
        // A character says its first line when it comes into view (the
        // page shows a play button where it may not).
        .with_autoplay(true)
        // The microphone step tests the microphone in the page; nothing else.
        .with_permission_handler(|kind| match kind {
            PermissionKind::Microphone | PermissionKind::Autoplay => PermissionResponse::Allow,
            _ => PermissionResponse::Deny,
        })
        .with_ipc_handler(ipc)
        // Only the page itself: links open in the browser.
        .with_navigation_handler(|to| to.starts_with(ORIGIN))
        .build(&window)
        .map_err(|e| e.to_string())?;
    Ok(Setup { window, webview, _context: context, view, grok: None, completion: first_run::Completion::default() })
}

fn setup_ipc(generation: u64, post: impl Fn(User)) -> impl Fn(Request<String>) {
    move |request| post(User::PageCommand(generation, request.into_body().into()))
}

#[cfg(test)]
mod setup_tests;

/// The Droid settings window ([`settings`]), beside the setup window.
pub(super) struct SettingsWindow {
    pub(super) grok: Option<super::grok::Job>,
    pub(super) window: Window,
    pub(super) webview: WebView,
    _context: WebContext,
    /// When it was asked for: its timings in `tray.log` count from here.
    pub(super) asked: Instant,
}

/// The Droid settings window; `screen`: scrolled to its screen section once it shows it.
pub(super) fn open_settings(
    target: &EventLoopWindowTarget<User>,
    proxy: &Proxy,
    agents: &Arc<Agents>,
    home: &Home,
    screen: bool,
) -> Result<SettingsWindow, String> {
    let window = window_builder("Droid settings", settings::WINDOW).build(target).map_err(|e| e.to_string())?;
    let id = window.id();
    let proxy = proxy.clone();
    let agents = agents.clone();
    let mut context = WebContext::new(Some(first_run::webview_data_dir(home)));
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_custom_protocol("portos".into(), move |_, request| serve(&agents, &request))
        .with_url(format!("{ORIGIN}settings.html{}", if screen { "#screen" } else { "" }))
        // The microphone list needs the microphone's labels; nothing else.
        .with_permission_handler(|kind| match kind {
            PermissionKind::Microphone => PermissionResponse::Allow,
            _ => PermissionResponse::Deny,
        })
        .with_ipc_handler(move |request| proxy.send(User::SettingsCommand(id, request.into_body().into())))
        .with_navigation_handler(|to| to.starts_with(ORIGIN))
        .build(&window)
        .map_err(|e| e.to_string())?;
    Ok(SettingsWindow { window, webview, _context: context, asked: Instant::now(), grok: None })
}
