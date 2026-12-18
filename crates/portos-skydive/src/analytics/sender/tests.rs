use std::cell::Cell;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;

use portos_testkit::FakeGa;

use super::*;
use crate::analytics::event::Feature;
use crate::analytics::pace::INTERVAL;
use crate::analytics::post::{Destination, Http, client_for};

const WAIT: Duration = Duration::from_secs(10);
const SCREEN: Event = Event::Feature { name: Feature::Screen };

struct CutOnce<'a> {
    shared: &'a Shared,
    sends: usize,
}

impl Post for CutOnce<'_> {
    fn post(&mut self, _client_id: &str, _events: &[Value], _deadline: Instant, stop: &Stop<'_>) -> Outcome {
        self.sends += 1;
        assert!(!stop.stopped(), "the request started");
        if self.sends == 1 {
            self.shared.held.store(true, Ordering::Release);
            assert!(stop.stopped(), "a call cancels the request under way");
            Outcome::Failed
        } else {
            Outcome::Taken
        }
    }
}

#[test]
fn cancellation_under_way_counts_toward_the_minute_before_retry() {
    let dir = tempfile::tempdir().unwrap();
    let files = Files::in_dir(dir.path());
    let shared = Arc::new(Shared::default());
    shared.queued.store(1, Ordering::Release);
    let start = Instant::now();
    let time = Cell::new(start);
    let now = || time.get();
    let ctx = Ctx { stored: files.ensure_client_id().unwrap(), files, common: Common::here(), shared, now: &now };
    let mut post = CutOnce { shared: &ctx.shared, sends: 0 };
    let held = || ctx.shared.held();
    let stop = Stop::new(&ctx.shared.woken, &held);
    let mut pace = Pace::new(INTERVAL);
    assert!(pace.push(Client::Stored, SCREEN));
    send_due(&mut pace, &mut post, &ctx, &stop);
    assert_eq!(post.sends, 1);

    ctx.shared.held.store(false, Ordering::Release);
    time.set(start + Duration::from_secs(59));
    send_due(&mut pace, &mut post, &ctx, &stop);
    assert_eq!(post.sends, 1, "the cancelled attempt still sets the pace");

    time.set(start + Duration::from_secs(60));
    send_due(&mut pace, &mut post, &ctx, &stop);
    assert_eq!(post.sends, 2, "the retry is eligible after one minute");
    assert_eq!(ctx.files.sent()[0]["delivered"], true);
}

fn finish_while_gated<T: Send>(post: Http, files: Files, ack: Receiver<T>, release: SyncSender<()>) -> T {
    let stored = files.ensure_client_id().unwrap();
    let running = Running::spawn(Box::new(post), files, stored, Duration::ZERO).unwrap();
    running.hold(true);
    running.record(Client::Stored, SCREEN);
    thread::scope(|scope| {
        let release = release; // disconnect the gate on unwind before the scope joins
        let finish = scope.spawn(move || {
            let mut running = running;
            running.finish()
        });
        let reached = ack.recv_timeout(WAIT);
        let pending = finish.join();
        drop(release);
        pending.unwrap().expect("finish returned while the sender was still gated").join().unwrap();
        reached.expect("the sender reached the gate")
    })
}

#[test]
fn a_request_whose_deadline_passes_before_dispatch_is_not_sent() {
    let fake = FakeGa::start().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let files = Files::in_dir(dir.path());
    let (release, gate) = mpsc::sync_channel::<()>(0);
    let (reached, ack) = mpsc::sync_channel(1);
    let post = Http::new(&Destination::test(&fake.endpoint())).unwrap().before_send(Box::new(move |deadline| {
        let _ = reached.try_send((Instant::now(), deadline));
        let _ = gate.recv_timeout(WAIT);
    }));

    let (at_gate, deadline) = finish_while_gated(post, files.clone(), ack, release);
    assert!(at_gate < deadline, "the request was ready to dispatch before the deadline");
    assert!(Instant::now() >= deadline, "the gate stayed closed through expiry");
    assert!(fake.requests().is_empty(), "the sender never dispatched the expired request");
    assert_eq!(files.sent()[0]["delivered"], false);
}

#[test]
fn a_client_slow_to_make_sends_nothing_once_finish_has_returned() {
    let fake = FakeGa::start().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let files = Files::in_dir(dir.path());
    let to = Destination::test(&fake.endpoint());
    let at = to.clone();
    let (release, gate) = mpsc::sync_channel::<()>(0);
    let (reached, ack) = mpsc::sync_channel(1);
    let post = Http::with_init(
        &to,
        Box::new(move || {
            let _ = reached.try_send(());
            let _ = gate.recv_timeout(WAIT);
            client_for(&at)
        }),
    );

    finish_while_gated(post, files.clone(), ack, release);
    assert!(fake.requests().is_empty(), "client setup outlasted the exit deadline");
    assert_eq!(files.sent()[0]["delivered"], false);
}
