//! Separate dive tallies from the end of the fishing session and its rewards.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::LazyLock,
};

use anyhow::Result;
use image::{DynamicImage, ImageFormat, RgbImage, imageops::FilterType};
use regex::Regex;

use crate::{
    analyze::{Analyzer, Event, save},
    evidence::timed_lines,
    media::Frame,
    ocr,
    scene::Signal,
    speech::frames::sample,
};

const EXIT: &str = "漁を終える";
const RECORD: &str = "潜水中の獲得スコア";
const STATS: &[&str] = &["潜水力", "泳力", "捕獲力", "探索力"];

#[derive(Default)]
pub(super) struct Candidates {
    last_menu: Option<u64>,
    exits: BTreeSet<u64>,
    dives: BTreeSet<u64>,
}

fn pixel(image: &RgbImage, x: u32, y: u32) -> [u8; 3] {
    image
        .get_pixel(image.width() * x / 100, image.height() * y / 100)
        .0
}

fn deck_gauges(image: &RgbImage) -> bool {
    // The deck menu stacks three bright horizontal ability bars in this area.
    [75, 84, 93].into_iter().all(|y| {
        [80, 83, 86]
            .into_iter()
            .filter(|&x| {
                let [r, g, b] = pixel(image, x, y);
                match y {
                    75 => g >= 180 && g.saturating_sub(r.max(b)) >= 60,
                    84 => r >= 160 && r.saturating_sub(g.max(b)) >= 65,
                    _ => g >= 185 && b >= 140 && g.saturating_sub(r) >= 55,
                }
            })
            .count()
            >= 2
    })
}

impl Candidates {
    pub(super) fn observe(&mut self, second: u64, image: &RgbImage) {
        if deck_gauges(image) {
            self.last_menu = Some(second);
        } else if let Some(last) = self.last_menu {
            let elapsed = second.saturating_sub(last);
            if elapsed <= 90 && underwater(image) {
                self.dives.insert(second);
            }
            if elapsed <= 3 && dark_center(image) {
                self.exits.insert(last);
            }
        }
    }
}

fn dark_center(image: &RgbImage) -> bool {
    (10..90).step_by(10).all(|y| {
        (10..90)
            .step_by(10)
            .all(|x| pixel(image, x, y).into_iter().all(|shade| shade < 24))
    })
}

fn compact(text: &str) -> String {
    text.split_whitespace().collect()
}

fn stats(text: &str) -> usize {
    STATS.iter().filter(|word| text.contains(**word)).count()
}

fn fishing_rank(text: &str) -> bool {
    text.contains("海女ランク")
}

fn dive_tally(text: &str) -> bool {
    let score = text.contains("獲得スコア");
    text.contains("収穫なし") && score
        || text.contains("結果")
            && (text.contains("収穫なし")
                || (text.contains("合計数") && score)
                || fishing_rank(text))
}

fn sticker_receipt(text: &str) -> Option<String> {
    static STICKER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(なめどり[#＃][0-9０-９]+)[》〉」』>＞]?を発見いたしました").unwrap()
    });
    STICKER.captures(&compact(text)).map(|m| m[1].to_owned())
}

fn named_receipt(event: &Event) -> Option<String> {
    timed_lines(event.seen, &event.ocr)
        .filter(|(second, _)| *second == event.seen)
        .find_map(|(_, line)| sticker_receipt(line))
        .filter(|name| event.heading.contains(name))
}

pub(crate) fn archive_only(event: &Event) -> bool {
    if event.screen_label.is_some() {
        return false;
    }
    let heading = event.heading.trim_end_matches(['！', '!']);
    if heading == "新記録" {
        return event.basis.contains(RECORD);
    }
    let repeated_result = heading == "完漁" || heading == EXIT && event.basis.contains("「完漁」");
    let ability_upgrade = fishing_rank(heading) || event.basis.contains("「海女ランクアップ");
    if !repeated_result && !ability_upgrade {
        return false;
    }
    let proof: String = timed_lines(event.seen, &event.ocr)
        .filter(|(second, _)| second.abs_diff(event.seen) <= 2)
        .map(|(_, line)| compact(line))
        .collect();
    let result = proof.contains("結果") || proof.contains("完漁");
    if repeated_result {
        let boat_banner = event.basis.contains("「完漁」と表示") && event.basis.contains("船");
        if boat_banner {
            return true;
        }
        return (result || event.basis.contains("漁獲結果"))
            && (fishing_rank(&proof)
                || fishing_rank(&event.basis)
                || event.basis.contains("漁獲結果")
                || proof.contains("完漁"));
    }
    proof.contains("上げたい能力")
        || (proof.contains("潜る") && proof.contains("ハイスコア") && stats(&proof) >= 2)
        || result && (fishing_rank(&proof) || fishing_rank(&event.basis))
}

