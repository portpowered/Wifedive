//! The computer-use helper: serves a backend to the worker using the helper
//! protocol (`portos_computer_use::remote`).
//!
//! - `--backend <name>`: serves that backend on stdio: `native` (Windows, Linux
//!   or macOS) or `fake`, the deterministic fake.
//! - `--backend <name> --session <id>`: first registers that login session
//!   with a user-session broker (`portos_computer_use::broker`) on stdio.
//! - `--backend <name> --session <id> --connect <endpoint>`: dials the
//!   daemon's broker endpoint instead of using stdio.
//!
//! The test suites use all three with the fake across real process
//! boundaries. The helper's own consent checks land with the consent
//! prompt. The backend must be named explicitly, so a build can never
//! quietly serve the fake as if it were the real desktop.
//!
//! Exit codes: 0 when the worker disconnects, 1 when the broker cannot be
//! reached or refuses registration, 2 for a usage error.

use std::process::ExitCode;

use portos_computer_use::{LocalBackend, broker, serve_backend};

const USAGE: &str = "usage: portos-computer-use-helper --backend <native|fake> [--session <login-session> [--connect <broker-endpoint>]]";

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (backend, session, endpoint) = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["--backend", name] => (name.to_string(), None, None),
        ["--backend", name, "--session", session] => (name.to_string(), Some(session.to_string()), None),
        ["--backend", name, "--session", session, "--connect", endpoint] => {
            (name.to_string(), Some(session.to_string()), Some(endpoint.to_string()))
        }
        ["--help" | "-h"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => return usage(),
    };
    let Some(backend) = LocalBackend::named(&backend) else {
        eprintln!("portos-computer-use-helper: unknown backend {backend:?}; this build has: {}", LocalBackend::KINDS.join(", "));
        return usage();
    };
    let stdio = || tokio::io::join(tokio::io::stdin(), tokio::io::stdout());
    let peer = match (session, endpoint) {
        (None, _) => {
            let (r, w) = tokio::io::split(stdio());
            serve_backend(backend, r, w)
        }
        (Some(session), endpoint) => {
            let registered = match &endpoint {
                None => broker::register_helper(Box::new(stdio()) as portos_computer_use::transport::BoxStream, &session).await,
                Some(endpoint) => broker::connect_helper(endpoint, &session).await,
            };
            match registered {
                Ok((_, link)) => {
                    let (r, w) = tokio::io::split(link);
                    serve_backend(backend, r, w)
                }
                Err(e) => {
                    eprintln!("portos-computer-use-helper: the broker refused session {session}: {}", e.message);
                    return ExitCode::from(1);
                }
            }
        }
    };
    peer.closed().await;
    peer.close().await;
    ExitCode::SUCCESS
}
