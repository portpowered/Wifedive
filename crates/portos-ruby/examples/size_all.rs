//! Size probe: the built-in annotator with every language's tables.

use std::hint::black_box;
use std::io::Write;

use portos_ruby::{Annotator, Builtin};

fn main() -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    for sentence in ["今日は家で寿司を食べます", "我要去银行，然后走路回家", "안녕하세요, 같이 갈까요?"] {
        let (_, segments) = Builtin.annotate(black_box(sentence));
        writeln!(out, "{}", segments.len())?;
    }
    Ok(())
}
