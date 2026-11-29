//! Event OCR can contain multiple lines from each timestamped source frame.

pub(crate) fn timed_lines(seen: u64, ocr: &str) -> impl Iterator<Item = (u64, &str)> {
    let mut second = seen; // Single-frame and older observations need no prefix.
    ocr.lines().map(move |line| {
        if let Some((prefix, text)) = line.split_once(' ')
            && let Ok(time) = prefix.parse()
        {
            second = time;
            (second, text)
        } else {
            (second, line)
        }
    })
}