// The underwater view has a dark mask and a short cyan or red air gauge
// next to the fixed gray track. The record text alone is used in other games.
fn underwater(image: &RgbImage) -> bool {
    let dark_corners = [(4, 4), (96, 4), (4, 96), (96, 96)]
        .into_iter()
        .all(|(x, y)| pixel(image, x, y).into_iter().all(|shade| shade < 60));
    let [r, g, b] = pixel(image, 60, 91);
    let track = (85..=130).contains(&r) && g.abs_diff(r) <= 18 && b >= g && b - g <= 22;
    let fill = [38, 39, 40].into_iter().all(|x| {
        let [r, g, b] = pixel(image, x, 91);
        (g >= 150 && b.saturating_sub(g) >= 20 && g.saturating_sub(r) >= 75)
            || (r >= 175 && r.saturating_sub(g.max(b)) >= 90)
    });
    dark_corners && track && fill
}

fn menu_text(text: &str) -> bool {
    text.contains(EXIT)
        && text.contains("潜る")
        && (text.contains("ハイスコア") || fishing_rank(text) || stats(text) >= 2)
}

fn farewell_text(text: &str) -> bool {
    (text.contains("おつかれ") || text.contains("お疲れ"))
        && ["このくらい", "しとこか", "にしておこう"]
            .iter()
            .any(|word| text.contains(word))
}

fn read(frame: &Frame, a: &Analyzer<'_>) -> Result<String> {
    ocr::read(&frame.jpeg, a.ocr_command)
}

// The small, outlined text can be buried in a full-screen OCR reading.
// Isolate its brighter strokes and enlarge the region from the same JPEG.
fn read_text_region(
    frame: &Frame,
    a: &Analyzer<'_>,
    [x, y, width, height]: [u32; 4],
    scale: u32,
    contrast: u16,
) -> Result<String> {
    let image = image::load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg)?;
    let (w, h) = (image.width(), image.height());
    let region = image.crop_imm(
        w * x / 100,
        h * y / 100,
        (w * width / 100).max(1),
        (h * height / 100).max(1),
    );
    let mut gray = region
        .resize_exact(
            region.width() * scale,
            region.height() * scale,
            FilterType::Lanczos3,
        )
        .unsharpen(0.8, 3)
        .into_luma8();
    let min = gray.iter().min().copied().unwrap_or(0);
    let max = gray.iter().max().copied().unwrap_or(0);
    let threshold = u16::from(min) + u16::from(max - min) * contrast / 100;
    gray.iter_mut().for_each(|pixel| {
        *pixel = if u16::from(*pixel) > threshold {
            255
        } else {
            0
        }
    });
    super::recognize(&DynamicImage::ImageLuma8(gray), a.ocr_command)
}

fn append_reading(ocr: &mut String, second: u64, text: &str) {
    use std::fmt::Write as _;
    for line in text.lines() {
        if !ocr.is_empty() {
            ocr.push('\n');
        }
        let _ = write!(ocr, "{second} {line}");
    }
}

fn exit(second: u64, frames: &BTreeMap<u64, Frame>, a: &Analyzer<'_>) -> Result<Option<Event>> {
    let mut transition = None;
    for (&t, frame) in frames.range(second + 1..=second + 3) {
        if Signal::measure(frame, None)?.dark {
            transition = Some(t);
            break;
        }
    }
    let Some(dark) = transition else {
        return Ok(None);
    };
    let Some(menu) = frames.get(&second) else {
        return Ok(None);
    };
    let mut words = read(menu, a)?;
    if !compact(&words).contains(EXIT) {
        words.push('\n');
        words.push_str(&read_text_region(menu, a, [6, 89, 13, 5], 2, 50)?);
    }
    if !menu_text(&compact(&words)) {
        return Ok(None);
    }
    for frame in frames.range(dark + 1..=second + 10).map(|(_, f)| f) {
        let mut farewell = read(frame, a)?;
        let compact_farewell = compact(&farewell);
        if !farewell_text(&compact_farewell) && compact_farewell.contains("おつかれ") {
            farewell.push('\n');
            farewell.push_str(&read_text_region(frame, a, [27, 76, 49, 17], 2, 66)?);
        }
        if farewell_text(&compact(&farewell)) {
            let mut ocr = String::new();
            append_reading(&mut ocr, second, &words);
            append_reading(&mut ocr, frame.second, &farewell);
            return Ok(Some(Event {
                start: second,
                seen: frame.second,
                heading: EXIT.to_owned(),
                basis:
                    "船上のメニューで「漁を終える」を選択し、暗転後に漁を切り上げる会話が始まる。"
                        .to_owned(),
                start_image: Some(save(a.dir, menu)?),
                evidence_image: save(a.dir, frame)?,
                screen_label: Some(EXIT.to_owned()),
                ocr,
            }));
        }
    }
    Ok(None)
}

