//! Rebuild the capture lane's coordinate maps for a replay on a fake desktop.

use std::sync::Arc;

use portos_skydive_input::coords::{DisplayRect, Mapper, Picture, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::{Config, EpochMaps};
use portos_skydive_input::fake::{FakeSink, SinkLog};
use portos_skydive_media::geom::Letterbox;
use portos_skydive_session::edge::input::SinkLane;
use portos_skydive_transport::transport::VideoDisplay;

pub(super) const LEGACY_DISPLAY: DisplayRect = DisplayRect::new(0, 0, 2048, 1320, 96);

pub(super) fn fake_desktop(maps: Arc<EpochMaps>) -> (SinkLane<FakeSink>, SinkLog) {
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    (SinkLane { sink, maps, epoch: InputEpoch::new(), config: Config::default() }, log)
}

pub(super) fn rect(display: VideoDisplay) -> DisplayRect {
    DisplayRect::new(display.left, display.top, display.width, display.height, display.dpi)
}

pub(super) fn mapper(display: DisplayRect, epoch: u32) -> Mapper {
    let initial = Mapper::new(display).unwrap();
    let letterbox = |picture| Letterbox { epoch: portos_skydive_media::Epoch(epoch), ..*initial.letterbox(picture) };
    Mapper::from_letterboxes(display, letterbox(Picture::Context), letterbox(Picture::Inspect)).unwrap()
}
