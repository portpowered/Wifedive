//! The other side of a droid's container test: Port OS, a simulated robot, a scripted model, a relay
//! and a viewer, on the loopback address the two containers share.
//!
//! `droid-mock <agent folder> [relay address]` prints the environment to start the runner with, one
//! `NAME=value` a line, then `ready`; follows the run to its end; and exits 0 when everything happened.
//! The relay is on 127.0.0.1 unless it is given another address.

use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::process::ExitCode;

use portos_testkit::droid::Scenario;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let relay = |address: Option<String>| address.map_or(Ok(IpAddr::V4(Ipv4Addr::LOCALHOST)), |a| a.parse());
    let (Some(folder), Ok(relay)) = (args.next(), relay(args.next())) else {
        eprintln!("usage: droid-mock <agent folder> [relay address]");
        return ExitCode::from(2);
    };
    let scenario = match Scenario::start_with_relay_on(relay) {
        Ok(scenario) => scenario,
        Err(e) => {
            eprintln!("cannot start: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut out = std::io::stdout().lock();
    for (name, value) in scenario.env(&folder) {
        let _ = writeln!(out, "{name}={value}");
    }
    let _ = writeln!(out, "ready").and_then(|()| out.flush());
    match scenario.play(Path::new(&folder)) {
        Ok(()) => {
            let _ = writeln!(out, "ok");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("FAIL: {e}");
            ExitCode::FAILURE
        }
    }
}
