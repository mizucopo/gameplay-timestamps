//! A chart or a synopsis can show a title before the scenario is played.
use std::{collections::BTreeMap, path::Path};

use anyhow::Result;
use image::{
    DynamicImage, GrayImage, Luma, RgbImage,
    imageops::{self, FilterType},
};

use crate::{
    analyze::{Analyzer, Event, japanese, save},
    evidence::timed_lines,
    media::{Frame, VideoSource},
    notice::{recognize, supplemental_ocr},
    speech::frames::sample,
    visit::{actor_name, dark, date, scenario_actor, stamp},
};

const CARD_LOOKBACK: u64 = 18;
const FADE_LIMIT: u64 = 14;
const START_PROOF: &str = "シナリオカードから本編に切り替わる";
const ARCHIVE: &str = "シナリオの開始とは別に記録。";

fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn crop(img: &DynamicImage, bounds: [u32; 4]) -> DynamicImage {
    let [x, y, right, bottom] = bounds;
    let (w, h) = (img.width(), img.height());
    let (x, y) = (x * w / 100, y * h / 100);
    img.crop_imm(
        x,
        y,
        (right * w / 100 - x).max(1),
        (bottom * h / 100 - y).max(1),
    )
}

fn title(text: &str) -> Option<&str> {
    let title = text.trim().strip_prefix('「')?.strip_suffix('」')?;
    (!title.is_empty() && japanese(title)).then_some(title)
}

fn fields(text: &str) -> Option<(String, Option<String>)> {
    let mut lines = text.lines().map(compact).filter(|line| !line.is_empty());
    let heading = lines.find_map(|line| title(&line).map(str::to_owned))?;
    let actor = lines.next().filter(|line| actor_name(line));
    Some((heading, actor))
}

fn at_button(image: &DynamicImage, command: Option<&Path>, warned: &mut bool) -> bool {
    supplemental_ocr(recognize(&crop(image, [34, 69, 66, 83]), command), warned)
        .lines()
        .any(|line| compact(line) == "はじめる")
}

fn enlarged(img: &DynamicImage) -> DynamicImage {
    img.resize_exact(img.width() * 2, img.height() * 2, FilterType::Lanczos3)
}

fn heading_region(image: &DynamicImage) -> DynamicImage {
    let region = crop(image, [46, 14, 98, 41]);
    let text = region
        .resize_exact(
            region.width() * 3,
            region.height() * 3,
            FilterType::CatmullRom,
        )
        .into_rgb8();
    // Keep a quiet border so OCR retains a short name on its own line.
    let mut padded = RgbImage::new(text.width() + 32, text.height() + 32);
    imageops::replace(&mut padded, &text, 16, 16);
    DynamicImage::ImageRgb8(padded)
}

fn date_region(image: &DynamicImage) -> DynamicImage {
    let gray = crop(image, [55, 67, 100, 80]).into_luma8();
    let low = gray.iter().min().copied().unwrap_or(0);
    let high = gray.iter().max().copied().unwrap_or(0);
    // Keep the bright date lettering where the rest of the scene competes
    // with the stamp, and leave a light margin around the dark letters.
    let cutoff = low + ((u16::from(high - low) * 155) / 255) as u8;
    let mut padded = GrayImage::from_pixel(gray.width() + 32, gray.height() + 32, Luma([255]));
    for (x, y, pixel) in gray.enumerate_pixels() {
        if pixel[0] >= cutoff {
            padded.put_pixel(x + 16, y + 16, Luma([0]));
        }
    }
    DynamicImage::ImageLuma8(padded)
}

fn card(
    image: &DynamicImage,
    command: Option<&Path>,
    warned: &mut bool,
) -> Option<(String, Option<String>)> {
    let region = crop(image, [50, 14, 92, 35]);
    let mut reading = fields(&supplemental_ocr(recognize(&region, command), warned));
    for refine in [
        |_: &DynamicImage, region: &DynamicImage| enlarged(region),
        |image: &DynamicImage, _: &DynamicImage| heading_region(image),
    ] {
        if reading.as_ref().is_some_and(|(_, actor)| actor.is_some()) {
            break;
        }
        if let Some((label, actor)) = fields(&supplemental_ocr(
            recognize(&refine(image, &region), command),
            warned,
        )) {
            match &mut reading {
                Some((expected, name)) if *expected == label => *name = actor,
                None => reading = Some((label, actor)),
                _ => {}
            }
        }
    }
    reading
}

