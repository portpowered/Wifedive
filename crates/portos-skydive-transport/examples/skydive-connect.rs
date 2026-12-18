//! M1 go/no-go against the real Skydive server: one session with the Codex
//! sign-in, then `session.close`. Prints timings, counters and the server's
//! event types; never a token, a header value, an account or session id.
//!
//! ```text
//! cargo run -p portos-skydive-transport --example skydive-connect -- [options]
//!   --history-number N   session.history.number (default: the recording's)
//!   --template PATH      take dot_id, history and state_snapshot from a recorded request
//!   --dtls auto|12|13    DTLS version as server (default auto)
//!   --no-snap            plain SCTP handshake instead of a=sctp-init
//!   --linger-ms N        keep the session up N ms after session.created
//!   --endpoint URL       a loopback test server; gets placeholder credentials,
//!                        never the Codex sign-in
//!   --write-h264 PATH    write 90 synthetic frames to PATH and exit (no network)
//!   --trace FILTER       str0m's log to stderr (e.g. str0m=debug); it names
//!                        addresses and ICE ufrags, so keep it out of reports
//! ```

use std::process::ExitCode;
use std::time::Duration;

use portos_skydive_transport::connect::{M1Options, M1Report, run_m1};
use portos_skydive_transport::profile::HistoryRef;
use portos_skydive_transport::str0m_transport::Str0mConfig;
use portos_skydive_transport::synthetic::{StillPicture, annex_b};
use portos_skydive_transport::{AuthFile, CredentialSource, FakeCredentials, Profile, SignallingClient, SkydiveError};
use str0m::config::DtlsVersion;

#[derive(Default)]
struct Args {
    history_number: Option<u64>,
    template: Option<String>,
    dtls: Option<DtlsVersion>,
    no_snap: bool,
    linger_ms: Option<u64>,
    endpoint: Option<String>,
    write_h264: Option<String>,
    trace: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--history-number" => args.history_number = Some(value()?.parse().map_err(|_| "--history-number: not a number")?),
            "--template" => args.template = Some(value()?),
            "--dtls" => {
                args.dtls = Some(match value()?.as_str() {
                    "auto" => DtlsVersion::Auto,
                    "12" => DtlsVersion::Dtls12,
                    "13" => DtlsVersion::Dtls13,
                    other => return Err(format!("--dtls {other}: auto, 12 or 13")),
                });
            }
            "--no-snap" => args.no_snap = true,
            "--linger-ms" => args.linger_ms = Some(value()?.parse().map_err(|_| "--linger-ms: not a number")?),
            "--endpoint" => args.endpoint = Some(value()?),
            "--write-h264" => args.write_h264 = Some(value()?),
            "--trace" => args.trace = Some(value()?),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(args)
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("skydive-connect: {e}");
            return ExitCode::from(2);
        }
    };
    match run(args).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("skydive-connect: {e} [{}]", e.reason());
            ExitCode::from(1)
        }
    }
}

async fn run(args: Args) -> Result<bool, SkydiveError> {
    if let Some(filter) = &args.trace {
        tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::new(filter)).with_writer(std::io::stderr).init();
    }
    let mut profile = Profile::macos_recorded()?;
    if let Some(path) = args.write_h264 {
        let mut picture = StillPicture::new(profile.screen.width, profile.screen.height);
        let mut stream = Vec::new();
        for n in 0..90u64 {
            stream.extend(annex_b(&picture.next_units(3_975_000_000_000 + n * 33, n * 33_333).0));
        }
        std::fs::write(&path, stream).map_err(|e| SkydiveError::Transport(format!("{path}: {e}")))?;
        println!("wrote 90 frames to {path}");
        return Ok(true);
    }
    // The Codex sign-in goes only to the real server; another endpoint
    // (a local test server) gets placeholder credentials.
    let credentials: Box<dyn CredentialSource> = match args.endpoint {
        Some(endpoint) => {
            profile.endpoint = endpoint;
            Box::new(FakeCredentials::dummy())
        }
        None => Box::new(AuthFile::discover()?),
    };
    let mut init = profile.first_run_init(args.history_number.unwrap_or_else(|| profile.template_init().history.number));
    if let Some(path) = &args.template {
        let text = std::fs::read_to_string(path).map_err(|e| SkydiveError::Transport(format!("{path}: {e}")))?;
        let recorded: serde_json::Value = serde_json::from_str(&text).map_err(|e| SkydiveError::Transport(format!("{path}: {e}")))?;
        let s = &recorded["session"];
        if let Some(dot) = s["dot_id"].as_str() {
            dot.clone_into(&mut init.dot_id);
        }
        init.state_snapshot = s["state_snapshot"].clone();
        let number = args.history_number.or_else(|| s["history"]["number"].as_u64()).unwrap_or(init.history.number);
        init.history = HistoryRef {
            id: init.history.id,
            number,
            resume: false,
            remaining_items: s["history"]["remaining_items"].as_u64().unwrap_or(0),
            last_item_sequence: None,
        };
    }
    let mut config = Str0mConfig::from_profile(&profile);
    if let Some(dtls) = args.dtls {
        config.dtls = dtls;
    }
    config.snap = !args.no_snap;
    let mut options = M1Options::default();
    if let Some(ms) = args.linger_ms {
        options.linger = Duration::from_millis(ms);
    }
    let client = SignallingClient::new(profile)?;
    let report = run_m1(&client, credentials.as_ref(), config, &init, options).await?;
    print_report(&report);
    Ok(report.session_established())
}

fn print_report(r: &M1Report) {
    let ms = |d: Option<Duration>| d.map_or_else(|| "-".to_owned(), |d| format!("{:.1} ms", d.as_secs_f64() * 1000.0));
    println!("offer -> answer (POST)          {}", ms(r.offer_to_answer));
    println!("answer -> ICE+DTLS connected    {}", ms(r.answer_to_connected));
    println!("answer -> data channel open     {}", ms(r.answer_to_data_channel_open));
    println!("data channel open -> created    {}", ms(r.data_channel_open_to_session_created));
    println!("offer -> data channel open      {}", ms(r.offer_to_data_channel_open));
    println!("session.close -> session.closed {}", ms(r.close_to_closed));
    println!("timings (since the offer started): {}", r.timings);
    println!("  all: {:?}", r.timings);
    println!("answer shape:");
    for line in &r.answer_shape {
        println!("  {line}");
    }
    println!("server events: {}", r.server_events.join(", "));
    println!("server binary messages: {}", r.server_binary_messages);
    println!("transport: {:?}", r.stats);
    println!("transport closed: {:?}", r.closed);
    match &r.error {
        None => println!("result: session established"),
        Some(e) => println!("result: FAILED {e} [{}]", e.reason()),
    }
}
