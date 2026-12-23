//! The video processor reduces WGC to 2,048 luma values. Never map a
//! full-size resource or wait on the GPU. Only masks leave this module.
//!
//! Every captured picture is reduced, so a change is stamped with the
//! composite that first showed it. Reductions are read back oldest first as
//! the GPU finishes them; only when the ring is full is the oldest taken
//! whether ready or not (and counted dropped if not).
use super::{Gpu, Scaler, Size};
use crate::change::{Change, Detector, HEIGHT, WIDTH};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

/// Reductions in flight: four refreshes at 144 Hz before one must be ready.
pub(crate) const DEPTH: usize = 4;
// BGRA8 colors and marker centre in portos-skydive-session/tests/fixtures/e2e-latency.html.
const BGRA_BYTES: usize = 4;
const ARMED: [u8; BGRA_BYTES] = [51, 34, 17, 255];
const RESPONSE: [u8; BGRA_BYTES] = [102, 238, 34, 255];
const MARKER_Y_DIVISOR: u32 = 8;
const SMALL: Size = Size::new(64, 32);

struct Slot {
    luma: ID3D11Texture2D,
    marker: ID3D11Texture2D,
}

fn staging(gpu: &Gpu, size: Size, format: DXGI_FORMAT) -> Option<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.width,
        Height: size.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: u32::try_from(D3D11_CPU_ACCESS_READ.0).ok()?,
        ..Default::default()
    };
    let mut out = None;
    // SAFETY: descriptor and output pointer remain live for this call.
    unsafe { gpu.device.CreateTexture2D(&raw const desc, None, Some(&raw mut out)) }.ok()?;
    out
}

fn read<const W: usize, const H: usize>(gpu: &Gpu, texture: &ID3D11Texture2D) -> Option<[[u8; W]; H]> {
    let mut data = D3D11_MAPPED_SUBRESOURCE::default();
    let flags = u32::try_from(D3D11_MAP_FLAG_DO_NOT_WAIT.0).ok()?;
    // SAFETY: staging texture has CPU read access and data is writable.
    unsafe { gpu.context.Map(texture, 0, D3D11_MAP_READ, flags, Some(&raw mut data)) }.ok()?;
    let mut rows = [[0; W]; H];
    for (y, row) in rows.iter_mut().enumerate() {
        let offset = y * data.RowPitch as usize;
        // SAFETY: called only with the allocated Y plane or one BGRA pixel. The
        // row pitch includes padding and the resource remains mapped throughout.
        *row = unsafe { data.pData.cast::<u8>().wrapping_add(offset).cast::<[u8; W]>().read() };
    }
    // SAFETY: balances the successful map above.
    unsafe { gpu.context.Unmap(texture, 0) };
    Some(rows)
}

pub(crate) struct Reduction {
    ring: Vec<Slot>,
    pending: Pending,
    scaler: Scaler,
    marker: D3D11_BOX,
}

impl Reduction {
    pub fn new(gpu: &Gpu, size: Size) -> Option<Self> {
        let mut ring = Vec::with_capacity(DEPTH);
        for _ in 0..DEPTH {
            ring.push(Slot {
                luma: staging(gpu, SMALL, DXGI_FORMAT_NV12)?,
                marker: staging(gpu, Size::new(1, 1), DXGI_FORMAT_B8G8R8A8_UNORM)?,
            });
        }
        let (x, y) = (size.width / 2, size.height / MARKER_Y_DIVISOR);
        let marker = D3D11_BOX { left: x, top: y, right: x + 1, bottom: y + 1, front: 0, back: 1 };
        Some(Self { ring, pending: Pending::default(), scaler: Scaler::new(gpu, size, SMALL, DEPTH).ok()?, marker })
    }

    fn submit(&mut self, gpu: &Gpu, texture: &ID3D11Texture2D, index: usize) -> Option<()> {
        let slot = self.ring.get(index)?;
        self.scaler.scale(gpu, texture, index).ok()?;
        let small = self.scaler.surfaces().nth(index)?;
        // SAFETY: identical NV12 shapes and formats on the same device.
        unsafe { gpu.context.CopyResource(&slot.luma, small) };
        // SAFETY: the source box is one in-bounds BGRA pixel, the target is 1x1 BGRA.
        unsafe { gpu.context.CopySubresourceRegion(&slot.marker, 0, 0, 0, 0, texture, 0, Some(&raw const self.marker)) };
        // Hand the reduction to the GPU now: the immediate context otherwise keeps it until
        // something else flushes (the next encode), and the pacer only waits a moment for the
        // reading before it sends the picture as a change.
        // SAFETY: Flush only submits the context's queued commands; the context is valid.
        unsafe { gpu.context.Flush() };
        Some(())
    }

    /// Reduces a picture that arrived, composed at `at`. Readings that are ready (and, if the ring
    /// is full, the oldest) go to `out`.
    pub fn sample(&mut self, gpu: &Gpu, texture: &ID3D11Texture2D, at: u64, epoch: u32, out: &mut std::collections::VecDeque<Change>) {
        self.poll(gpu, out);
        if self.pending.len == DEPTH {
            out.extend(self.pending.retire(|i| self.ring.get(i)?.read(gpu), true));
        }
        let index = self.pending.tail();
        let submitted = self.submit(gpu, texture, index).is_some();
        self.pending.queue(Stamp { at, epoch, submitted });
    }

