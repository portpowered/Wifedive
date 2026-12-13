//! Opening the link page in the user's browser during `portos cloud link`.
//!
//! Only an `https://` address from the token service is opened, only when a
//! person is at the terminal (stderr is a terminal) and a desktop exists,
//! and never with `--no-browser`. The address is always printed as well, so
//! a browser that fails to open costs nothing.

use std::process::{Command, Stdio};

/// What `cloud link` knows when it decides.
#[derive(Debug, Clone, Copy)]
pub struct Context {
    pub no_browser: bool,
    pub stderr_is_terminal: bool,
    pub has_desktop: bool,
}

impl Context {
    pub fn current(no_browser: bool) -> Self {
        use std::io::IsTerminal;
        Self { no_browser, stderr_is_terminal: std::io::stderr().is_terminal(), has_desktop: has_desktop() }
    }
}

/// Whether to open `url`.
pub fn should_open(url: &str, cx: Context) -> bool {
    !cx.no_browser && cx.stderr_is_terminal && cx.has_desktop && is_plain_https(url)
}

/// `https://` with no whitespace, control or quote characters, so it reaches
/// the opener as one argument and cannot be read as an option or a command.
fn is_plain_https(url: &str) -> bool {
    url.len() > "https://".len()
        && url.starts_with("https://")
        && url.chars().all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '`' | '\\' | '<' | '>' | '|' | '^'))
}

/// The opener for `os` (`std::env::consts::OS`). It is run directly, never
/// through a shell.
pub fn command_for(os: &str, url: &str) -> Option<(&'static str, Vec<String>)> {
    match os {
        // `start` would go through cmd.exe, which treats `&` in a URL as a
        // command separator; the URL protocol handler takes it as is.
        "windows" => Some(("rundll32", vec!["url.dll,FileProtocolHandler".to_owned(), url.to_owned()])),
        "macos" => Some(("open", vec![url.to_owned()])),
        "linux" | "freebsd" | "openbsd" | "netbsd" | "dragonfly" => Some(("xdg-open", vec![url.to_owned()])),
        _ => None,
    }
}

/// Whether `portos cloud link` signs in through the browser by default: a
/// desktop session, not reached over SSH.
pub fn desktop_session() -> bool {
    has_desktop() && std::env::var_os("SSH_CONNECTION").is_none_or(|v| v.is_empty())
}

/// Opens a browser sign-in page unless `--no-browser`. Unlike the
/// device-code page, a person need not be at a terminal: the tray runs the
/// sign-in with no terminal, and only a browser can finish it. Still only
/// a plain `https://` address on a desktop.
pub fn open_sign_in(url: &str, no_browser: bool) -> bool {
    open(url, Context { no_browser, stderr_is_terminal: true, has_desktop: has_desktop() })
}

/// Windows and macOS sessions have a desktop; elsewhere an X11 or Wayland
/// display must be set (not over plain SSH).
fn has_desktop() -> bool {
    match std::env::consts::OS {
        "windows" | "macos" => true,
        _ => {
            std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        }
    }
}

/// Opens `url` if [`should_open`] allows it. Returns whether an opener was
/// started; the caller has already printed the address either way.
pub fn open(url: &str, cx: Context) -> bool {
    if !should_open(url, cx) {
        return false;
    }
    let Some((program, args)) = command_for(std::env::consts::OS, url) else { return false };
    match Command::new(program).args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(mut child) => {
            // Reap the opener so it does not linger; it exits once it has
            // handed the URL to the browser.
            std::thread::spawn(move || child.wait());
            true
        }
        Err(e) => {
            tracing::debug!(error = %e, program, "cannot open a browser");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT_DESK: Context = Context { no_browser: false, stderr_is_terminal: true, has_desktop: true };

    #[test]
    fn opens_only_https_for_a_person_at_a_desktop() {
        let url = "https://portoperatingsystem.com/device?user_code=ABCD-EFGH&x=1";
        assert!(should_open(url, AT_DESK));
        assert!(!should_open(url, Context { no_browser: true, ..AT_DESK }), "--no-browser");
        assert!(!should_open(url, Context { stderr_is_terminal: false, ..AT_DESK }), "scripts and tests");
        assert!(!should_open(url, Context { has_desktop: false, ..AT_DESK }), "SSH without a display");
        for bad in [
            "http://127.0.0.1:8080/device",
            "file:///etc/passwd",
            "https://",
            "https://example.com/a b",
            "https://example.com/\"&calc",
            "https://example.com/\n",
            "-https://example.com",
            "javascript:alert(1)",
        ] {
            assert!(!should_open(bad, AT_DESK), "{bad:?}");
        }
    }

    #[test]
    fn the_opener_takes_the_url_as_one_argument_without_a_shell() {
        let url = "https://portoperatingsystem.com/device?a=1&b=2";
        let (program, args) = command_for("windows", url).unwrap();
        assert_eq!((program, args.last().map(String::as_str)), ("rundll32", Some(url)));
        assert_eq!(command_for("macos", url), Some(("open", vec![url.to_owned()])));
        assert_eq!(command_for("linux", url), Some(("xdg-open", vec![url.to_owned()])));
        assert_eq!(command_for("android", url), None);
        for os in ["windows", "macos", "linux"] {
            let (program, _) = command_for(os, url).unwrap();
            assert!(!["cmd", "sh", "bash", "powershell"].contains(&program));
        }
    }
}
