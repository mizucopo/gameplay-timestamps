//! A load confirmation identifies the chosen save slot immediately before play returns.
use std::collections::BTreeMap;

use anyhow::Result;

use super::{chapter_heading, normalized_number};
use crate::{
    analyze::{Analyzer, Event, event_ocr, save},
    editor,
    media::{Frame, VideoSource},
    notice::recognize,
    ocr,
    scene::Signal,
    speech::frames::sample,
};

fn chapter_on_save(screen: &str) -> Option<String> {
    // The save list can show several different chapters, or several slots
    // from the same chapter. Only a single, separately printed label counts.
    let mut markers = screen.lines().filter_map(chapter_heading);
    let (printed, tail) = markers.next()?;
    if !tail.trim().is_empty() || markers.next().is_some() {
        return None;
    }
    normalized_number(printed)
}

// Some dialogs visibly have cancel selected. Keep this explicit rejection
// distinct from an unreadable choice when trying a higher-contrast OCR pass.
fn load_decision(screen: &str) -> Option<bool> {
    const NEGATIVE: &[&str] = &[
        "キャンセル",
        "いいえ",
        "ロードしない",
        "読み込まない",
        "やめる",
        "戻る",
        "no",
        "cancel",
        "back",
    ];
    let mut question = false;
    let mut load = false;
    let mut cancel = false;
    for line in screen.lines() {
        let line: String = line.split_whitespace().collect::<String>().to_lowercase();
        let label = line.trim_start_matches(|c: char| !c.is_alphanumeric());
        // The buttons can be side by side in the same OCR line. Read the
        // option immediately following the cursor, wherever the cursor occurs.
        for (offset, cursor) in
            line.match_indices(['✓', '✔', '☑', '▶', '▷', '►', '▸', '→', '>', '＞'])
        {
            let marked =
                line[offset + cursor.len()..].trim_start_matches(|c: char| !c.is_alphanumeric());
            if NEGATIVE.iter().any(|word| {
                marked.strip_prefix(word).is_some_and(|tail| {
                    tail.is_empty()
                        || tail.starts_with(|c: char| !c.is_alphanumeric())
                        || matches!(tail, "はい" | "ロードする" | "yes" | "load")
                })
            }) {
                return Some(false);
            }
        }
        cancel |= NEGATIVE.contains(&label);
        let prompt = label.trim_end_matches(['?', '？']);
        let target = prompt
            .strip_suffix("をロードしますか")
            .or_else(|| prompt.strip_suffix("を読み込みますか"));
        question |= matches!(
            prompt,
            "ロードしますか" | "loadthissavedata" | "loadthissave" | "loadthisfile"
        ) || target.is_some_and(|selected| {
            ["データ", "スロット", "セーブ", "ファイル", "ゲーム"]
                .iter()
                .any(|object| selected.ends_with(object))
        });
        load |= matches!(label, "ロードする" | "load");
    }
    (question || load && cancel).then_some(true)
}

fn before_fade(frames: &BTreeMap<u64, Frame>, resume: u64) -> Result<Option<&Frame>> {
    // Follow the dark interval back from the independently observed return
    // to play. An earlier dialog that was dismissed back to the list cannot
    // supply the identity of the save that was finally loaded.
    let mut next = resume;
    for (&t, frame) in frames.range(..resume).rev() {
        if t + 1 != next {
            break;
        }
        if !Signal::measure(frame, None)?.dark {
            return Ok((next < resume).then_some(frame));
        }
        next = t;
    }
    Ok(None)
}

fn confirmation(
    frames: &BTreeMap<u64, Frame>,
    resume: u64,
    ocr_reader: crate::ocr::Reader<'_>,
) -> Result<Option<(u64, String, String)>> {
    let Some(last) = before_fade(frames, resume)? else {
        return Ok(None);
    };
    let text = ocr::read(&last.jpeg, ocr_reader)?;
    let Some(number) = chapter_on_save(&text) else {
        return Ok(None);
    };
    if let Some(load) = load_decision(&text) {
        return Ok(load.then_some((last.second, number, text)));
    }
    // On the final picture of a fading dialog, small dark letters on the
    // dimmed panel can merge. Read the same image with stronger contrast.
    let enhanced = image::load_from_memory_with_format(&last.jpeg, image::ImageFormat::Jpeg)?
        .grayscale()
        .adjust_contrast(90.0);
    let text = recognize(&enhanced, ocr_reader)?;
    if load_decision(&text) == Some(true) && chapter_on_save(&text).as_ref() == Some(&number) {
        return Ok(Some((last.second, number, text)));
    }
    Ok(None)
}

