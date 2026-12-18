//! Keep the Windows capture guide in step with `fit_image`.

#[test]
fn windows_capture_describes_jpeg_retries_and_final_coordinates() -> Result<(), &'static str> {
    let page = include_str!("../../../docs/how-it-works/computer-use.md");
    let (_, section) = page.split_once("## The Windows backend").ok_or("missing Windows backend")?;
    let (windows, _) = section.split_once("\n## ").ok_or("missing end of Windows backend")?;
    let (_, bullet) = windows.split_once("**Capture.**").ok_or("missing Windows capture")?;
    let capture = bullet.split_once("\n- ").map_or(bullet, |(text, _)| text);
    let text = capture.split_whitespace().collect::<Vec<_>>().join(" ");
    let (_, retries) = text.split_once("JPEG quality 80, then 60 and 40").ok_or("wrong JPEG quality sequence")?;
    assert!(retries.contains("512 KiB inline limit"));
    assert!(retries.contains("halves both dimensions and repeats"));
    assert!(retries.contains("final JPEG pixels"));
    assert!(!text.to_ascii_lowercase().contains("png"));
    assert!(!text.contains("320"));
    Ok(())
}