fn nominations(events: &[Event]) -> Vec<(u64, u64)> {
    let mut seconds: Vec<_> = events
        .iter()
        .flat_map(|event| {
            timed_lines(event.seen, &event.ocr).filter_map(|(second, text)| {
                (second.abs_diff(event.seen) <= 1
                    && text.split_whitespace().any(|word| word == "はじめる"))
                .then_some(second)
            })
        })
        .collect();
    seconds.sort_unstable();
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for second in seconds {
        let first = second.saturating_sub(5);
        let end = second.saturating_add(CARD_LOOKBACK + FADE_LIMIT);
        if let Some((_, last)) = ranges
            .last_mut()
            .filter(|(_, last)| first <= last.saturating_add(1))
        {
            *last = end;
        } else {
            ranges.push((first, end));
        }
    }
    ranges
}

struct Entry {
    title: String,
    card_first: u64,
    fade: u64,
    intro_end: u64,
    event: Event,
}

struct Scene<'a> {
    frame: &'a Frame,
    date: Option<(String, &'a Frame)>,
}

fn scene_after_fade<'a>(
    frames: &'a BTreeMap<u64, Frame>,
    fade: u64,
    command: Option<&Path>,
    warned: &mut bool,
) -> Result<Option<Scene<'a>>> {
    let mut scene = None;
    let mut last_control: Option<&Frame> = None;
    let mut first_bright = None;
    let mut dated: Option<(String, &Frame)> = None;
    for (_, frame) in frames.range(fade..=fade.saturating_add(FADE_LIMIT)) {
        let image = image::load_from_memory(&frame.jpeg)?;
        let is_dark = dark(&image);
        if is_dark {
            if first_bright.is_some() {
                break;
            }
        } else if frame.second - *first_bright.get_or_insert(frame.second) > 4 {
            break;
        }
        // The chart lacks the in-play AUTO control. The control can become
        // visible while the scene is still dark, so check it on two seconds.
        if scene.is_none()
            && supplemental_ocr(
                recognize(&enlarged(&crop(&image, [85, 88, 100, 100])), command),
                warned,
            )
            .split(|c: char| !c.is_ascii_alphabetic())
            .any(|word| word.eq_ignore_ascii_case("AUTO"))
        {
            if let Some(previous) = last_control.filter(|p| frame.second - p.second <= 2) {
                scene = Some(previous);
            } else if !is_dark {
                scene = Some(frame);
            }
            last_control = Some(frame);
        }

        if dated.as_ref().is_some_and(|(day, _)| !day.ends_with('日')) {
            continue;
        }
        let day = match date(&supplemental_ocr(stamp(frame, command), warned)) {
            Some(day) if !day.ends_with('日') => Some(day),
            short => date(&supplemental_ocr(
                recognize(&date_region(&image), command),
                warned,
            ))
            .or(short),
        };
        if let Some(day) = day
            && dated
                .as_ref()
                .is_none_or(|(old, _)| day.starts_with(old) && day != *old)
        {
            dated = Some((day, frame));
        }
    }
    Ok(scene.map(|frame| Scene { frame, date: dated }))
}

