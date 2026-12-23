//! The session resolver (platform plan section 5, test F13): the X11 display of this user's
//! interactive login, or a typed refusal.
//!
//! A process started inside the login (a terminal, the user-session daemon) has `DISPLAY` and
//! usually `XAUTHORITY` in its environment, and they win. A process with neither (a service, an
//! SSH shell) is bound only to a login that `systemd-logind` reports for the same user as **active,
//! local and graphical on X11**, with the `DISPLAY` that login set; its `XAUTHORITY` is read from
//! a process of that login (same user only). Anything else is refused: a pure Wayland login
//! ([`SessionErrorKind::Wayland`]), or no interactive login at all
//! ([`SessionErrorKind::NoInteractiveSession`]: a service never gets a desktop it cannot verify).
//!
//! The rules ([`resolve_with`]) are plain code, built and tested on every OS; [`resolve`] reads
//! the environment, `/run/systemd/sessions` and `/proc` on Linux.

use std::fmt;
use std::path::PathBuf;

use crate::display::{NO_DISPLAY, WAYLAND};

/// The X11 display to use and the authority file that opens it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct X11Session {
    /// The display name (`:0`, `:1.0`).
    pub display: String,
    /// The `MIT-MAGIC-COOKIE-1` file; `None` uses `XAUTHORITY` or `~/.Xauthority` as Xlib does.
    pub xauthority: Option<PathBuf>,
    /// Where the binding came from.
    pub source: SessionSource,
}

/// Where an [`X11Session`] came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionSource {
    /// This process's own `DISPLAY`: it runs inside the login.
    Environment,
    /// The active local X11 login `systemd-logind` reports for this user (its session ID).
    Login(String),
    /// Given by the caller (a test's own Xvfb).
    Given,
}

impl X11Session {
    /// A display the caller names (a test's private Xvfb), with no authority file.
    #[must_use]
    pub fn given(display: impl Into<String>) -> X11Session {
        X11Session { display: display.into(), xauthority: None, source: SessionSource::Given }
    }
}

/// Why there is no X11 display to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionErrorKind {
    /// A Wayland login with no X11 display (`DISPLAY`): not supported yet.
    Wayland,
    /// No display and no login at all (a console with no graphical session).
    NoDisplay,
    /// No display in this process, and no active, local X11 login of this user to bind to: a
    /// service or a remote shell, which never gets the desktop.
    NoInteractiveSession,
}

/// A refused binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionError {
    pub kind: SessionErrorKind,
    pub message: String,
}

impl SessionError {
    fn new(kind: SessionErrorKind, message: impl Into<String>) -> SessionError {
        SessionError { kind, message: message.into() }
    }

    /// The typed reason a caller reports (`data.reason`).
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self.kind {
            SessionErrorKind::Wayland => "PLATFORM_UNSUPPORTED",
            SessionErrorKind::NoDisplay => "SCREEN_CAPTURE_UNAVAILABLE",
            SessionErrorKind::NoInteractiveSession => "NO_INTERACTIVE_SESSION",
        }
    }
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SessionError {}

impl From<SessionError> for std::io::Error {
    /// `Unsupported` for Wayland, `NotFound` for no display, `PermissionDenied` for a service with
    /// no interactive login.
    fn from(e: SessionError) -> std::io::Error {
        let kind = match e.kind {
            SessionErrorKind::Wayland => std::io::ErrorKind::Unsupported,
            SessionErrorKind::NoDisplay => std::io::ErrorKind::NotFound,
            SessionErrorKind::NoInteractiveSession => std::io::ErrorKind::PermissionDenied,
        };
        std::io::Error::new(kind, e.message)
    }
}

/// The message for a process with no display and no login to bind to.
pub const NO_INTERACTIVE_SESSION: &str = "no interactive X11 login for this user: DISPLAY is not set and systemd-logind reports no \
     active, local X11 session; a service or a remote shell never gets the desktop (run it inside the login, or start the login)";

/// One login, as `systemd-logind` writes it in `/run/systemd/sessions/<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoginSession {
    pub id: String,
    pub uid: Option<u32>,
    pub active: bool,
    pub remote: bool,
    /// `CLASS`: `user`, `greeter`, `lock-screen`, `background`, …
    pub class: String,
    /// `TYPE`: `x11`, `wayland`, `tty`, `mir`, `unspecified`.
    pub kind: String,
    /// `DISPLAY`, for an X11 login.
    pub display: Option<String>,
}

