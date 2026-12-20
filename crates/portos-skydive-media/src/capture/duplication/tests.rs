//! The ring's bookkeeping and the lane's side of a duplication, with the thread played by the test
//! (textures on the software rasterizer, WARP): no display, no capture.

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use super::*;

fn state(ring: Vec<ID3D11Texture2D>) -> State {
    State { ring, size: Size::new(8, 8), generation: 0, queue: VecDeque::with_capacity(QUEUE + 1), held: 0, resized: false, failed: None }
}

fn stamp(slot: usize, ms: u64) -> Stamp {
    Stamp { slot, time: MonoTime::from_ms(ms), arrived: MonoTime::from_ms(ms + 1), pointer_only: false }
}

fn warp_ring() -> Vec<ID3D11Texture2D> {
    let mut device: Option<ID3D11Device> = None;
    // SAFETY: the out pointer is a valid place; the feature-level slice outlives the call.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&raw mut device),
            None,
            None,
        )
    }
    .unwrap();
    let device = device.unwrap();
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 8,
        Height: 8,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: super::super::bind(D3D11_BIND_SHADER_RESOURCE.0),
        ..Default::default()
    };
    (0..RING)
        .map(|_| {
            let mut t = None;
            // SAFETY: valid description and output place.
            unsafe { device.CreateTexture2D(&raw const desc, None, Some(&raw mut t)) }.unwrap();
            t.unwrap()
        })
        .collect()
}

/// A duplication with no thread: the test queues its pictures.
fn lane(ring: Vec<ID3D11Texture2D>) -> Duplication {
    let shared = Arc::new(Shared { state: Mutex::new(state(ring)), stop: AtomicBool::new(false), wake: Mutex::new(None) });
    Duplication { shared, thread: None, size: Size::new(8, 8), current: None }
}

#[test]
fn the_thread_writes_a_slot_nobody_holds_or_waits_for_else_the_oldest_queued() {
    let mut s = state(Vec::new());
    assert_eq!(s.free_slot(), Some(0));
    s.held = bit(0);
    s.push(stamp(1, 10));
    assert_eq!(s.free_slot(), Some(2), "0 is held, 1 is queued");
    // The lane holds three (its picture and two it is handing on), one is queued: that one goes.
    s.held = bit(0) | bit(1) | bit(2);
    s.queue.clear();
    s.push(stamp(3, 20));
    assert_eq!(s.free_slot(), Some(3));
    assert!(s.queue.is_empty(), "the oldest queued picture was dropped for its slot");
}

#[test]
fn a_full_queue_drops_its_oldest_picture() {
    let mut s = state(Vec::new());
    for (slot, ms) in [(0, 10), (1, 20), (2, 30)] {
        s.push(stamp(slot, ms));
    }
    assert_eq!(s.queue.iter().map(|s| s.slot).collect::<Vec<_>>(), [1, 2]);
}

#[test]
fn the_lane_takes_the_queued_pictures_oldest_first_and_holds_the_newest() {
    let ring = warp_ring();
    let mut lane = lane(ring.clone());
    assert!(lane.latest_each(&mut |_, _, _| panic!("nothing queued")).unwrap().is_none(), "nothing until the first picture");
    {
        let mut s = lane.shared.state();
        s.push(stamp(0, 10));
        s.push(stamp(1, 20));
    }
    let mut seen = Vec::new();
    let latest = lane.latest_each(&mut |t, time, _| seen.push((t.as_raw(), time))).unwrap().unwrap();
    assert_eq!((latest.texture.as_raw(), latest.time, latest.arrived), (ring[1].as_raw(), MonoTime::from_ms(20), MonoTime::from_ms(21)));
    assert_eq!(seen, [(ring[0].as_raw(), MonoTime::from_ms(10)), (ring[1].as_raw(), MonoTime::from_ms(20))]);
    assert_eq!(lane.shared.state().held, bit(1), "only the newest stays held");
    // No new picture: the held one again, and nothing handed on.
    let again = lane.latest_each(&mut |_, _, _| panic!("no new picture")).unwrap().unwrap();
    assert_eq!(again.texture.as_raw(), ring[1].as_raw());
}

#[test]
fn a_new_size_is_reported_once_and_a_failure_is_returned() {
    let mut lane = lane(warp_ring());
    lane.shared.state().push(stamp(2, 10));
    assert!(lane.latest_each(&mut |_, _, _| {}).unwrap().is_some());
    {
        let mut s = lane.shared.state();
        (s.size, s.resized, s.held, s.generation) = (Size::new(16, 8), true, 0, 1);
        s.queue.clear();
    }
    assert!(lane.latest_each(&mut |_, _, _| {}).unwrap().is_none(), "the size change, once");
    assert_eq!(lane.size(), Size::new(16, 8));
    assert!(lane.latest_each(&mut |_, _, _| {}).unwrap().is_none(), "no picture of the new size yet");
    lane.shared.state().failed = Some(MediaError::Unsupported("the duplicated display is rotated"));
    assert!(matches!(lane.latest_each(&mut |_, _, _| {}), Err(MediaError::Unsupported("the duplicated display is rotated"))));
}

