//! Why a capture could not start or stopped: plain data, built and tested on every OS.

// The ScreenCaptureKit side (`sck`) is its only user; the mapping is tested on every OS.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::io;
use std::path::Path;

/// Why the screen cannot be captured.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CaptureError {
    /// Screen Recording is not granted to this process (or was revoked while capturing).
    #[error(
        "Screen Recording is not granted: grant Screen Recording to {app} in System Settings > Privacy & Security, then start it again"
    )]
    NotGranted {
        /// The app the grant belongs to, as System Settings lists it.
        app: String,
    },
    /// No display to capture, or not the one asked for (unplugged, or a wrong id).
    #[error("{}", match .id { Some(id) => format!("display {id} is not connected"), None => "no display is connected".to_owned() })]
    NoDisplay {
        /// The display asked for, if one was.
        id: Option<u32>,
    },
    /// Not macOS, or a macOS without ScreenCaptureKit (before 12.3).
    #[error("screen capture with ScreenCaptureKit needs macOS 12.3 or later")]
    Unsupported,
    /// ScreenCaptureKit refused or failed for another reason, in its own words.
    #[error("the screen cannot be captured: {0}")]
    Failed(String),
}

impl CaptureError {
    /// A stable `snake_case` name for this error, for a host's typed error (`data.reason`).
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self {
            CaptureError::NotGranted { .. } => "screen_recording_not_granted",
            CaptureError::NoDisplay { .. } => "display_not_found",
            CaptureError::Unsupported => "platform_unsupported",
            CaptureError::Failed(_) => "capture_failed",
        }
    }
}

impl From<CaptureError> for io::Error {
    fn from(e: CaptureError) -> io::Error {
        let kind = match e {
            CaptureError::NotGranted { .. } => io::ErrorKind::PermissionDenied,
            CaptureError::NoDisplay { .. } => io::ErrorKind::NotFound,
            CaptureError::Unsupported => io::ErrorKind::Unsupported,
            CaptureError::Failed(_) => io::ErrorKind::Other,
        };
        io::Error::new(kind, e)
    }
}

/// `SCStreamErrorUserDeclined`: the person declined, or has not granted, Screen Recording.
pub(crate) const USER_DECLINED: isize = -3801;
/// `SCStreamErrorNoDisplayList` and `SCStreamErrorNoCaptureSource`.
const NO_DISPLAY: [isize; 2] = [-3814, -3815];

/// A ScreenCaptureKit error (`SCStreamErrorDomain` code and description) as a [`CaptureError`].
/// `display` is the display being captured, if any.
pub(crate) fn from_stream_error(code: isize, description: &str, display: Option<u32>, app: impl FnOnce() -> String) -> CaptureError {
    match code {
        USER_DECLINED => CaptureError::NotGranted { app: app() },
        c if NO_DISPLAY.contains(&c) => CaptureError::NoDisplay { id: display },
        _ => CaptureError::Failed(format!("{description} (ScreenCaptureKit error {code})")),
    }
}

/// The app a Screen Recording grant belongs to, for `exe`: the enclosing `.app` bundle's name when
/// there is one, otherwise the executable's file name. (A command-line tool started from a
/// terminal is attributed to that terminal by macOS; the name still tells the person what ran.)
#[must_use]
pub(crate) fn app_name_from(exe: &Path) -> String {
    let bundle = exe.ancestors().find_map(|p| p.extension().filter(|e| e.eq_ignore_ascii_case("app")).and(p.file_stem()));
    bundle.or_else(|| exe.file_name()).map_or_else(|| "this app".to_owned(), |n| n.to_string_lossy().into_owned())
}

/// The app this process's Screen Recording grant belongs to ([`app_name_from`] of the running
/// executable).
#[must_use]
pub(crate) fn app_name() -> String {
    std::env::current_exe().map_or_else(|_| "this app".to_owned(), |exe| app_name_from(&exe))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_declined_stream_is_a_missing_grant_naming_the_app() {
        let e = from_stream_error(USER_DECLINED, "The user declined TCCs", Some(1), || "Port OS".into());
        assert_eq!(e, CaptureError::NotGranted { app: "Port OS".into() });
        assert_eq!(e.reason(), "screen_recording_not_granted");
        assert_eq!(
            e.to_string(),
            "Screen Recording is not granted: grant Screen Recording to Port OS in System Settings > Privacy & Security, then start it again"
        );
        assert_eq!(io::Error::from(e).kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_missing_display_names_the_one_asked_for() {
        for code in NO_DISPLAY {
            let e = from_stream_error(code, "no display", Some(7), String::new);
            assert_eq!(e, CaptureError::NoDisplay { id: Some(7) });
            assert_eq!(e.to_string(), "display 7 is not connected");
            assert_eq!(io::Error::from(e).kind(), io::ErrorKind::NotFound);
        }
        assert_eq!(CaptureError::NoDisplay { id: None }.to_string(), "no display is connected");
    }

    #[test]
    fn other_stream_errors_keep_their_words_and_code() {
        let e = from_stream_error(-3802, "Failed to start", None, String::new);
        assert_eq!(e, CaptureError::Failed("Failed to start (ScreenCaptureKit error -3802)".into()));
        assert_eq!(e.reason(), "capture_failed");
        assert_eq!(io::Error::from(CaptureError::Unsupported).kind(), io::ErrorKind::Unsupported);
        assert_eq!(CaptureError::Unsupported.reason(), "platform_unsupported");
    }

    #[test]
    fn the_app_is_the_enclosing_bundle_or_else_the_executable() {
        let bundled = PathBuf::from("/Applications/Port OS.app/Contents/MacOS/portos-tray");
        assert_eq!(app_name_from(&bundled), "Port OS");
        assert_eq!(app_name_from(&PathBuf::from("/usr/local/bin/skydive")), "skydive");
        assert_eq!(app_name_from(&PathBuf::from("/")), "this app");
        assert_ne!(app_name(), "");
    }
}
