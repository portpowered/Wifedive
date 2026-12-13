//! Size probe without annotation: one bare segment, as a caption line with no
//! readings would carry. The baseline for `size_all`.

use std::hint::black_box;
use std::io::Write;

use portos_ruby::caption::CaptionSegment;

fn main() -> std::io::Result<()> {
    let sentence: &str = black_box("今日は家で寿司を食べます");
    let segments = black_box(vec![CaptionSegment::Text { text: sentence.to_owned() }]);
    writeln!(std::io::stdout().lock(), "{}", segments.len())
}
