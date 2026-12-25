//! The microphones: the robot's, gated, and the owner's, on its way to the mixer.
//!
//! The robot's microphone reaches the agent only while the robot plays nothing, so the agent never
//! hears the droid sounds back through it (echo is the host's job, design 5.6; this is the
//! simplest host answer). [`MicGate`] decides; [`MicPump`] moves the camera session's microphone
//! audio through the gate into a sink: the mixer's `robot` source (`crate::mixer`).
//!
//! The owner's microphone (`--owner-mic`) goes through an [`OwnerFeed`]: everything (`on`), only
//! while the talk key is held (`hold`, [`TalkKey`]) or nothing (`off`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use droid_devices::gate::{DEFAULT_TAIL, MicGate, MicPump, MicStats};

use crate::mixer::SourceHandle;

/// How the owner's microphone reaches the agent (`--owner-mic`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerMic {
    /// Always.
    On,
    /// Only while the talk key is held: no feedback while the owner hears the robot.
    Hold,
    /// Never: the microphone is not opened.
    Off,
}

/// Push-to-talk: whether the talk key is held now. Clones share one key.
#[derive(Debug, Clone, Default)]
pub struct TalkKey(Arc<AtomicBool>);

impl TalkKey {
    pub fn set(&self, held: bool) {
        self.0.store(held, Ordering::Release);
    }

    #[must_use]
    pub fn held(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// The owner's microphone on its way to the mixer.
pub struct OwnerFeed {
    mode: OwnerMic,
    key: TalkKey,
    sink: SourceHandle,
    passed: AtomicU64,
    held_back: AtomicU64,
}

impl OwnerFeed {
    #[must_use]
    pub fn new(mode: OwnerMic, key: TalkKey, sink: SourceHandle) -> OwnerFeed {
        OwnerFeed { mode, key, sink, passed: AtomicU64::new(0), held_back: AtomicU64::new(0) }
    }

    /// Hands a captured block on, or holds it back (`off`, or `hold` with the key up).
    pub fn push(&self, samples: &[i16]) {
        let pass = match self.mode {
            OwnerMic::On => true,
            OwnerMic::Hold => self.key.held(),
            OwnerMic::Off => false,
        };
        let n = samples.len() as u64;
        if pass {
            self.sink.push(samples);
            self.passed.fetch_add(n, Ordering::Relaxed);
        } else {
            self.held_back.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// Samples handed on, and held back.
    #[must_use]
    pub fn counts(&self) -> (u64, u64) {
        (self.passed.load(Ordering::Relaxed), self.held_back.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use super::*;

    #[test]
    fn hold_sends_only_while_the_key_is_held() {
        use crate::mixer::{BLOCK, Mixer};
        let blocks = Arc::new(Mutex::new(Vec::<Vec<i16>>::new()));
        let sink = Arc::clone(&blocks);
        let mixer = Mixer::new(move |b| sink.lock().unwrap_or_else(PoisonError::into_inner).push(b.to_vec()));
        let key = TalkKey::default();
        let feed = OwnerFeed::new(OwnerMic::Hold, key.clone(), mixer.source("owner"));
        let heard = |mixer: &Mixer| {
            let any = mixer.mix_block();
            let got = blocks.lock().unwrap_or_else(PoisonError::into_inner).pop();
            assert_eq!(any, got.is_some());
            got
        };

        feed.push(&[1200; BLOCK]);
        assert_eq!(heard(&mixer), None, "key up: nothing reaches the mixer");
        key.set(true);
        feed.push(&[1200; BLOCK]);
        assert_eq!(heard(&mixer), Some(vec![1200; BLOCK]), "key held: the owner is heard");
        key.set(false);
        feed.push(&[1200; BLOCK]);
        assert_eq!(heard(&mixer), None, "released: nothing again");
        assert_eq!(feed.counts(), (960, 1920));

        // `on` always passes; `off` never does.
        let on = OwnerFeed::new(OwnerMic::On, key.clone(), mixer.source("on"));
        on.push(&[5; BLOCK]);
        assert_eq!(heard(&mixer), Some(vec![5; BLOCK]));
        key.set(true);
        let off = OwnerFeed::new(OwnerMic::Off, key, mixer.source("off"));
        off.push(&[5; BLOCK]);
        assert_eq!(heard(&mixer), None);
    }
}