fn played(
    frames: &BTreeMap<u64, Frame>,
    fade: u64,
    events: &[Event],
    a: &Analyzer<'_>,
    warned: &mut bool,
) -> Result<Option<Entry>> {
    let mut launch = None;
    let mut readings = Vec::new();
    // Read the confirmation at the cut. Earlier identical cards can clarify
    // a partially faded title without moving the start back to chart selection.
    for (_, frame) in frames.range(fade.saturating_sub(5)..fade).rev() {
        let image = image::load_from_memory(&frame.jpeg)?;
        if dark(&image) || !at_button(&image, a.ocr_command, warned) {
            if launch.is_some() || fade - frame.second > 2 {
                break;
            }
            continue;
        }
        launch.get_or_insert(frame);
        if let Some((title, name)) = card(&image, a.ocr_command, warned) {
            readings.push((frame, title, name));
        }
    }
    let (Some(launch), Some((card, title, _))) = (
        launch,
        readings.iter().max_by_key(|(frame, title, _)| {
            let repetitions = readings
                .iter()
                .filter(|(_, label, _)| label == title)
                .count();
            (repetitions, frame.second)
        }),
    ) else {
        return Ok(None);
    };
    let Some(Scene {
        frame: scene,
        date: dated,
    }) = scene_after_fade(frames, fade, a.ocr_command, warned)?
    else {
        return Ok(None);
    };
    let actor = readings
        .iter()
        .find_map(|(frame, label, name)| (label == title).then_some((*frame, name.as_deref()?)))
        .or_else(|| {
            events
                .iter()
                .filter_map(scenario_actor)
                .filter_map(|(t, other, name)| {
                    ((fade.saturating_sub(CARD_LOOKBACK)..fade).contains(&t)
                        && compact(other) == *title)
                        .then_some((t, name?))
                })
                .max_by_key(|(t, _)| *t)
                .and_then(|(t, name)| frames.get(&t).map(|frame| (frame, name)))
        });

    let mut heading = format!("「{title}」開始");
    let proof = save(a.dir, scene)?;
    let mut basis = format!(
        "{START_PROOF}。{}秒の題名（{}）と{}秒の本編（{}）で確認。",
        card.second,
        save(a.dir, card)?,
        scene.second,
        proof,
    );
    let mut ocr = format!(
        "{} 「{title}」 はじめる\n{} AUTO",
        card.second, scene.second
    );
    if let Some((frame, name)) = actor {
        heading = format!("{name} {heading}");
        basis.push_str(&format!(
            "{}秒の人物表示（{}）。",
            frame.second,
            save(a.dir, frame)?
        ));
        ocr.push_str(&format!("\n{} {name}", frame.second));
    }
    let mut intro_end = scene.second;
    if let Some((day, frame)) = dated {
        intro_end = intro_end.max(frame.second);
        heading = format!("{day} {heading}");
        basis.push_str(&format!(
            "{}秒の作中日時（{}）。",
            frame.second,
            save(a.dir, frame)?
        ));
        ocr.push_str(&format!("\n{} {day}", frame.second));
    }
    Ok(Some(Entry {
        card_first: readings
            .last()
            .map_or(launch.second, |(frame, _, _)| frame.second),
        fade,
        intro_end,
        event: Event {
            start: launch.second,
            seen: scene.second,
            heading,
            basis,
            start_image: Some(save(a.dir, launch)?),
            evidence_image: proof,
            screen_label: Some(title.clone()),
            ocr,
        },
        title: title.clone(),
    }))
}

impl Entry {
    fn supersedes(&self, event: &Event) -> bool {
        if confirmed(event) {
            return false;
        }
        let heading = compact(&event.heading);
        let near_card = (self.fade.saturating_sub(CARD_LOOKBACK)..self.fade).contains(&event.seen);
        let on_card = (self.card_first..self.fade).contains(&event.seen);
        let card_reading = timed_lines(event.seen, &event.ocr).any(|(t, text)| {
            (self.fade.saturating_sub(CARD_LOOKBACK)..self.fade).contains(&t)
                && t.abs_diff(event.seen) <= 1
                && compact(text).contains("はじめる")
        });
        if on_card
            || near_card
                && (card_reading
                    || heading.contains(&self.title)
                        && ["開始", "あらすじ", "追想", "選択", "確認"]
                            .iter()
                            .any(|word| heading.contains(word)))
        {
            return true;
        }
        if (self.fade.saturating_sub(75)..self.fade).contains(&event.seen)
            && heading.contains(&format!("「{}」", self.title))
            && heading.contains("解放")
        {
            return true;
        }
        // The introductory location can be part of the same cut. A visit
        // reached through a separate map selection or after play stays distinct.
        (self.fade..=self.intro_end).contains(&event.start)
            && !event.basis.contains("移動先の候補表示")
            && (crate::visit::confirmed(event)
                || ["に到着", "に移動", "物語が開始"]
                    .iter()
                    .any(|word| heading.ends_with(word)))
    }
}