fn pickup_text(text: &str) -> bool {
    text.contains("手に入れた") || text.contains("手にいれた")
}

fn sticker_text(text: &str) -> bool {
    text.contains("なめどり") && text.contains("シール")
}

fn pickup_dialogue(readings: &BTreeMap<u64, String>, result: u64) -> Option<[u64; 3]> {
    let (&cue, _) = readings
        .range(result + 1..=result + 4)
        .find(|(_, text)| pickup_text(&compact(text)))?;
    let (&named, _) = readings
        .range(cue..)
        .find(|(_, text)| sticker_text(&compact(text)))?;
    let (&start, _) = readings
        .range(result + 1..=cue)
        .find(|(_, text)| crate::analyze::japanese(text))?;
    Some([start, cue, named])
}

fn sticker(event: &mut Event, a: &Analyzer<'_>, video: &Path) -> Result<()> {
    let frames = sample(
        video,
        (event.seen.saturating_sub(30)..=event.seen + 1).collect(),
    )?;
    let mut notice = None;
    let name = if let Some(name) = named_receipt(event) {
        name
    } else {
        for (&second, frame) in frames.range(event.seen..) {
            let words = read_text_region(frame, a, [32, 63, 37, 9], 3, 55)?;
            if let Some(name) = sticker_receipt(&words).filter(|name| event.heading.contains(name))
            {
                notice = Some((name, second, words));
                break;
            }
        }
        let Some((name, _, _)) = &notice else {
            return Ok(());
        };
        name.clone()
    };
    let mut readings = BTreeMap::new();
    // Only a real dive result immediately followed by acquisition dialogue
    // can bring the notice back to the scene where the item was received.
    let mut result = None;
    for (&t, frame) in frames.range(..event.seen).rev() {
        let text = read(frame, a)?;
        let tally = dive_tally(&compact(&text));
        readings.insert(t, text);
        if tally {
            result = Some(t);
            break;
        }
    }
    let Some(result) = result else { return Ok(()) };
    if pickup_dialogue(&readings, result).is_none() {
        for (&second, text) in readings.range_mut(result + 1..=result + 15) {
            let words = read_text_region(&frames[&second], a, [20, 76, 59, 15], 2, 66)?;
            text.push('\n');
            text.push_str(&words);
        }
    }
    let Some([start, cue, named]) = pickup_dialogue(&readings, result) else {
        return Ok(());
    };
    event.start = start;
    event.start_image = Some(save(a.dir, &frames[&start])?);
    event.heading = format!("「{name}」を入手");
    event.screen_label = Some(name);
    event.basis = format!(
        "漁の結果表示の直後に船上でシールを手に入れたと話し、後続の発見通知が番号を示す。 {}",
        event.basis
    );
    let mut proof = String::new();
    for second in [result, start, cue, named]
        .into_iter()
        .collect::<BTreeSet<_>>()
    {
        append_reading(&mut proof, second, &readings[&second]);
    }
    for (second, line) in timed_lines(event.seen, &event.ocr) {
        append_reading(&mut proof, second, line);
    }
    if let Some((_, second, words)) = notice {
        append_reading(&mut proof, second, &words);
    }
    event.ocr = proof;
    Ok(())
}

