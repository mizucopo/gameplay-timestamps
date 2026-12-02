//! Check the selected title menu, the first playable scene and the opening film.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::Result;
use image::{DynamicImage, imageops::FilterType};

use crate::{
    analyze::{Analyzer, Event, japanese, save},
    evidence::timed_lines,
    item::diving_hud,
    media::{Frame, VideoSource},
    notice::{recognize, supplemental_ocr},
    ocr,
    scene::Signal,
    speech::frames::sample,
    visit,
};

use super::milestone;

fn compact(text: &str) -> String {
    text.split_whitespace().collect()
}

fn seconds(events: &[Event], matches: fn(&str) -> bool) -> BTreeSet<u64> {
    events
        .iter()
        .flat_map(|event| {
            timed_lines(event.seen, &event.ocr)
                .filter_map(|(second, text)| {
                    (second.abs_diff(event.seen) <= 4 && matches(&compact(text))).then_some(second)
                })
                .chain(matches(&compact(&event.basis)).then_some(event.seen))
        })
        .collect()
}

fn words<const N: usize>(readings: [(u64, &str); N]) -> String {
    readings
        .into_iter()
        .flat_map(|(t, text)| text.lines().map(move |line| format!("{t} {line}")))
        .collect::<Vec<_>>()
        .join("\n")
}

struct Reader<'a> {
    command: Option<&'a Path>,
    warned: bool,
}

impl Reader<'_> {
    fn read(&mut self, frame: &Frame) -> String {
        supplemental_ocr(ocr::read(&frame.jpeg, self.command), &mut self.warned)
    }

    fn crop(&mut self, frame: &Frame, bounds: [u32; 4], high_contrast: bool) -> Result<String> {
        let image = image::load_from_memory(&frame.jpeg)?;
        let [left, top, right, bottom] = bounds;
        let (w, h) = (image.width(), image.height());
        let (x, y) = (w * left / 100, h * top / 100);
        let region = image.crop_imm(
            x,
            y,
            (w * right / 100 - x).max(1),
            (h * bottom / 100 - y).max(1),
        );
        let mut region = region.resize_exact(
            region.width() * 2,
            region.height() * 2,
            FilterType::CatmullRom,
        );
        if high_contrast {
            let mut gray = region.into_luma8();
            let min = gray.iter().min().copied().unwrap_or(0);
            let max = gray.iter().max().copied().unwrap_or(0);
            let cutoff = min + (max - min) / 2;
            gray.iter_mut()
                .for_each(|pixel| *pixel = if *pixel > cutoff { 255 } else { 0 });
            region = DynamicImage::ImageLuma8(gray);
        }
        Ok(supplemental_ocr(
            recognize(&region, self.command),
            &mut self.warned,
        ))
    }

    fn proof(
        &mut self,
        frame: &Frame,
        matches: fn(&str) -> bool,
        bounds: [u32; 4],
        high_contrast: bool,
    ) -> Result<Option<String>> {
        let text = self.read(frame);
        if matches(&compact(&text)) {
            return Ok(Some(text));
        }
        let text = self.crop(frame, bounds, high_contrast)?;
        Ok(matches(&compact(&text)).then_some(text))
    }
}

fn title_menu(text: &str) -> bool {
    ["ゲームスタート", "オプション", "ゲーム終了"]
        .into_iter()
        .all(|label| text.contains(label))
}

fn guide_introduction(text: &str) -> bool {
    text.contains("案内人でござい")
}

fn operating_instruction(text: &str) -> bool {
    ["メニューボタン", "操作方法", "チュートリアル"]
        .into_iter()
        .any(|label| text.contains(label))
}

