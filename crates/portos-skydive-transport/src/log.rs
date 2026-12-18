//! The Skydive worker's log filter (I13). str0m and the crates it drives print STUN usernames, ICE
//! credentials and DTLS detail at debug and trace, so whatever `PORTOS_LOG` or `RUST_LOG` asks
//! for, their lines above `info` are dropped. The cap is a second filter after the user's, not a
//! directive in it, so no spec (`trace`, `str0m=trace`, `is::agent=debug`) can lift it.

use tracing::{Level, Metadata};
use tracing_subscriber::filter::{EnvFilter, FilterExt, filter_fn};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, fmt};

/// Target prefixes held at `info` and below: str0m (`str0m`, `str0m_proto`,
/// `str0m_rust_crypto`), its ICE agent (`is`), DTLS (`dimpl`) and SCTP (`sctp_proto`).
pub const CAPPED_TARGETS: &[&str] = &["str0m", "is", "dimpl", "sctp_proto"];

/// The spec used when neither variable is set or the one set does not parse.
pub const DEFAULT_SPEC: &str = "info";

/// Whether `target` belongs to a capped crate: the crate name itself or a module in it.
#[must_use]
pub fn is_capped(target: &str) -> bool {
    CAPPED_TARGETS.iter().any(|c| {
        target.strip_prefix(c).is_some_and(|rest| rest.is_empty() || rest.starts_with("::") || (*c == "str0m" && rest.starts_with('_')))
    })
}

/// Whether a line passes the cap.
#[must_use]
pub fn under_cap(meta: &Metadata<'_>) -> bool {
    !is_capped(meta.target()) || *meta.level() <= Level::INFO
}

/// The spec the worker logs with: `PORTOS_LOG`, else `RUST_LOG` (the plugin host passes only
/// that one on), else [`DEFAULT_SPEC`].
#[must_use]
pub fn env_spec() -> String {
    spec_from(std::env::var("PORTOS_LOG").ok(), std::env::var("RUST_LOG").ok())
}

/// [`env_spec`] from the two variables' values.
#[must_use]
pub fn spec_from(portos_log: Option<String>, rust_log: Option<String>) -> String {
    [portos_log, rust_log].into_iter().flatten().find(|v| !v.trim().is_empty()).unwrap_or_else(|| DEFAULT_SPEC.to_owned())
}

/// A subscriber that writes `spec`'s lines to `writer`, without colour, with the cap applied.
pub fn subscriber<W>(spec: &str, writer: W) -> impl tracing::Subscriber + Send + Sync + 'static
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let user = EnvFilter::try_new(spec).unwrap_or_else(|_| EnvFilter::new(DEFAULT_SPEC));
    let layer = fmt::layer().with_writer(writer).with_ansi(false).with_filter(user.and(filter_fn(under_cap)));
    tracing_subscriber::registry().with(layer)
}

/// Installs the capped subscriber on stderr (which the plugin host forwards to its log) with
/// [`env_spec`]. False when a subscriber was already set.
pub fn init_stderr() -> bool {
    subscriber(&env_spec(), std::io::stderr).try_init().is_ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::{Arc, Mutex};

    use super::{is_capped, spec_from, subscriber};

    #[test]
    fn portos_log_wins_then_rust_log_then_info() {
        let s = |v: &str| Some(v.to_owned());
        assert_eq!(spec_from(s("debug"), s("trace")), "debug");
        assert_eq!(spec_from(s(" "), s("trace")), "trace");
        assert_eq!(spec_from(None, None), "info");
    }

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_capped_targets_are_the_crates_and_their_modules_only() {
        for t in ["str0m", "str0m::ice_", "str0m_proto", "str0m_rust_crypto::dtls", "is", "is::agent", "dimpl::server", "sctp_proto"] {
            assert!(is_capped(t), "{t}");
        }
        for t in ["isolate", "island::x", "portos_skydive_transport::connect", "dimplex", "sctp_protocol"] {
            assert!(!is_capped(t), "{t}");
        }
    }

    #[test]
    fn no_spec_lifts_str0m_or_is_above_info() {
        for spec in ["trace", "str0m=trace", "is=trace,str0m::ice=debug", "debug,is::agent=trace", "not a spec ["] {
            let capture = Capture::default();
            let writer = capture.clone();
            tracing::subscriber::with_default(subscriber(spec, move || writer.clone()), || {
                tracing::debug!(target: "str0m::ice_", "ufrag DEBUG-LINE");
                tracing::trace!(target: "is::agent", "pwd TRACE-LINE");
                tracing::trace!(target: "str0m_proto", "TRACE-LINE");
                tracing::debug!(target: "dimpl", "DEBUG-LINE");
                tracing::info!(target: "str0m", "str0m INFO-LINE");
                tracing::info!(target: "portos_skydive_transport", "ours INFO-LINE");
            });
            let out = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
            assert!(!out.contains("DEBUG-LINE") && !out.contains("TRACE-LINE"), "{spec}: {out}");
            if spec == "trace" {
                assert!(out.contains("str0m INFO-LINE") && out.contains("ours INFO-LINE"), "{out}");
            }
        }
    }
}