pub(super) fn supplement(
    events: &mut Vec<Event>,
    a: &Analyzer<'_>,
    video: &Path,
    candidates: &Candidates,
) -> Result<()> {
    if !a.use_ocr {
        return Ok(());
    }
    let mut changed = false;
    for &second in &candidates.exits {
        let frames = sample(video, (second..=second + 10).collect())?;
        if let Some(ending) = exit(second, &frames, a)? {
            events.retain(|old| {
                old.heading != EXIT || !(ending.start..=ending.seen).contains(&old.seen)
            });
            events.push(ending);
            changed = true;
        }
    }
    for event in events.iter_mut() {
        if event.heading.trim_end_matches(['！', '!']) == "新記録"
            && candidates.dives.contains(&event.seen)
            && [event.ocr.as_str(), event.basis.as_str()]
                .iter()
                .any(|text| compact(text).to_ascii_lowercase().contains("newrecord"))
            && !event.basis.contains(RECORD)
        {
            event.basis.push_str(&format!(" {RECORD}表示。"));
        }
        if event.start_image.is_some()
            && event.start == event.seen
            && event.heading.contains("なめどり")
            && event.heading.contains(['#', '＃'])
        {
            sticker(event, a, video)?;
            changed |= event.start != event.seen;
        }
    }
    if changed {
        events.sort_by_key(|event| (event.start, event.seen));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    fn event(heading: &str, basis: &str, ocr: &str) -> Event {
        Event {
            start: 50,
            seen: 50,
            heading: heading.to_owned(),
            basis: basis.to_owned(),
            start_image: Some("frames/start.jpg".to_owned()),
            evidence_image: "frames/notice.jpg".to_owned(),
            screen_label: None,
            ocr: ocr.to_owned(),
        }
    }

    #[test]
    fn routine_dive_results_do_not_hide_an_independently_named_milestone() {
        let tally = event("完漁", "海女ランク9に更新", "50 完漁\n51 結果");
        let rank = event("海女ランクアップ", "", "50 ハイスコア 潜る 捕獲力 探索力");
        let mut record = event("新記録", "", "50 New Record!");
        let exit = event(
            EXIT,
            "船上のメニューで選ぶ",
            "50 ハイスコア 漁を終える 潜る",
        );
        assert!(archive_only(&tally));
        assert!(archive_only(&rank));
        assert!(!archive_only(&record));
        record.basis = RECORD.to_owned();
        assert!(archive_only(&record));
        assert!(!archive_only(&exit));
        assert!(!archive_only(&event(
            "「モグラのウキ」を入手",
            "獲得",
            "モグラのウキ"
        )));
    }

    #[test]
    fn deck_gauges_need_a_nearby_fade_to_nominate_an_exit() {
        let mut menu = RgbImage::from_pixel(100, 100, Rgb([100, 100, 100]));
        for x in [80, 83, 86] {
            for (y, color) in [
                (75, [110, 255, 95]),
                (84, [235, 90, 65]),
                (93, [65, 255, 210]),
            ] {
                menu.put_pixel(x, y, Rgb(color));
            }
        }
        let deck = RgbImage::from_pixel(100, 100, Rgb([100, 100, 100]));
        let dark = RgbImage::from_pixel(100, 100, Rgb([0, 0, 0]));
        let mut candidates = Candidates::default();
        for (second, picture) in [
            (24, &menu),
            (25, &deck),
            (28, &dark),
            (30, &menu),
            (31, &deck),
            (32, &dark),
        ] {
            candidates.observe(second, picture);
        }
        assert_eq!(candidates.exits, BTreeSet::from([30]));
        assert!(!menu_text("ハイスコア 潜る 捕獲力 探索力"));
        assert!(menu_text("ハイスコア 潜る 漁を終える"));
        assert!(!farewell_text("潜る準備はええか"));
    }

    #[test]
    fn only_dialogue_linked_to_a_numbered_sticker_moves_the_receipt() {
        let mut readings = BTreeMap::from([
            (11, "アザミ".to_owned()),
            (13, "変わったモン手にいれたようやな".to_owned()),
            (18, "まさかあの《なめどり》シールが".to_owned()),
        ]);
        assert_eq!(pickup_dialogue(&readings, 10), Some([11, 13, 18]));
        assert_eq!(pickup_dialogue(&readings, 14), None);
        readings.remove(&18);
        assert_eq!(pickup_dialogue(&readings, 10), None);

        let mut receipt = event(
            "「なめどり#12」の発見と資料更新",
            "",
            "49 なめどり シール\n50 《なめどり#12〉を発見いたしました！ 更新ページを開く",
        );
        assert_eq!(named_receipt(&receipt).as_deref(), Some("なめどり#12"));
        receipt.ocr = receipt.ocr.replace("#12", "#18");
        assert_eq!(named_receipt(&receipt), None);
    }
}