fn tutorial(
    events: &[Event],
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
    ocr: &mut Reader<'_>,
) -> Result<Option<Event>> {
    let instructions = seconds(events, operating_instruction);
    for t in seconds(events, guide_introduction) {
        let instructions: Vec<_> = instructions.range(t..=t + 35).copied().collect();
        if instructions.is_empty() {
            continue;
        }
        let frames = sample(
            video,
            (t.saturating_sub(26)..=t)
                .chain(instructions.iter().copied())
                .collect(),
        )?;
        let Some(guide) = frames.get(&t) else {
            continue;
        };
        let Some(introduction) = ocr.proof(guide, guide_introduction, [25, 86, 72, 92], true)?
        else {
            continue;
        };
        let mut witnessed = None;
        for frame in instructions.iter().filter_map(|second| frames.get(second)) {
            if let Some(text) = ocr.proof(frame, operating_instruction, [20, 77, 82, 94], false)? {
                witnessed = Some((frame, text));
                break;
            }
        }
        let Some((proof, instruction)) = witnessed else {
            continue;
        };
        // The title menu must lead into a fade and the witnessed guide
        // introduction. The same labels in a menu held open are insufficient.
        for (&fade, frame) in frames
            .range(t.saturating_sub(23)..t.saturating_sub(5))
            .rev()
        {
            if !Signal::measure(frame, None)?.dark {
                continue;
            }
            for (_, menu) in frames.range(fade.saturating_sub(4)..fade).rev() {
                let mut text = ocr.read(menu);
                if !title_menu(&compact(&text)) {
                    // Isolate the highlighted entry and remaining choices as
                    // the background makes their brightness differ.
                    text = format!(
                        "{}\n{}",
                        ocr.crop(menu, [2, 65, 23, 72], false)?,
                        ocr.crop(menu, [2, 74, 23, 88], true)?
                    );
                }
                if title_menu(&compact(&text)) {
                    let detail = format!(
                        "タイトルメニューから暗転を経て、案内人が登場し（{}）、操作の説明を始める。",
                        save(a.dir, guide)?
                    );
                    return milestone(
                        a,
                        menu,
                        proof,
                        "チュートリアル開始".into(),
                        detail,
                        words([
                            (menu.second, &text),
                            (t, &introduction),
                            (proof.second, &instruction),
                        ]),
                    )
                    .map(Some);
                }
            }
        }
    }
    Ok(None)
}

fn disclaimer(text: &str) -> bool {
    text.contains("この物語") && text.contains("フィクション") && text.contains("実在")
}

fn first_scene(
    events: &[Event],
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
    ocr: &mut Reader<'_>,
) -> Result<Option<Event>> {
    let Some(arrival) = events
        .iter()
        .filter(|event| visit::confirmed(event))
        .min_by_key(|event| event.start)
    else {
        return Ok(None);
    };
    for t in seconds(events, disclaimer).range(arrival.start.saturating_sub(36)..arrival.start) {
        let end = (t + 20).min(arrival.start);
        let frames = sample(video, (*t..end).chain([arrival.seen]).collect())?;
        let Some(card) = frames.get(t) else { continue };
        let Some(field) = frames.get(&arrival.seen) else {
            continue;
        };
        let Some(text) = ocr.proof(card, disclaimer, [18, 25, 82, 54], true)? else {
            continue;
        };
        let mut fade = None;
        for (&second, frame) in frames.range(t + 1..end) {
            if Signal::measure(frame, None)?.dark {
                fade.get_or_insert(second);
            } else if let Some(fade) = fade {
                if second - fade <= 6 && !disclaimer(&compact(&ocr.read(frame))) {
                    let detail = format!(
                        "冒頭のフィクション表記（{}）に続く暗転後、物語が始まり、最初の作中日時と場所へ進む。",
                        save(a.dir, card)?
                    );
                    return milestone(
                        a,
                        frame,
                        field,
                        "ゲームスタート".into(),
                        detail,
                        format!("{}\n{}", words([(*t, &text)]), arrival.ocr),
                    )
                    .map(Some);
                }
                break;
            }
        }
    }
    Ok(None)
}

fn publisher(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.to_ascii_lowercase();
        line.trim_end()
            .strip_suffix(" presents")
            .is_some_and(|name| !name.trim().is_empty())
    })
}

fn active_dive(frame: &Frame) -> Result<bool> {
    let image = image::load_from_memory(&frame.jpeg)?;
    Ok(image.as_rgb8().is_some_and(diving_hud))
}

fn opening_boundary(
    frames: &BTreeMap<u64, Frame>,
    credit: u64,
) -> Result<Option<(&Frame, &Frame)>> {
    let Some(mut onset) = frames.get(&credit) else {
        return Ok(None);
    };
    for (_, frame) in frames.range(..credit).rev() {
        if frame.second + 1 != onset.second {
            break;
        }
        if active_dive(frame)? {
            let previous = frame.second.checked_sub(1).and_then(|t| frames.get(&t));
            if credit - onset.second >= 4 && previous.map(active_dive).transpose()? == Some(true) {
                return Ok(Some((frame, onset)));
            }
            break;
        }
        onset = frame;
    }
    Ok(None)
}

fn game_title(text: &str, game: &str, archived: &Event) -> bool {
    let game = compact(game);
    !title_menu(&compact(text))
        && text.lines().map(compact).any(|line| {
            japanese(&line)
                && line.chars().count() >= 4
                && (game.contains(&line)
                    || timed_lines(archived.seen, &archived.ocr).any(|(t, stored)| {
                        t.abs_diff(archived.seen) <= 2 && compact(stored) == line
                    }))
        })
}

