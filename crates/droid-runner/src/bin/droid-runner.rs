//! `droid-runner serve`: one run of a droid in a container (docker/droid-runner/README.md).

use std::net::IpAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use droid_model::Stop;
use droid_runner::log::{Log, LogFormat};
use droid_runner::serve::env::RunEnv;
use droid_runner::serve::instructions::Defaults;
use droid_runner::serve::real::{self, Options};
use droid_runner::serve::records::Records;
use portos_cloud::agent_runs::{Exit, ExitReason};

/// Runs a droid: an AI agent that drives one device.
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Runs until there is nothing left to do or the run is ended. Everything it needs comes in
    /// environment variables; it listens on no port.
    Serve {
        /// A STUN server (host:port) that tells this container its public address; repeat for more,
        /// which are asked in turn until one answers.
        #[arg(long, default_values = ["stun.cloudflare.com:3478", "global.stun.twilio.com:3478"])]
        stun: Vec<String>,
        /// What the log looks like: one JSON object a line on stdout, or text on stderr.
        #[arg(long, value_enum, default_value_t = LogFormat::Json)]
        log: LogFormat,
        /// A test: every address must be plain HTTP on this machine, and no real credential is used.
        /// Media goes from ADDRESS, one of this machine's.
        #[arg(long, value_name = "ADDRESS", num_args = 0..=1, require_equals = true, default_missing_value = "127.0.0.1")]
        loopback: Option<IpAddr>,
    },
    /// Prints the built-in instructions and effort as JSON: what a droid is told unless its owner
    /// replaced it in `RUN_CONFIG`.
    Instructions,
}

fn main() -> ExitCode {
    keep_to_itself();
    let (stun, log, loopback) = match Args::parse().command {
        Command::Serve { stun, log, loopback } => (stun, log, loopback),
        Command::Instructions => {
            println!("{:#}", serde_json::json!(Defaults::new()));
            return ExitCode::SUCCESS;
        }
    };
    let log = Log::stdout(log);
    // Before anything is logged: the log must know every secret first.
    let env = match RunEnv::read(|name| std::env::var(name).ok(), loopback) {
        Ok(env) => env,
        Err(e) => {
            log.line("error", "exit", serde_json::json!({ "msg": e.to_string() }));
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    for secret in env.secrets() {
        log.redact(secret);
    }
    log.redact_id(&env.endpoint_id);
    log.redact_id(&env.session);
    log.redact_id(&env.run_id);
    let records = Records::new(&env, &log);
    init_tracing(&log);
    let hook = log.clone();
    std::panic::set_hook(Box::new(move |info| hook.panicked(info)));
    let stop = Stop::new();
    watch_stop(&stop);
    let work = match work_folder() {
        Ok(work) => work,
        Err(e) => {
            log.warn("exit", &format!("no folder to work in: {e}"));
            return ExitCode::FAILURE;
        }
    };
    log.say("state", &format!("run {} is starting", env.run_number));
    let exit = real::run(&env, Options { stun, work: work.clone(), records: records.clone() }, stop.clone());
    let _ = std::fs::remove_dir_all(work);
    log.line("info", "exit", serde_json::json!({ "reason": exit.reason, "msg": exit.message }));
    if !records.finish(&stop) {
        log.warn("records", "the end of the log is not in the agent's folder");
    }
    if worked(&exit) { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Keeps what this program has in its memory and was started with from other programs of the same user: the builder's.
fn keep_to_itself() {
    #[cfg(target_os = "linux")]
    if let Err(e) = rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable) {
        eprintln!("other programs may look into this one: {e}");
    }
}

/// Whether the run ended as runs do: the container's host shows the others as failed.
fn worked(exit: &Exit) -> bool {
    match exit.reason {
        ExitReason::Standby
        | ExitReason::Renew
        | ExitReason::ModelTokenRefused
        | ExitReason::AgentFinished
        | ExitReason::UserStopped
        | ExitReason::TimeLimit
        | ExitReason::UsageLimit => true,
        ExitReason::ModelRefused
        | ExitReason::ModelLost
        | ExitReason::DeviceRefused
        | ExitReason::DeviceLost
        | ExitReason::InternalError => false,
    }
}

/// A new folder only this user can read, on the container's own disk: it holds the conversation.
fn work_folder() -> std::io::Result<PathBuf> {
    let folder = std::env::temp_dir().join(format!("droid-runner-{}", std::process::id()));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&folder)?;
    Ok(folder)
}

fn init_tracing(log: &Log) {
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;
    use tracing_subscriber::{EnvFilter, Layer as _};
    // Always through the log, which takes the secrets out.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn,droid_runner=info"));
    tracing_subscriber::registry().with(log.layer().with_filter(filter)).init();
}

/// Ends the run on the first `SIGTERM` or Ctrl-C: the container has about ten seconds then.
fn watch_stop(stop: &Stop) {
    let stop = stop.clone();
    std::thread::spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        runtime.block_on(async {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{SignalKind, signal};
                if let Ok(mut term) = signal(SignalKind::terminate()) {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {}
                        _ = term.recv() => {}
                    }
                    stop.stop();
                    return;
                }
            }
            if tokio::signal::ctrl_c().await.is_ok() {
                stop.stop();
            }
        });
    });
}