impl LoginSession {
    /// Parses a `KEY=VALUE` session file.
    #[must_use]
    pub fn parse(id: &str, text: &str) -> LoginSession {
        let mut s = LoginSession { id: id.to_owned(), ..LoginSession::default() };
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            match key.trim() {
                "UID" => s.uid = value.trim().parse().ok(),
                "ACTIVE" => s.active = value.trim() == "1",
                "REMOTE" => s.remote = value.trim() == "1",
                "CLASS" => value.trim().clone_into(&mut s.class),
                "TYPE" => value.trim().clone_into(&mut s.kind),
                "DISPLAY" => s.display = Some(value.trim().to_owned()).filter(|d| !d.is_empty()),
                _ => {}
            }
        }
        s
    }

    fn interactive_for(&self, uid: u32) -> bool {
        self.uid == Some(uid) && self.active && !self.remote && (self.class.is_empty() || self.class == "user")
    }
}

/// The rules. `var` reads this process's environment, `uid` is its user, `logins` are the
/// logins `systemd-logind` reports, and `xauthority_of` finds the authority file a login's
/// processes use.
pub fn resolve_with(
    var: impl Fn(&str) -> Option<String>,
    uid: u32,
    logins: &[LoginSession],
    xauthority_of: impl Fn(&LoginSession) -> Option<PathBuf>,
) -> Result<X11Session, SessionError> {
    let set = |name: &str| var(name).filter(|v| !v.trim().is_empty());
    if let Some(display) = set("DISPLAY") {
        return Ok(X11Session { display, xauthority: set("XAUTHORITY").map(PathBuf::from), source: SessionSource::Environment });
    }
    let wayland_env = set("WAYLAND_DISPLAY").is_some() || set("XDG_SESSION_TYPE").is_some_and(|t| t.eq_ignore_ascii_case("wayland"));
    if wayland_env {
        return Err(SessionError::new(SessionErrorKind::Wayland, WAYLAND));
    }
    let mine: Vec<&LoginSession> = logins.iter().filter(|s| s.interactive_for(uid)).collect();
    if let Some(login) = mine.iter().find(|s| s.kind == "x11" && s.display.is_some()) {
        let display = login.display.clone().unwrap_or_default();
        return Ok(X11Session { display, xauthority: xauthority_of(login), source: SessionSource::Login(login.id.clone()) });
    }
    if mine.iter().any(|s| s.kind == "wayland") {
        return Err(SessionError::new(SessionErrorKind::Wayland, WAYLAND));
    }
    if logins.is_empty() && set("INVOCATION_ID").is_none() {
        // No logind logins at all and not a systemd service: plainly no display.
        return Err(SessionError::new(SessionErrorKind::NoDisplay, NO_DISPLAY));
    }
    Err(SessionError::new(SessionErrorKind::NoInteractiveSession, NO_INTERACTIVE_SESSION))
}

/// The value of `name` in a process environment block (`/proc/<pid>/environ`: `NAME=value\0…`).
#[must_use]
pub fn environ_var(environ: &[u8], name: &str) -> Option<String> {
    environ.split(|b| *b == 0).find_map(|entry| {
        let entry = std::str::from_utf8(entry).ok()?;
        let (k, v) = entry.split_once('=')?;
        (k == name).then(|| v.to_owned())
    })
}

/// This process's binding, from its environment and (with no `DISPLAY`) `systemd-logind`.
///
/// # Errors
/// [`SessionError`]: Wayland, no display, or no interactive login to bind to.
#[cfg(target_os = "linux")]
pub fn resolve() -> Result<X11Session, SessionError> {
    let uid = rustix::process::getuid().as_raw();
    let logins = read_logins();
    resolve_with(|name| std::env::var(name).ok(), uid, &logins, |login| xauthority_from_processes(uid, login))
}

#[cfg(target_os = "linux")]
fn read_logins() -> Vec<LoginSession> {
    let Ok(dir) = std::fs::read_dir("/run/systemd/sessions") else { return Vec::new() };
    let mut logins: Vec<LoginSession> = dir
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            let reference = std::path::Path::new(&id).extension().is_some_and(|x| x.eq_ignore_ascii_case("ref"));
            (!reference).then(|| std::fs::read_to_string(e.path()).ok().map(|text| LoginSession::parse(&id, &text)))?
        })
        .collect();
    logins.sort_by(|a, b| a.id.cmp(&b.id));
    logins
}