fn opening(
    events: &[Event],
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
    ocr: &mut Reader<'_>,
) -> Result<Option<Event>> {
    for candidate in events
        .iter()
        .filter(|event| event.heading.contains("ゲームタイトル") || event.heading == "タイトル画面")
    {
        let t = candidate.seen;
        let frames = sample(video, (t.saturating_sub(43)..=t + 2).collect())?;
        let Some((title, text)) = std::iter::once(t)
            .chain((t.saturating_sub(2)..=t + 2).filter(|&second| second != t))
            .filter_map(|second| frames.get(&second))
            .find_map(|frame| {
                let text = ocr.read(frame);
                game_title(&text, a.game, candidate).then_some((frame, text))
            })
        else {
            continue;
        };

        let mut preceding = None;
        for (_, card) in frames.range(title.second.saturating_sub(14)..title.second) {
            let credit = ocr.read(card);
            if !publisher(&credit) {
                preceding = None;
                continue;
            }
            let first = preceding.get_or_insert(card);
            if card.second != first.second + 1 {
                continue;
            }
            // Backtrack from the publisher credit to the last playable frame,
            // keeping the title card itself as the proof of this opening film.
            if let Some((play, onset)) = opening_boundary(&frames, first.second)? {
                let detail = format!(
                    "潜水ゲージがある操作画面（{}）から映像に切り替わり、提供表示（{}）と作品のタイトルが続く。",
                    save(a.dir, play)?,
                    save(a.dir, card)?
                );
                return milestone(
                    a,
                    onset,
                    title,
                    "オープニング".into(),
                    detail,
                    words([(card.second, &credit), (title.second, &text)]),
                )
                .map(Some);
            }
        }
    }
    Ok(None)
}

pub(super) fn detect(
    events: &[Event],
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<Vec<Event>> {
    if !a.use_ocr {
        return Ok(Vec::new());
    }
    let mut ocr = Reader {
        command: a.ocr_command,
        warned: false,
    };
    Ok([
        tutorial(events, a, video, &mut ocr)?,
        first_scene(events, a, video, &mut ocr)?,
        opening(events, a, video, &mut ocr)?,
    ]
    .into_iter()
    .flatten()
    .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, codecs::jpeg::JpegEncoder};

    #[test]
    fn opening_begins_when_confirmed_control_disappears_without_a_gap() -> Result<()> {
        fn picture(hud: bool) -> Result<Vec<u8>> {
            let mut img = RgbImage::from_pixel(640, 360, Rgb([8, 23, 17]));
            if hud {
                let y = img.height() * 91 / 100;
                for (left, right, rgb) in [(36, 43, [42, 200, 244]), (58, 63, [108, 115, 125])] {
                    for x in img.width() * left / 100..img.width() * right / 100 {
                        for y in y - 4..=y + 4 {
                            img.put_pixel(x, y, Rgb(rgb));
                        }
                    }
                }
            }
            let mut jpeg = Vec::new();
            JpegEncoder::new_with_quality(&mut jpeg, 96).encode_image(&img)?;
            Ok(jpeg)
        }
        let hud = picture(true)?;
        let film = picture(false)?;
        let mut frames: BTreeMap<_, _> = (20..=31)
            .map(|second| {
                let jpeg = if second <= 23 { &hud } else { &film };
                (
                    second,
                    Frame {
                        second,
                        jpeg: jpeg.clone(),
                    },
                )
            })
            .collect();
        let boundary =
            opening_boundary(&frames, 31)?.map(|(play, start)| (play.second, start.second));
        assert_eq!(boundary, Some((23, 24)));
        frames.remove(&27);
        assert!(opening_boundary(&frames, 31)?.is_none());
        Ok(())
    }

    #[test]
    fn scene_nominations_require_on_screen_context() {
        assert!(title_menu("ゲームスタート\nオプション\nゲーム終了"));
        assert!(!title_menu("オプションからゲームスタート"));
        assert!(guide_introduction("こちらの案内人でございます。"));
        assert!(operating_instruction("こちらがメニューボタンです。"));
        assert!(!guide_introduction("ここに案内人がいた。"));
        assert!(disclaimer(
            "この物語は実在の出来事をもとにしたフィクションです。"
        ));
        assert!(!disclaimer("ここはフィクションの島です。"));
        assert!(publisher("SQUARE ENIX Presents"));
        assert!(!publisher("She presents the new options."));
    }
}