pub(super) fn refine(
    events: &mut [Event],
    analyzer: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<Vec<(u64, String)>> {
    let mut chapters = Vec::new();
    if !analyzer.use_ocr {
        return Ok(chapters);
    }
    for event in events {
        let Some(menu) = event
            .basis
            .strip_suffix(" 秒のロード画面から暗転を挟んで操作画面に復帰")
            .and_then(|time| time.parse::<u64>().ok())
        else {
            continue;
        };
        if !editor::resumes_play(event)
            || event.start_image.is_none()
            || !(event.start.saturating_sub(25)..event.start).contains(&menu)
        {
            continue;
        }
        let frames = sample(video, (menu..event.start).collect())?;
        let (confirmed, number, text) =
            match confirmation(&frames, event.start, analyzer.ocr_reader) {
                Ok(Some(confirmed)) => confirmed,
                Ok(None) => continue,
                Err(error) => {
                    eprintln!("{menu}秒のロード確認を再読できません ({error})");
                    continue;
                }
            };
        let picture = save(analyzer.dir, &frames[&confirmed])?;
        event.basis = format!(
            "{confirmed} 秒のロード確認に第{number}章を表示。暗転を挟み{}秒に操作画面に復帰",
            event.start
        );
        event.start = confirmed;
        event.seen = confirmed;
        event.heading = format!("第{number}章 プレイ再開");
        event.start_image = Some(picture.clone());
        event.evidence_image = picture;
        event.ocr = event_ocr(
            &BTreeMap::from([(confirmed, text)]),
            confirmed,
            confirmed,
            confirmed,
            "",
        );
        chapters.push((confirmed, number));
    }
    Ok(chapters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_decision_and_single_slot_are_both_required() {
        let screen = "このセーブデータをロードしますか？\n008\nCHAPTER ０４\n町へ向かった。";
        assert_eq!(load_decision(screen), Some(true));
        assert_eq!(chapter_on_save(screen).as_deref(), Some("4"));
        assert_eq!(load_decision("このデータを読み込みますか？"), Some(true));
        assert_eq!(load_decision("追加データをダウンロードしますか？"), None);
        assert_eq!(load_decision("✓ ロ ー ド す る\n- キャンセル"), Some(true));
        assert_eq!(
            load_decision("ロード\n003\nCHAPTER 4\nスロットを選んでください"),
            None
        );
        assert_eq!(
            load_decision("このセーブデータを上書きしますか？\n保存する\nキャンセル"),
            None
        );
        assert_eq!(
            load_decision("このセーブデータをロードしますか？\nロードする\n▶ キャンセル"),
            Some(false)
        );
        for screen in [
            "このセーブデータをロードしますか？\nCHAPTER 5\nはい\n▶ いいえ",
            "Load this save?\nYes\n> No",
            "このセーブデータをロードしますか？\nはい ▶ いいえ",
            "このセーブデータをロードしますか？\n▷ いいえ　はい",
            "Load this save?\nYes  > No",
        ] {
            assert_eq!(load_decision(screen), Some(false), "{screen}");
        }
        for ambiguous in [
            "第４章\nCHAPTER 5",
            "CHAPTER 4\nCHAPTER 4",
            "CHAPTER 4 / CHAPTER 5",
            "次は第三章を読み込む。",
        ] {
            assert_eq!(chapter_on_save(ambiguous), None);
        }
    }

    #[test]
    fn returning_to_the_list_invalidates_the_previous_confirmation() -> Result<()> {
        use image::{GrayImage, Luma, codecs::jpeg::JpegEncoder};

        let mut frames = BTreeMap::new();
        // Confirmation, fade, slot list, load, return to play.
        for (second, shade) in [(7, 180), (8, 0), (9, 180), (10, 0), (11, 0)] {
            let mut jpeg = Vec::new();
            JpegEncoder::new(&mut jpeg).encode_image(&GrayImage::from_pixel(
                96,
                54,
                Luma([shade]),
            ))?;
            frames.insert(second, Frame { second, jpeg });
        }
        assert_eq!(before_fade(&frames, 12)?.map(|f| f.second), Some(9));
        frames.remove(&10);
        assert!(before_fade(&frames, 12)?.is_none());
        Ok(())
    }
}