    /// The readings the GPU has finished, oldest first, without waiting.
    pub fn poll(&mut self, gpu: &Gpu, out: &mut std::collections::VecDeque<Change>) {
        while let Some(change) = self.pending.retire(|i| self.ring.get(i)?.read(gpu), false) {
            out.push_back(change);
        }
    }

    /// Tiles left out of later readings (the avatar's window covers them).
    pub fn exclude(&mut self, tiles: u64) {
        self.pending.exclude = tiles;
    }

    /// Every reading still in flight, ready or not.
    pub fn drain(&mut self, gpu: &Gpu, out: &mut std::collections::VecDeque<Change>) {
        self.pending.drain(|i| self.ring.get(i)?.read(gpu), out);
    }
}

type Sample = (crate::change::Luma, [u8; BGRA_BYTES]);

impl Slot {
    fn read(&self, gpu: &Gpu) -> Option<Sample> {
        let image = read::<WIDTH, HEIGHT>(gpu, &self.luma)?;
        let [color] = read::<BGRA_BYTES, 1>(gpu, &self.marker)?;
        Some((image, color))
    }
}

#[derive(Clone, Copy)]
struct Stamp {
    at: u64,
    epoch: u32,
    submitted: bool,
}

/// Stamps of the reductions in flight, a ring from the oldest (`head`).
#[derive(Default)]
struct Pending {
    slots: [Option<Stamp>; DEPTH],
    head: usize,
    len: usize,
    detector: Detector,
    /// The avatar's tiles, left out of the comparison.
    exclude: u64,
}

impl Pending {
    fn tail(&self) -> usize {
        (self.head + self.len) % DEPTH
    }

    fn queue(&mut self, stamp: Stamp) {
        if self.len == DEPTH {
            return;
        }
        let tail = self.tail();
        if let Some(slot) = self.slots.get_mut(tail) {
            *slot = Some(stamp);
            self.len += 1;
        }
    }

    /// The oldest reading: `None` if there is none, or if it is not ready and not `forced`. One
    /// that cannot be read (forced, or never submitted) is a dropped sample and breaks the
    /// detector's continuity.
    fn retire(&mut self, read: impl FnOnce(usize) -> Option<Sample>, forced: bool) -> Option<Change> {
        if self.len == 0 {
            return None;
        }
        let i = self.head;
        let Stamp { at, epoch, submitted } = (*self.slots.get(i)?)?;
        let sample = if submitted { read(i) } else { None };
        if sample.is_none() && submitted && !forced {
            return None;
        }
        self.slots[i] = None;
        self.head = (i + 1) % DEPTH;
        self.len -= 1;
        if let Some((image, color)) = sample {
            return Some(self.detector.observe_masked(at, epoch, image, color == ARMED, color == RESPONSE, self.exclude));
        }
        self.detector = Detector::default();
        Some(Change { source_ns: at, epoch, dropped: 1, ..Change::default() })
    }

    fn drain(&mut self, mut read: impl FnMut(usize) -> Option<Sample>, out: &mut std::collections::VecDeque<Change>) {
        while let Some(change) = self.retire(&mut read, true) {
            out.push_back(change);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Sample {
        ([[0; WIDTH]; HEIGHT], RESPONSE)
    }

    #[test]
    fn draining_wrapped_slots_preserves_source_times_and_counts_busy_or_failed_samples_once() {
        for failed_scale in [false, true] {
            let mut pending = Pending { head: 2, ..Pending::default() };
            for (at, submitted) in [(10, true), (20, !failed_scale), (30, true)] {
                pending.queue(Stamp { at, epoch: 7, submitted });
            }
            let mut out = std::collections::VecDeque::new();
            // Slots 2, 3, 0: the second (slot 3) is busy or was never submitted.
            pending.drain(
                |i| {
                    assert!(i != 3 || !failed_scale);
                    (i != 3).then_some(([[0; WIDTH]; HEIGHT], if i == 2 { ARMED } else { RESPONSE }))
                },
                &mut out,
            );
            pending.drain(|_| unreachable!(), &mut out);
            let stamps: Vec<_> = out.iter().map(|c| (c.source_ns, c.epoch, c.dropped)).collect();
            assert_eq!(stamps, [(10, 7, 0), (20, 7, 1), (30, 7, 0)]);
            assert!(out.back().is_some_and(|c| c.fresh && !c.baseline && !c.marker));
        }
    }

    #[test]
    fn a_reading_not_ready_waits_unless_forced_and_order_is_kept() {
        let mut pending = Pending::default();
        for at in [10, 20] {
            pending.queue(Stamp { at, epoch: 1, submitted: true });
        }
        // The oldest is not ready: nothing comes out, not even the ready one behind it.
        assert!(pending.retire(|i| (i != 0).then(image), false).is_none());
        assert_eq!(pending.len, 2);
        let first = pending.retire(|_| Some(image()), false).unwrap();
        assert_eq!((first.source_ns, first.dropped), (10, 0));
        // Forced, a busy reading is dropped.
        let second = pending.retire(|_| None, true).unwrap();
        assert_eq!((second.source_ns, second.dropped), (20, 1));
        assert!(pending.retire(|_| unreachable!(), true).is_none());
        // The ring wraps.
        for at in 0..u64::try_from(DEPTH * 2).unwrap_or(0) {
            pending.queue(Stamp { at, epoch: 1, submitted: true });
            assert!(pending.retire(|_| Some(image()), false).is_some_and(|c| c.source_ns == at));
        }
    }
}
