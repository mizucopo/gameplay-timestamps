//! A single named drop can share a short, stacked loot feed with counted currency.
use std::collections::BTreeSet;

use anyhow::Result;
use image::{DynamicImage, GrayImage, Luma, RgbImage, imageops};

use crate::{
    analyze::{Analyzer, Event},
    media::{Frame, VideoSource},
    ocr,
};

#[derive(Clone, Copy)]
struct TextBox {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

fn bright(img: &RgbImage, x: u32, y: u32) -> bool {
    img.get_pixel(x, y).0.into_iter().all(|c| c >= 165)
}

// A translucent ribbon leaves a blank margin around its light, left-aligned
// glyphs. Reject a bright scene or a menu table before performing any OCR.
fn text_box(img: &RgbImage, top: u32) -> Option<TextBox> {
    let (w, h) = img.dimensions();
    let (left, right) = (w * 728 / 1000, w * 950 / 1000);
    let (top, bottom) = (h * top / 1000, h * (top + 55) / 1000);
    if right <= left + 4 || bottom <= top + 4 {
        return None;
    }
    for x in (left..right).step_by((w / 65).max(1) as usize) {
        if bright(img, x, top) || bright(img, x, bottom - 1) {
            return None;
        }
    }
    let (mut x1, mut y1, mut x2, mut y2) = (right, bottom, left, top);
    for y in top..bottom {
        for x in left..right {
            if bright(img, x, y) {
                x1 = x1.min(x);
                x2 = x2.max(x);
                y1 = y1.min(y);
                y2 = y2.max(y);
            }
        }
    }
    (x1 < left + w / 45
        && x1 > left
        && x2 > x1 + w / 55
        && x2 + 2 < right
        && y1 > top
        && y2 + 1 < bottom
        && y2 > y1 + h / 90)
        .then(|| TextBox {
            x: x1,
            y: y1,
            w: x2 - x1 + 1,
            h: y2 - y1 + 1,
        })
}

pub(super) fn stacked_ribbons(img: &RgbImage) -> bool {
    text_box(img, 794)
        .zip(text_box(img, 711))
        .is_some_and(|(lower, upper)| {
            lower.x.abs_diff(upper.x) <= img.width() / 120
                && lower.h.abs_diff(upper.h) <= img.height() / 45
        })
}

// Remove the scrolling, tinted scenery from behind the lettering. Padding is
// important for short labels read by both Tesseract and custom OCR adapters.
fn paper(img: &RgbImage) -> Option<GrayImage> {
    let b = text_box(img, 794)?;
    let mask = GrayImage::from_fn(b.w, b.h, |x, y| {
        // Keep the softer edges around the bright glyphs used to locate the row.
        Luma([
            if img
                .get_pixel(b.x + x, b.y + y)
                .0
                .into_iter()
                .all(|v| v >= 145)
            {
                0
            } else {
                255
            },
        ])
    });
    let pad = (img.height() / 48).max(2);
    let mut paper = GrayImage::from_pixel(b.w + 2 * pad, b.h + 2 * pad, Luma([255]));
    imageops::replace(&mut paper, &mask, i64::from(pad), i64::from(pad));
    Some(paper)
}

fn gain(text: &str) -> Option<String> {
    text.split_whitespace()
        .find(|s| {
            s.strip_prefix(['+', '＋']).is_some_and(|digits| {
                (1..=6).contains(&digits.len())
                    && digits.bytes().all(|b| b.is_ascii_digit())
                    && digits != "0"
            })
        })
        .map(str::to_owned)
}

fn corner_gain(img: &RgbImage) -> Result<Option<String>> {
    // Only the positive balance indicator in the top-right HUD is relevant.
    // Isolate its light digits from the coloured backing before sparse OCR.
    let (w, h) = img.dimensions();
    let (x, y) = (w * 79 / 100, h * 47 / 1000);
    let mask = GrayImage::from_fn((w * 74 / 1000).max(1), (h * 49 / 1000).max(1), |dx, dy| {
        Luma([
            if img
                .get_pixel(x + dx, y + dy)
                .0
                .into_iter()
                .all(|v| v >= 145)
            {
                0
            } else {
                255
            },
        ])
    });
    let digits = imageops::resize(
        &mask,
        mask.width() * 2,
        mask.height() * 2,
        imageops::FilterType::Lanczos3,
    );
    let mut padded = GrayImage::from_pixel(digits.width() + 18, digits.height() + 18, Luma([255]));
    imageops::replace(&mut padded, &digits, 9, 9);
    let text = super::recognize(&DynamicImage::ImageLuma8(padded), None)?
        .split_whitespace()
        .collect::<String>();
    let Some((_, after)) = text.split_once(['+', '＋']) else {
        return Ok(None);
    };
    let number: String = after.chars().take_while(char::is_ascii_digit).collect();
    Ok(gain(&format!("+{number}")))
}

fn resolve_name(
    local: &str,
    words: &BTreeSet<&str>,
    use_model: bool,
    reread: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if use_model {
        return reread();
    }
    let alternative = |word: &str| super::reread::one_glyph(word, local);
    if words.contains(local) || local.chars().count() < 5 || !words.iter().any(|w| alternative(w)) {
        return Some(local.to_owned());
    }
    // A different known spelling and two identical OCR mistakes can coexist.
    // Resolve the disagreement on the actual ribbon before recording either name.
    reread().filter(|name| name == local || (words.contains(name.as_str()) && alternative(name)))
}

fn read(
    frame: &Frame,
    a: &Analyzer<'_>,
    words: &BTreeSet<&str>,
    reader: &mut super::reread::Reader,
) -> Result<Option<(String, String)>> {
    let img = image::load_from_memory(&frame.jpeg)?;
    let Some(rgb) = img.as_rgb8().filter(|v| stacked_ribbons(v)) else {
        return Ok(None);
    };
    let Some(mask) = paper(rgb) else {
        return Ok(None);
    };
    let tally = gain(&ocr::read(&frame.jpeg, a.ocr_command)?);
    let tally = if tally.is_none() && a.ocr_command.is_none() {
        corner_gain(rgb)?
    } else {
        tally
    };
    let Some(tally) = tally else {
        return Ok(None);
    };
    let local = super::recognize(
        &DynamicImage::ImageRgb8(DynamicImage::ImageLuma8(mask.clone()).into_rgb8()),
        a.ocr_command,
    )?;
    let local = local.split_whitespace().collect::<String>();
    let name = resolve_name(&local, words, a.ocr_command.is_none(), || {
        let (w, h) = rgb.dimensions();
        let picture = img.crop_imm(
            w * 678 / 1000,
            h * 785 / 1000,
            w * 298 / 1000,
            h * 79 / 1000,
        );
        let prompt = "戦利品通知の一行を拡大しました。アイコンの右に書かれた日本語の品名だけを、一字ずつ画面通りに写してください。読めない場合は空文字にしてください。";
        reader.read(frame.second, &local, &mask, &picture, prompt, a.model)
    });
    let Some(name) = name.filter(|s| super::valid_name(s)) else {
        return Ok(None);
    };
    // The small stylized digits can disagree across Tesseract reads. Only
    // their positive sign is evidence for a pickup.
    let tally = if a.ocr_command.is_none() { "+" } else { &tally };
    let text = format!("{name}\n{tally}");
    Ok(Some((name, text)))
}

pub(super) fn confirm(
    seeds: BTreeSet<u64>,
    events: &[Event],
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<Vec<super::Sighting>> {
    let mut reader = super::reread::Reader::default();
    let words = events
        .iter()
        .flat_map(|e| crate::evidence::timed_lines(e.seen, &e.ocr))
        .flat_map(|(_, text)| text.split_whitespace())
        .filter(|w| super::valid_name(w))
        .collect();
    super::repeated(
        video,
        seeds,
        "戦利品通知",
        |frame| read(frame, a, &words, &mut reader),
        |first, proof| {
            let basis = format!(
                "{}秒と{}秒の戦利品通知の下段に「{}」。両方の画面に加算表示。",
                first.frame.second, proof.frame.second, first.name
            );
            super::witnessed(first, proof, &first.frame, basis, a.dir)
        },
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};

    #[test]
    fn disputed_crop_requires_agreement_from_the_unprompted_reread() {
        let crop = "テッキュウのパネ";
        let source = "テッキュウのバネ";
        let words = BTreeSet::from([source]);
        for answer in [None, Some(""), Some("ヘビの下あご")] {
            assert!(resolve_name(crop, &words, false, || answer.map(str::to_owned)).is_none());
        }
        for answer in [crop, source] {
            assert_eq!(
                resolve_name(crop, &words, false, || Some(answer.into())).as_deref(),
                Some(answer)
            );
        }
        assert_eq!(
            resolve_name(source, &words, false, || panic!("already agrees")).as_deref(),
            Some(source)
        );
    }

    #[test]
    fn silent_field_feed_preserves_two_adjacent_names_and_the_held_display() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let video = tmp.path().join("feed.mkv");
        let filters = [
            "drawbox=x=470:y=262:w=70:h=9:c=white:t=fill",
            "drawbox=x=470:y=291:w=80:h=9:c=white:t=fill:enable='between(t,0,1)'",
            "drawbox=x=470:y=291:w=40:h=9:c=white:t=fill:enable='between(t,2,3)'",
            "drawbox=x=470:y=291:w=60:h=9:c=white:t=fill:enable='between(t,4,5)'",
            "drawbox=x=100:y=80:w=8:h=8:c=red:t=fill:enable='eq(t,3)'",
        ]
        .join(",");
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=black:s=640x360:r=1:d=8",
                    "-vf",
                    &filters,
                    "-c:v",
                    "ffv1"
                ])
                .arg(&video)
                .status()?
                .success()
        );
        let adapter = tmp.path().join("read-feed");
        // The two mock names have different widths. The full screen supplies
        // the gain, and the cropped name supplies its own reading.
        fs::write(
            &adapter,
            r#"#!/usr/bin/env python3
import json, subprocess, sys
data=subprocess.check_output(["ffprobe","-v","error","-show_entries","stream=width","-of","json","pipe:0"],
                             input=sys.stdin.buffer.read())
width=json.loads(data)["streams"][0]["width"]
if 90 <= width < 300:
    sys.exit(1)
print("+8" if width >= 300 else ("白い石" if width < 65 else "蒼い石"))
"#,
        )?;
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o755))?;
        fs::create_dir(tmp.path().join("frames"))?;
        let model = crate::model::Model::connect("http://localhost", Some("unused".into()), None)?;
        let analyzer = Analyzer {
            game: "",
            edition: "",
            dir: tmp.path(),
            use_ocr: true,
            ocr_command: Some(&adapter),
            model: &model,
        };
        let mut drops = crate::item::Drops::default();
        crate::media::scan(VideoSource::from_path(&video), 1, |frame| {
            let img = image::load_from_memory(&frame.jpeg)?;
            drops.observe(&frame, &img);
            Ok(())
        })?;
        let mut events = Vec::new();
        crate::item::supplement(
            &mut events,
            &analyzer,
            VideoSource::from_path(&video),
            drops,
        )?;
        let seen: Vec<_> = events
            .iter()
            .map(|e| {
                (
                    e.start,
                    e.seen,
                    e.heading.as_str(),
                    e.screen_label.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                (2, 3, "「白い石」を入手", Some("白い石")),
                (4, 5, "「蒼い石」を入手", None)
            ]
        );
        for e in events {
            assert!(tmp.path().join(e.evidence_image).is_file());
            assert!(tmp.path().join(e.start_image.unwrap()).is_file());
        }
        Ok(())
    }
}