#[test]
fn the_wake_is_called_when_set() {
    let lane = lane(Vec::new());
    lane.shared.wake();
    let woken = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&woken);
    let mut lane = lane;
    lane.on_arrival(Arc::new(move || flag.store(true, Ordering::Release)));
    lane.shared.wake();
    assert!(woken.load(Ordering::Acquire));
}

#[test]
fn only_a_temporary_refusal_is_retried_for_as_long_as_it_lasts() {
    use acquire::{OUTAGE_MAX_NS, Outage, give_up, outage_of};
    use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL, E_INVALIDARG};
    use windows::Win32::Graphics::Dxgi::{
        DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_UNSUPPORTED,
    };
    for code in [E_ACCESSDENIED, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_ACCESS_LOST] {
        assert_eq!(outage_of(code), Outage::Transient, "{code:?}");
    }
    for code in [DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_DEVICE_REMOVED, E_FAIL, E_INVALIDARG] {
        assert_eq!(outage_of(code), Outage::Other, "{code:?}");
    }
    // A secure desktop may stay up for as long as the user leaves it.
    assert!(!give_up(Outage::Transient, 0));
    assert!(!give_up(Outage::Transient, 3_600 * OUTAGE_MAX_NS));
    // Anything else gets a few seconds to settle (a display change), then the lane rebuilds.
    assert!(!give_up(Outage::Other, 0));
    assert!(!give_up(Outage::Other, OUTAGE_MAX_NS - 1));
    assert!(give_up(Outage::Other, OUTAGE_MAX_NS));
    assert!(give_up(Outage::Lasting, 0));
    assert!((2 * crate::clock::NS_PER_S..=5 * crate::clock::NS_PER_S).contains(&OUTAGE_MAX_NS), "a few seconds");
}

#[test]
fn a_thread_that_ended_is_an_error_not_the_last_picture_forever() {
    let ring = warp_ring();
    let mut lane = lane(ring);
    lane.shared.state().push(stamp(0, 10));
    assert!(lane.latest_each(&mut |_, _, _| {}).unwrap().is_some());
    lane.thread = Some(std::thread::spawn(|| {}));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !lane.thread.as_ref().unwrap().is_finished() {
        assert!(std::time::Instant::now() < deadline, "the empty thread did not end");
        std::thread::yield_now();
    }
    // Its own error first, then that it ended, on every later call.
    lane.shared.state().failed = Some(MediaError::Unsupported("the desktop duplication thread panicked"));
    assert!(matches!(lane.latest_each(&mut |_, _, _| {}), Err(MediaError::Unsupported("the desktop duplication thread panicked"))));
    for _ in 0..2 {
        assert!(matches!(lane.latest_each(&mut |_, _, _| {}), Err(MediaError::Unsupported("the desktop duplication thread ended"))));
    }
}

#[test]
fn the_thread_never_waits_inside_windows_and_polls_without_holding_the_device() {
    use crate::clock::NS_PER_MS;
    use acquire::{ACQUIRE_TIMEOUT_MS, MIN_INTERVAL_NS, POLL_NS, WAIT_MS, next_ask};
    // DXGI holds the shared device's lock while `AcquireNextFrame` waits: the encoder would wait too.
    assert_eq!(ACQUIRE_TIMEOUT_MS, 0);
    let now = MonoTime::from_ms(5_000);
    // Nothing there: asked again a poll later, often enough to add about half a millisecond.
    assert_eq!(next_ask(MonoTime::from_ms(1_000), now), now.add_ns(POLL_NS));
    assert!((NS_PER_MS / 2..=NS_PER_MS).contains(&POLL_NS), "about a millisecond, not a busy loop");
    // A picture just handed on: the next not before the rate cap allows.
    assert_eq!(next_ask(now, now), now.add_ns(MIN_INTERVAL_NS));
    // The first turn asks at once: its deadline is long past.
    assert!(next_ask(MonoTime(0), MonoTime(0)) < now);
    // No wait is longer than `WAIT_MS`: `stop` is seen.
    for (last, asked) in [(now, now), (MonoTime(0), now), (now, MonoTime(0))] {
        assert!(next_ask(last, asked).since(now) <= u64::from(WAIT_MS) * NS_PER_MS, "{last:?} {asked:?}");
    }
}
