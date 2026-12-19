use super::{ENTER, Executor, HeldInput, InputSink, Step, TAB};

impl<S: InputSink> Executor<S> {
    /// Text goes to the sink in batches of at most `text_chunk` characters; a line break is the
    /// Enter key and a tab the Tab key, as the reference sends them.
    pub(super) fn do_text(&mut self, base: u64, text: &str) -> Step {
        let text = text.replace("\r\n", "\n");
        let mut run = String::new();
        let mut run_len = 0usize;
        for ch in text.chars() {
            match ch {
                '\n' | '\r' | '\t' => {
                    self.flush_text(base, &mut run, &mut run_len)?;
                    self.guard(base)?;
                    self.allow_keys(base)?;
                    let held = HeldInput::Key { key: if ch == '\t' { TAB } else { ENTER }, modifier: None };
                    self.down(held)?;
                    if let HeldInput::Key { key, .. } = held {
                        self.inject(crate::timing::StepKind::KeyUp, |sink| sink.key(key, false))?;
                    }
                    self.with_ledger(|l| l.up(held));
                }
                _ => {
                    run.push(ch);
                    run_len += 1;
                    if run_len >= self.cfg.text_chunk.max(1) {
                        self.flush_text(base, &mut run, &mut run_len)?;
                    }
                }
            }
        }
        self.flush_text(base, &mut run, &mut run_len)
    }

    fn flush_text(&mut self, base: u64, run: &mut String, len: &mut usize) -> Step {
        if run.is_empty() {
            return Ok(());
        }
        self.guard(base)?;
        self.allow_keys(base)?;
        let chunk = std::mem::take(run);
        *len = 0;
        Ok(self.inject(crate::timing::StepKind::Text, |sink| sink.text(&chunk))?)
    }
}
