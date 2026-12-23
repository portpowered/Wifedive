//! Off macOS: nothing can be captured, and every call says so.

use std::sync::Arc;

use crate::CaptureError;
use crate::capture::{Display, OnFrame, State};

pub(crate) fn granted() -> bool {
    false
}

pub(crate) fn request() -> bool {
    false
}

pub(crate) fn displays() -> Result<Vec<Display>, CaptureError> {
    Err(CaptureError::Unsupported)
}

pub(crate) struct Stream;

pub(crate) fn start(_display: u32, _width: u32, _height: u32, _state: Arc<State>, _on_frame: OnFrame) -> Result<Stream, CaptureError> {
    Err(CaptureError::Unsupported)
}
