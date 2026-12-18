use std::io::{self, Read as _};
use std::net::{TcpListener, TcpStream};

use super::*;

const FIXTURE: &str = "PORTOS_STALLED_STOP_FIXTURE";

#[test]
fn stalled_stop_process_fixture() {
    let Ok(address) = std::env::var(FIXTURE) else { return };
    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(LIMIT)).unwrap();
    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
}

fn spawn(listener: &TcpListener) -> io::Result<Child> {
    Command::new(std::env::current_exe()?)
        .args(["--exact", "stop_fixture::stalled_stop_process_fixture"])
        .env(FIXTURE, listener.local_addr()?.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn accept(listener: &TcpListener, deadline: Instant) -> io::Result<TcpStream> {
    listener.set_nonblocking(true)?;
    loop {
        match listener.accept() {
            Ok((stream, _)) => return Ok(stream),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::park_timeout(Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    }
}

fn disconnected(mut stream: TcpStream) -> bool {
    stream.set_nonblocking(true).unwrap();
    match stream.read(&mut [0]) {
        Ok(0) => true,
        Err(e) => e.kind() == io::ErrorKind::ConnectionReset,
        Ok(_) => false,
    }
}

#[test]
fn a_stalled_stop_command_and_daemon_are_both_reaped_within_one_budget() {
    let home = TestHome::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut daemon = Daemon { child: Some(spawn(&listener).unwrap()), stopper: None, home: home.path() };
    let daemon_conn = accept(&listener, Instant::now() + LIMIT).unwrap();
    let budget = Duration::from_secs(5);
    let started = Instant::now();
    let deadline = started + budget;
    let spawn_until = started + budget.saturating_sub(Duration::from_secs(2));
    let mut stop_conn = None;
    let result = daemon.stop(budget, |_| {
        // A slow launcher spends part of the same budget as the stalled child and its reap.
        while Instant::now() < spawn_until {
            std::thread::park_timeout(spawn_until.saturating_duration_since(Instant::now()));
        }
        let stop = spawn(&listener)?;
        stop_conn = Some(accept(&listener, deadline));
        Ok(stop)
    });
    assert!(result.unwrap().is_none());
    assert!(Instant::now() < deadline, "spawning, waiting and reaping used one stop budget");
    assert!(disconnected(daemon_conn));
    assert!(disconnected(stop_conn.unwrap().unwrap()));
}

#[test]
fn slow_reap_surfaces_unconfirmed_cleanup_within_the_remaining_budget() {
    struct Fixture {
        killed: bool,
        exits_at: Instant,
    }

    impl StopChild for Fixture {
        fn kill(&mut self) -> io::Result<()> {
            self.killed = true;
            Ok(())
        }

        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            Ok((self.killed && Instant::now() >= self.exits_at).then(ExitStatus::default))
        }
    }

    let now = Instant::now();
    let deadline = now + Duration::from_millis(50);
    let mut stop = Some(Fixture { killed: false, exits_at: deadline + Duration::from_secs(1) });
    let mut daemon = Some(Fixture { killed: false, exits_at: now });
    let result = reap_children([&mut stop, &mut daemon], deadline);
    assert!(daemon.is_none(), "polling a stuck stop command still reaps the daemon");
    assert!(stop.unwrap().killed, "termination of the stop command was attempted");
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
}
