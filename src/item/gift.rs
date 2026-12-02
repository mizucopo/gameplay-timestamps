//! A speaker's dialogue followed by a separate system message recording receipt.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use image::{DynamicImage, GrayImage, Luma, RgbImage};

use crate::{
    analyze::Analyzer,
    media::{Frame, VideoSource},
    speech::frames::sample,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Panel {
    Speech,
    Message,
}

fn edge(img: &RgbImage, y: u32, xs: &[u32]) -> bool {
    let (w, h) = img.dimensions();
    let below = (y + (h / 90).max(1)).min(h - 1);
    xs.iter().all(|&x| {
        let x = w * x / 100;
        let top = img.get_pixel(x, y).0;
        let inner = img.get_pixel(x, below).0;
        top.into_iter().min().unwrap() > 135 && inner.into_iter().max().unwrap() < 100
    })
}

// The speaker tab covers the left end of a dialogue box's top border.
// An uninterrupted border belongs to the system message. Neither shape
// supplies the item name or declares that a transfer occurred.
pub(super) fn panel(img: &RgbImage) -> Option<Panel> {
    let h = img.height();
    if h < 32 || img.width() < 64 {
        return None;
    }
    let y = (h * 73 / 100..h * 76 / 100).find(|&y| edge(img, y, &[49, 55, 62, 70]))?;
    if edge(img, y, &[26, 29, 32]) {
        return Some(Panel::Message);
    }
    (y.saturating_sub(h * 7 / 100)..y.saturating_sub(h * 3 / 100))
        .any(|t| edge(img, t, &[25, 27, 30]))
        .then_some(Panel::Speech)
}

fn received(text: &str) -> Option<String> {
    let line = text.split_whitespace().collect::<String>();
    let sentence = line.trim_end_matches(['。', '！', '!']);
    let item = receipt_subject(sentence)?.trim_matches(['「', '」', '『', '』']);
    (super::valid_name(item) && !item.contains('を')).then(|| item.to_owned())
}

pub(super) fn receipt_subject(sentence: &str) -> Option<&str> {
    [
        "を手に入れた",
        "を手に入れました",
        "を受け取った",
        "を受け取りました",
        "を入手した",
        "を入手しました",
        "を獲得した",
        "を獲得しました",
    ]
    .iter()
    .find_map(|verb| sentence.strip_suffix(verb))
    .filter(|subject| !subject.is_empty())
}

pub(super) fn has_receipt(screen: &str) -> bool {
    screen
        .split_inclusive(['。', '！', '!', '？', '?'])
        .any(|line| {
            // The verb may wrap to the next OCR line, or a menu column
            // may follow an unpunctuated receipt on the same line.
            let mut sentence = String::new();
            let mut words = line.split_whitespace().peekable();
            while let Some(word) = words.next() {
                sentence.push_str(word);
                if receipt_subject(sentence.trim_end_matches(['。', '！', '!'])).is_some()
                    && words.peek().is_none_or(|next| {
                        !next.starts_with(|c: char| matches!(c, 'ぁ'..='ん' | '？' | '?'))
                    })
                {
                    return true;
                }
            }
            false
        })
}

fn receipt(
    frame: &Frame,
    a: &Analyzer<'_>,
    reader: &mut super::reread::Reader,
) -> Result<Option<(String, String)>> {
    let img = image::load_from_memory(&frame.jpeg)?;
    let Some(rgb) = img.as_rgb8() else {
        return Ok(None);
    };
    if panel(rgb) != Some(Panel::Message) {
        return Ok(None);
    }
    let (w, h) = (img.width(), img.height());
    let line = img.crop_imm(
        w / 4,
        h * 766 / 1000,
        (w * 51 / 100).max(1),
        (h * 8 / 100).max(1),
    );
    let text = super::recognize(&line, a.ocr_command)?
        .split_whitespace()
        .collect::<String>();
    let Some(name) = received(&text) else {
        return Ok(None);
    };
    if a.ocr_command.is_some() {
        return Ok(Some((name, text)));
    }
    // Tesseract can carry the same dakuten error across otherwise legible
    // messages. An explicit receipt verb must be read before asking about its name.
    let mask = GrayImage::from_fn(line.width(), line.height(), |x, y| {
        Luma([
            if rgb
                .get_pixel(w / 4 + x, h * 766 / 1000 + y)
                .0
                .into_iter()
                .all(|v| v >= 150)
            {
                0
            } else {
                255
            },
        ])
    });
    let picture = img.crop_imm(w * 23 / 100, h * 739 / 1000, w * 53 / 100, h * 118 / 1000);
    let prompt = "ゲームのシステムメッセージの拡大画像です。実際の取得を明示している文から、取得した品名だけを画面通りに写してください。使用・約束・不明の場合は空文字にしてください。";
    let Some(verified) = reader.read(frame.second, &name, &mask, &picture, prompt, a.model) else {
        return Ok(None);
    };
    if name == verified {
        return Ok(Some((name, text)));
    }
    Ok(super::reread::one_glyph(&name, &verified)
        .then(|| (verified.clone(), format!("{text}\n{verified}"))))
}

// Rewind only through a sequence of dialogue continuing from a witnessed
// fade. A gap in the conversation leaves the first receipt as the chapter.
fn dialogue_start(photos: &BTreeMap<u64, Frame>, first: u64) -> Result<Option<u64>> {
    let mut entrance = None;
    let mut dark = false;
    let mut speakers = Vec::new();
    for (&t, f) in photos.range(..first) {
        let img = image::load_from_memory(&f.jpeg)?;
        let now_dark = dark_screen(&img);
        if now_dark && !dark {
            entrance = Some(t);
            speakers.clear();
        }
        dark = now_dark;
        if img.as_rgb8().and_then(panel) == Some(Panel::Speech) {
            speakers.push(t);
        }
    }
    let Some(start) = entrance else {
        return Ok(None);
    };
    Ok((start > 0
        && photos.contains_key(&(start - 1))
        && speakers.len() >= 2
        && speakers[0] - start <= 8
        && first - speakers[speakers.len() - 1] <= 9
        && speakers.windows(2).all(|s| s[1] - s[0] <= 9))
    .then_some(start))
}

fn dark_screen(img: &DynamicImage) -> bool {
    let preview = img.thumbnail_exact(32, 18).into_luma8();
    preview.iter().filter(|&&v| v >= 22).count() * 100 < preview.len() * 3
}

pub(super) fn confirm(
    messages: &BTreeSet<u64>,
    speakers: &BTreeSet<u64>,
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<Vec<super::Sighting>> {
    // A recording can start on the receipt. Later in the recording a message
    // must directly follow on-screen dialogue to nominate a gift.
    let seeds = messages
        .iter()
        .copied()
        .filter(|&t| t <= 5 || speakers.range(t.saturating_sub(12)..t).next().is_some());
    let mut reader = super::reread::Reader::default();
    super::repeated(
        video,
        seeds,
        "受取表示",
        |frame| receipt(frame, a, &mut reader),
        |first, proof| {
            let t = first.frame.second;
            let before = sample(video, (t.saturating_sub(75)..t).collect())?;
            let opening = dialogue_start(&before, t)?.and_then(|second| before.get(&second));
            let mut basis = format!(
                "{t}秒と{}秒の取得文で「{}」の受取を確認。",
                proof.frame.second, proof.name
            );
            if let Some(start) = opening {
                basis.push_str(&format!("{}秒の暗転後に会話が続く。", start.second));
            }
            super::witnessed(first, proof, opening.unwrap_or(&first.frame), basis, a.dir)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_receipt_is_distinct_from_its_promise_and_later_use() {
        assert_eq!(
            received("月のかけらを\n手に入れた。").as_deref(),
            Some("月のかけら")
        );
        for other in [
            "月のかけらを天にかざした！",
            "月のかけらを手に入れたい。",
            "月のかけらを受け取ってほしい。",
            "月のかけらを使うと宝石を入手した。",
        ] {
            assert!(received(other).is_none(), "{other}");
        }
    }
}
