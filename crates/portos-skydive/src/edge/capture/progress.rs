use portos_skydive_core::time::MonoTime;

/// Remembers the first due frame without fresh transport progress so a restart includes the time before the error.
#[derive(Default)]
pub(super) struct CaptureProgress {
    missing_since: Option<MonoTime>,
    accepted: bool,
    pub(super) stalled: Option<MonoTime>,
}

impl CaptureProgress {
    pub(super) fn accepted(&mut self) {
        self.accepted = true;
        self.missing_since = None;
    }

    pub(super) fn stepped(&mut self, due: MonoTime, began: MonoTime, failed: bool) {
        let accepted = std::mem::take(&mut self.accepted);
        if failed {
            self.stalled.get_or_insert(self.missing_since.unwrap_or(due.min(began)));
        } else if !accepted && due <= began {
            self.missing_since.get_or_insert(due);
        }
    }
}
