//! VAD v1. Use the capture clock of each sample, independent of encoder and meter cadence.
use portos_skydive_audio::{NS_PER_S, RATE, SampleAnchor};
use portos_skydive_core::time::MonoTime;
use std::collections::VecDeque;

const VOICED_RMS: f32 = 0.015;
const SILENCE_NS: u64 = 240_000_000;
const WINDOW_SAMPLES: u16 = 480;
const WINDOW: usize = WINDOW_SAMPLES as usize;
const WINDOW_NS: u64 = 10_000_000;
const RESPONSE_NS: u64 = 30_000_000_000;
const RECENT: usize = 256;

#[derive(Clone, Copy, Debug)]
pub enum Audio {
    Anchor { at: u64, index: u64, stamp: SampleAnchor },
    Start { at: u64, index: u64 },
    End { at: u64, index: u64, detected: u64 },
    Gap { at: u64, index: u64 },
}

#[derive(Default)]
pub struct Speech {
    last_voice: Option<(u64, u64)>,
    anchor: Option<(u64, u64)>,
    skip: u64,
    energy: f32,
    samples: usize,
    start: u64,
    next: Option<u64>,
}

fn duration(n: u64) -> u64 {
    n.saturating_mul(NS_PER_S) / u64::from(RATE)
}

impl Speech {
    fn reset(&mut self, at: u64, index: u64, emit: &mut impl FnMut(Audio)) {
        *self = Self::default();
        emit(Audio::Gap { at, index });
    }

    /// A WAV starts at fallback. Device timestamps supersede it, even inside an Opus packet.
    pub fn pcm(&mut self, index: u64, fallback: u64, pcm: &[f32], anchors: &[(usize, SampleAnchor)], mut emit: impl FnMut(Audio)) {
        if self.next.is_some_and(|n| n != index) {
            self.reset(fallback, index, &mut emit);
        }
        if self.anchor.is_none() && anchors.is_empty() && self.next.is_none() {
            self.anchor = Some((index, fallback));
            emit(Audio::Anchor { at: fallback, index, stamp: SampleAnchor::default() });
        }
        let mut iter = anchors.iter().peekable();
        for (i, &v) in pcm.iter().enumerate() {
            let n = index + i as u64;
            while let Some(&(_, stamp)) = iter.next_if(|(offset, _)| *offset == i) {
                let at = stamp.qpc_ns.unwrap_or(fallback + duration(i as u64));
                let jump = self.anchor.is_some_and(|(base, t)| (t + duration(n - base)).abs_diff(at) > WINDOW_NS);
                if jump || stamp.gap || stamp.dropped > 0 || stamp.restart || stamp.qpc_ns.is_none() {
                    self.reset(at, n, &mut emit);
                }
                self.anchor = stamp.qpc_ns.map(|t| (n, t));
                self.skip = stamp.synthetic;
                emit(Audio::Anchor { at, index: n, stamp });
            }
            if self.skip > 0 {
                self.skip -= 1;
                continue;
            }
            if let Some((base, t)) = self.anchor {
                self.sample(n, t + duration(n - base), v, &mut emit);
            }
        }
        self.next = Some(index + pcm.len() as u64);
    }

    fn sample(&mut self, n: u64, at: u64, v: f32, emit: &mut impl FnMut(Audio)) {
        if self.samples == 0 {
            self.start = at;
        }
        self.energy += v * v;
        self.samples += 1;
        if self.samples != WINDOW {
            return;
        }
        let rms = (std::mem::take(&mut self.energy) / f32::from(WINDOW_SAMPLES)).sqrt();
        self.samples = 0;
        let end = self.start + WINDOW_NS;
        if rms >= VOICED_RMS {
            if self.last_voice.is_none() {
                emit(Audio::Start { at: self.start, index: n + 1 - WINDOW as u64 });
            }
            self.last_voice = Some((end, n + 1));
        } else if let Some((at, index)) = self.last_voice
            && end.saturating_sub(at) >= SILENCE_NS
        {
            self.last_voice = None;
            emit(Audio::End { at, index, detected: end });
        }
    }
}

pub(super) struct Response {
    recent: VecDeque<(MonoTime, bool)>,
    end: Option<MonoTime>,
    heard: bool,
}

impl Default for Response {
    fn default() -> Self {
        Self { recent: VecDeque::with_capacity(RECENT), end: None, heard: false }
    }
}

impl Response {
    pub fn observe(&mut self, at: MonoTime, command: bool) {
        if self.recent.len() == RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back((at, command));
    }

    pub fn start(&mut self, end: MonoTime) {
        self.end = Some(end);
        self.heard = false;
    }

    pub fn measure(&mut self, now: MonoTime) -> (Option<u64>, Option<u64>) {
        let Some(end) = self.end else { return (None, None) };
        let limit = end.saturating_add_ns(RESPONSE_NS);
        let events = self.recent.iter().filter(|(at, _)| *at >= end && *at <= limit);
        let first = if self.heard { None } else { events.clone().map(|(at, _)| *at).min() };
        self.heard |= first.is_some();
        let command = events.filter(|(_, command)| *command).map(|(at, _)| *at).min();
        if command.is_some() || now >= limit {
            self.end = None;
        }
        (first.map(|at| super::collect::us(end, at)), command.map(|at| super::collect::us(end, at)))
    }
}