pub(crate) fn confirmed(event: &Event) -> bool {
    event.basis.starts_with(START_PROOF)
        && event
            .screen_label
            .as_ref()
            .is_some_and(|title| event.heading.ends_with(&format!("「{title}」開始")))
}

pub(crate) fn archive_only(event: &Event) -> bool {
    event.basis.ends_with(ARCHIVE)
}

pub(crate) fn supplement(
    events: &mut Vec<Event>,
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<()> {
    if !a.use_ocr {
        return Ok(());
    }
    let mut entries = Vec::new();
    let mut warned = false;
    for (first, last) in nominations(events) {
        let frames = sample(video, (first..=last).collect())?;
        let mut previous: Option<(u64, bool)> = None;
        for (&second, frame) in &frames {
            let is_dark = dark(&image::load_from_memory(&frame.jpeg)?);
            if is_dark
                && previous.is_some_and(|(t, dark)| t + 1 == second && !dark)
                && let Some(entry) = played(&frames, second, events, a, &mut warned)?
            {
                entries.push(entry);
            }
            previous = Some((second, is_dark));
        }
    }
    for event in events.iter_mut() {
        if entries.iter().any(|entry| entry.supersedes(event)) && !archive_only(event) {
            event.basis.push_str(ARCHIVE);
        }
    }
    events.extend(entries.into_iter().map(|entry| entry.event));
    events.sort_by_key(|event| event.start);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(start: u64, seen: u64, heading: &str, ocr: &str) -> Event {
        Event {
            heading: heading.into(),
            ocr: ocr.into(),
            start,
            seen,
            basis: String::new(),
            start_image: None,
            evidence_image: format!("frames/{seen:08}.jpg"),
            screen_label: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_date_read_preserves_the_scene_proven_during_the_fade() -> Result<()> {
        use image::codecs::jpeg::JpegEncoder;
        use std::{fs, os::unix::fs::PermissionsExt};

        let dir = tempfile::tempdir()?;
        let command = dir.path().join("read-control");
        fs::write(
            &command,
            "#!/bin/sh\nwidth=$(ffprobe -v error -show_entries stream=width -of csv=p=0 -i pipe:0)\n[ \"$width\" = 30 ] || exit 1\nprintf 'AUTO\\n'\n",
        )?;
        fs::set_permissions(&command, fs::Permissions::from_mode(0o755))?;
        let mut jpeg = Vec::new();
        JpegEncoder::new(&mut jpeg).encode_image(&DynamicImage::new_rgb8(100, 100))?;
        let frames = [11, 12]
            .into_iter()
            .map(|second| {
                (
                    second,
                    Frame {
                        second,
                        jpeg: jpeg.clone(),
                    },
                )
            })
            .collect();
        let mut warned = false;
        let scene = scene_after_fade(&frames, 11, Some(&command), &mut warned)?
            .expect("the two source frames confirm the control");
        assert_eq!(scene.frame.second, 11);
        assert!(scene.date.is_none());
        assert!(warned);
        Ok(())
    }

    #[test]
    fn a_card_and_its_intro_do_not_hide_independent_visits_or_restarts() {
        let mut played = event(99, 102, "旅人 「霧」開始", "");
        played.basis = START_PROOF.into();
        played.screen_label = Some("霧".into());
        let entry = Entry {
            title: "霧".into(),
            card_first: 95,
            fade: 100,
            intro_end: 102,
            event: played,
        };
        for row in [
            event(40, 40, "「霧」が解放", "40 「霧」を解放"),
            event(91, 91, "「霧」を選択", ""),
            event(95, 96, "霧の中に光が見えた", ""),
            event(100, 104, "港に到着", ""),
        ] {
            assert!(entry.supersedes(&row), "{}", row.heading);
        }
        let mut map = event(102, 104, "港に到着", "");
        map.basis = "101秒の移動先の候補表示と照合。".into();
        assert!(!entry.supersedes(&entry.event));
        for row in [
            event(43, 43, "「霧の港」が解放", ""),
            event(98, 103, "港の人と話す", ""),
            event(158, 159, "「霧」で港に到着", ""),
            map,
        ] {
            assert!(!entry.supersedes(&row), "{}", row.heading);
        }
    }
}