/// The `XAUTHORITY` of a process of this user in `login` (its `XDG_SESSION_ID`, or the same
/// `DISPLAY`). Only this user's processes are read.
#[cfg(target_os = "linux")]
fn xauthority_from_processes(uid: u32, login: &LoginSession) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    let dir = std::fs::read_dir("/proc").ok()?;
    for entry in dir.filter_map(Result::ok) {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if entry.metadata().map(|m| m.uid()).ok() != Some(uid) {
            continue;
        }
        let Ok(environ) = std::fs::read(entry.path().join("environ")) else { continue };
        let in_login = environ_var(&environ, "XDG_SESSION_ID").as_deref() == Some(login.id.as_str())
            || (login.display.is_some() && environ_var(&environ, "DISPLAY") == login.display);
        if let Some(path) = in_login.then(|| environ_var(&environ, "XAUTHORITY")).flatten().filter(|p| !p.is_empty()) {
            return Some(PathBuf::from(path));
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| vars.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_owned())
    }

    fn login(text: &str) -> LoginSession {
        LoginSession::parse("4", text)
    }

    const X11: &str =
        "UID=1000\nUSER=someone\nACTIVE=1\nIS_DISPLAY=1\nSTATE=active\nREMOTE=0\nTYPE=x11\nCLASS=user\nDISPLAY=:0\nLEADER=812\n";

    #[test]
    fn a_session_file_parses() {
        let s = login(X11);
        assert_eq!((s.uid, s.active, s.remote, s.class.as_str(), s.kind.as_str()), (Some(1000), true, false, "user", "x11"));
        assert_eq!(s.display.as_deref(), Some(":0"));
        assert_eq!(login("TYPE=tty\nDISPLAY=\n").display, None);
    }

    #[test]
    fn the_environment_wins() {
        let s = resolve_with(env(&[("DISPLAY", ":1"), ("XAUTHORITY", "/run/user/1000/xauth")]), 1000, &[], |_| None).unwrap();
        assert_eq!(s.display, ":1");
        assert_eq!(s.xauthority, Some(PathBuf::from("/run/user/1000/xauth")));
        assert_eq!(s.source, SessionSource::Environment);
        // DISPLAY wins over Wayland too (Xwayland).
        let s = resolve_with(env(&[("DISPLAY", ":0"), ("WAYLAND_DISPLAY", "wayland-0")]), 1000, &[], |_| None).unwrap();
        assert_eq!((s.display.as_str(), s.xauthority), (":0", None));
    }

    #[test]
    fn a_service_binds_to_the_users_active_local_x11_login() {
        let logins = [login(X11)];
        let s = resolve_with(env(&[("INVOCATION_ID", "abc")]), 1000, &logins, |l| Some(PathBuf::from(format!("/run/user/1000/{}", l.id))))
            .unwrap();
        assert_eq!(s.display, ":0");
        assert_eq!(s.xauthority, Some(PathBuf::from("/run/user/1000/4")));
        assert_eq!(s.source, SessionSource::Login("4".into()));
    }

    #[test]
    fn a_service_with_no_interactive_login_is_refused() {
        let other_user = login(&X11.replace("UID=1000", "UID=1001"));
        let inactive = login(&X11.replace("ACTIVE=1", "ACTIVE=0"));
        let remote = login(&X11.replace("REMOTE=0", "REMOTE=1"));
        let greeter = login(&X11.replace("CLASS=user", "CLASS=greeter"));
        let tty = login("UID=1000\nACTIVE=1\nREMOTE=0\nTYPE=tty\nCLASS=user\n");
        for logins in [vec![], vec![other_user], vec![inactive], vec![remote], vec![greeter], vec![tty]] {
            let e = resolve_with(env(&[("INVOCATION_ID", "abc")]), 1000, &logins, |_| None).unwrap_err();
            assert_eq!(e.kind, SessionErrorKind::NoInteractiveSession, "{logins:?}");
            assert_eq!(e.reason(), "NO_INTERACTIVE_SESSION");
            assert_eq!(std::io::Error::from(e).kind(), std::io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn wayland_is_refused_from_the_environment_or_the_login() {
        let e = resolve_with(env(&[("WAYLAND_DISPLAY", "wayland-0")]), 1000, &[], |_| None).unwrap_err();
        assert_eq!((e.kind, e.reason()), (SessionErrorKind::Wayland, "PLATFORM_UNSUPPORTED"));
        let wayland = login(&X11.replace("TYPE=x11", "TYPE=wayland").replace("DISPLAY=:0\n", ""));
        let e = resolve_with(env(&[]), 1000, &[wayland], |_| None).unwrap_err();
        assert_eq!(e.kind, SessionErrorKind::Wayland);
    }

    #[test]
    fn no_logind_and_no_service_is_plainly_no_display() {
        let e = resolve_with(env(&[]), 1000, &[], |_| None).unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (SessionErrorKind::NoDisplay, NO_DISPLAY));
    }

    #[test]
    fn environ_blocks_are_read_by_name() {
        let block = b"HOME=/home/a\0XAUTHORITY=/run/user/1000/gdm/Xauthority\0DISPLAY=:0\0";
        assert_eq!(environ_var(block, "XAUTHORITY").as_deref(), Some("/run/user/1000/gdm/Xauthority"));
        assert_eq!(environ_var(block, "DISPLAY").as_deref(), Some(":0"));
        assert_eq!(environ_var(block, "XDG_SESSION_ID"), None);
    }
}
