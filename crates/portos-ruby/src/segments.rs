//! Builds a line's segments: adjacent bare text merges into one segment, and
//! the line never carries more than `MAX_LINE_SEGMENTS`.

use crate::caption::{CaptionSegment, MAX_LINE_SEGMENTS};

#[derive(Debug, Default)]
pub(crate) struct Segments {
    done: Vec<CaptionSegment>,
    text: String,
}

impl Segments {
    pub(crate) fn text(&mut self, text: &str) {
        self.text.push_str(text);
    }

    /// Text with its reading above it; with no reading it stays bare.
    pub(crate) fn ruby(&mut self, text: &str, reading: &str) {
        if reading.is_empty() {
            self.text(text);
            return;
        }
        self.flush();
        self.done.push(CaptionSegment::Ruby { text: text.to_owned(), reading: reading.to_owned() });
    }

    pub(crate) fn finish(mut self) -> Vec<CaptionSegment> {
        self.flush();
        cap(self.done)
    }

    fn flush(&mut self) {
        if !self.text.is_empty() {
            let text = std::mem::take(&mut self.text);
            self.done.push(CaptionSegment::Text { text });
        }
    }
}

/// Past the cap, the rest of the line becomes one bare segment.
pub(crate) fn cap(mut segments: Vec<CaptionSegment>) -> Vec<CaptionSegment> {
    if segments.len() <= MAX_LINE_SEGMENTS {
        return segments;
    }
    let rest: String = segments.drain(MAX_LINE_SEGMENTS - 1..).map(|segment| segment.text().to_owned()).collect();
    segments.push(CaptionSegment::Text { text: rest });
    segments
}

#[cfg(test)]
mod tests {
    use super::{Segments, cap};
    use crate::caption::{CaptionSegment, MAX_LINE_SEGMENTS};

    #[test]
    fn bare_text_merges_and_empty_readings_stay_bare() {
        let mut segments = Segments::default();
        segments.text("a");
        segments.ruby("b", "");
        segments.ruby("c", "x");
        segments.text("d");
        assert_eq!(
            segments.finish(),
            [
                CaptionSegment::Text { text: "ab".into() },
                CaptionSegment::Ruby { text: "c".into(), reading: "x".into() },
                CaptionSegment::Text { text: "d".into() },
            ]
        );
    }

    #[test]
    fn segments_past_the_cap_become_one_bare_segment() {
        let many: Vec<_> = (0..200).map(|i| CaptionSegment::Ruby { text: (i % 10).to_string(), reading: "r".into() }).collect();
        let capped = cap(many);
        assert_eq!(capped.len(), MAX_LINE_SEGMENTS);
        let tail = (MAX_LINE_SEGMENTS - 1..200).map(|i| (i % 10).to_string()).collect::<Vec<_>>().concat();
        assert_eq!(capped.last(), Some(&CaptionSegment::Text { text: tail }));
    }
}
