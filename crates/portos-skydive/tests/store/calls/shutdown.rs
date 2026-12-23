use std::io::{self, Write};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::{self, JoinHandle};

use portos_desktop_contract::keys::Key;
use portos_skydive_audio::{AudioCounters, AudioDown, AudioError, AudioUp, PcmSource, StartWait, WavEnd, WavSource};
use portos_skydive_input::fake::SinkEvent;
use portos_skydive_session::edge::audio::{AudioLanes, AudioStart};
use portos_skydive_session::edge::shutdown_trace::{Dispatch, Trace};
use portos_skydive_session::edge::store::OsDisk;
use portos_skydive_session::edge::store::disk::TEMP_FILE;
use portos_skydive_session::edge::{MediaCtx, MediaStart};
use portos_skydive_transport::profile::Size;
use portos_skydive_transport::transport::Outbound;
use portos_testkit::skydive::Step;
use tracing_subscriber::util::SubscriberInitExt;

use super::*;

const SHIFT: Key = Key { vk: 0x10, extended: false };

#[derive(Clone, Default)]
struct ShutdownLog(Arc<Mutex<Vec<u8>>>);

impl Write for ShutdownLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ShutdownLog {
    fn capture() -> Self {
        let log = Self::default();
        let writer = log.clone();
        // The shutdown warning comes from the loop thread, outside the test thread's subscriber.
        portos_skydive_transport::log::subscriber("trace", move || writer.clone()).try_init().unwrap();
        log
    }

    fn assert_store_timeout_without_secrets(&self) {
        let bytes = self.0.lock().unwrap().clone();
        let text = String::from_utf8_lossy(&bytes);
        for secret in FAKE_SECRETS.into_iter().chain(["Bearer"]) {
            assert!(!text.contains(secret), "a credential or session identifier was logged");
        }
        assert!(
            text.lines().any(|line| line.contains(" WARN ") && line.contains("the store thread did not end: Timeout")),
            "shutdown must warn that the store join timed out"
        );
    }
}

/// A silent fake microphone. Dropping its sender signals that the audio lane released it.
struct Microphone {
    source: WavSource,
    _alive: SyncSender<()>,
}

impl PcmSource for Microphone {
    fn read(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError> {
        self.source.read(out)
    }
}

impl AudioStart for Microphone {
    fn open(self: Box<Self>, counters: Arc<AudioCounters>, _wait: &StartWait) -> Result<AudioLanes, AudioError> {
        Ok(AudioLanes { down: Some(AudioDown::with_tap(counters.clone())?.0), up: AudioUp::new(self, counters)? })
    }
}

struct Video {
    inner: Box<dyn MediaStart>,
    link: SyncSender<SyncSender<Outbound>>,
    alive: SyncSender<()>,
}

impl MediaStart for Video {
    fn sizes(&self) -> (Size, Size) {
        self.inner.sizes()
    }

    fn start(self: Box<Self>, ctx: MediaCtx) -> io::Result<JoinHandle<()>> {
        self.link.try_send(ctx.link.clone()).map_err(|_| io::Error::other("no test link receiver"))?;
        thread::Builder::new().spawn(move || {
            let _alive = self.alive;
            self.inner.start(ctx).unwrap().join().unwrap();
        })
    }
}

fn script() -> Script {
    let hold = json!({"type": "computer.commands", "event_id": "event_hold", "batch_seq": 1, "updates": [
        {"op": "ready", "command_id": "cmd_hold", "command": {"type": "computer.hold", "key": "shift"}}]});
    Script {
        steps: vec![Step::SessionCreated, Step::AwaitClient { type_: "input.text.append".into(), timeout: LIMIT }, Step::SendFresh(hold)],
        accept_text: false,
    }
}

fn disconnected(rx: &Receiver<()>) -> bool {
    matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected))
}

#[test]
fn a_stalled_writer_keeps_its_lock_after_the_session_releases_call_resources() {
    let _one = ONE_CALL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let shutdown_log = ShutdownLog::capture();
    let (_th, dir) = data_dir();
    let fake = FakeSkydive::start(script());
    let (mut deps, log) = call::deps(&fake.endpoint());
    let (disk, entered, release) = gated_disk(1);
    let (mut store, _) = DiskStore::open(&dir, disk).unwrap();
    let h = &deps.init.history;
    store.begin(StoreState::starting(&deps.init.state_snapshot, HistoryKey { id: h.id.clone(), number: h.number }));
    deps.store = StoreStart { store: Box::new(store), notice: None };
    let (audio_alive, audio) = sync_channel(1);
    deps.audio = Some(Box::new(Microphone { source: WavSource::new(Vec::new(), WavEnd::Silence, true), _alive: audio_alive }));
    let (video_alive, video) = sync_channel(1);
    let (link_tx, link_rx) = sync_channel(1);
    deps.media = Box::new(Video { inner: deps.media, link: link_tx, alive: video_alive });
    let call = Call::start(deps).unwrap();
    let permit = release; // On a setup failure, unblock the gate before dropping the call.
    let link = link_rx.recv_timeout(LIMIT).unwrap();
    wait_until("the call to open", || call.status().phase == Phase::Open);
    call.say("hold shift".into(), TextSource::Typed).unwrap();
    wait_until("the held key and fake microphone", || {
        log.input_events().contains(&SinkEvent::Key(SHIFT, true)) && !fake.audio().is_empty()
    });
    fake.push(pushed(0));
    entered.recv_timeout(LIMIT).unwrap();

    let trace = Trace::start();
    let (done, stopped) = sync_channel(1);
    let stop = thread::spawn(move || done.try_send(call.stop()).ok());
    let resources_stopped = wait_within(Duration::from_secs(4), || {
        disconnected(&audio)
            && disconnected(&video)
            && log.input_events().contains(&SinkEvent::Key(SHIFT, false))
            && matches!(link.try_send(Outbound::Binary(Vec::new())), Err(TrySendError::Disconnected(_)))
    });
    let report = stopped.recv_timeout(Duration::from_secs(6));
    let dispatches = trace.finish();
    let writers_left = worker::unjoined_threads();
    let refused = DiskStore::open(&dir, OsDisk).is_err();
    let temp_kept = dir.join(STORE_DIR).join(TEMP_FILE).exists();

    let permitted = permit.try_send(());
    drop(permit);
    stop.join().unwrap();
    wait_until("the writer to release the store", || worker::unjoined_threads() == 0 && DiskStore::open(&dir, OsDisk).is_ok());
    assert!(resources_stopped, "audio, video and transport stopped and input was released before the writer deadline");
    assert_eq!(
        dispatches,
        [Dispatch::ReleaseAll, Dispatch::Clear, Dispatch::SessionClose],
        "release precedes close while the disk is gated"
    );
    assert_eq!(report.expect("End call returned with the disk still gated").close_reason, Some(CloseReason::UserStop));
    shutdown_log.assert_store_timeout_without_secrets();
    assert_eq!(writers_left, 1, "only the writer outlived the call");
    assert!(refused && temp_kept, "another writer cannot open or disturb the in-flight store");
    permitted.unwrap();
    assert_eq!(file_revision(&dir), Some(REV + 1));
}
