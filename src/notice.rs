//! Recover named quest notifications which can appear over an unrelated HUD
//! objective or conversation. A reading in two source seconds is required.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result};
use image::{
    DynamicImage, GenericImage, ImageFormat, RgbImage, codecs::jpeg::JpegEncoder,
    imageops::FilterType,
};
use sha2::{Digest, Sha256};

use crate::{
    analyze::{Analyzer, Event, Scan, japanese, save},
    media::{self, Frame, VideoSource},
    ocr, speech,
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Status {
    noun: &'static str,
    phase: &'static str,
}

const HEADERS: &[(&str, &str, &str)] = &[
    ("クエスト開始", "クエスト", "開始"),
    ("クエスト受注", "クエスト", "開始"),
    ("クエスト完了", "クエスト", "完了"),
    ("クエスト達成", "クエスト", "完了"),
    ("クエストクリア", "クエスト", "完了"),
    ("クエスト更新", "クエスト", "更新"),
    ("ミッション開始", "ミッション", "開始"),
    ("ミッション完了", "ミッション", "完了"),
    ("ミッション更新", "ミッション", "更新"),
    ("QUESTSTART", "クエスト", "開始"),
    ("QUESTACCEPTED", "クエスト", "開始"),
    ("QUESTCLEAR", "クエスト", "完了"),
    ("QUESTCOMPLETE", "クエスト", "完了"),
    ("QUESTUPDATED", "クエスト", "更新"),
    ("MISSIONSTART", "ミッション", "開始"),
    ("MISSIONCOMPLETE", "ミッション", "完了"),
];

fn compact(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_uppercase)
        .collect::<String>()
        .replace("クェスト", "クエスト")
}

fn status(text: &str) -> Option<Status> {
    let key = compact(text);
    HEADERS
        .iter()
        .find_map(|&(header, noun, phase)| (key == header).then_some(Status { noun, phase }))
}

/// A second status header may describe a real simultaneous quest change.
pub(crate) fn only_completion(screen: &str, title: &str) -> bool {
    let lines: Vec<_> = screen
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut headers = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| Some((i, status(line)?)));
    let Some((i, header)) = headers.next() else {
        return false;
    };
    header.phase == "完了" && lines.get(i + 1) == Some(&title) && headers.next().is_none()
}

/// Read the title and phase back from a named notification's sighting and
/// corroborating source second. A quest name in a persistent HUD is insufficient.
pub(crate) fn confirmed_notice(event: &Event) -> Option<(&str, &str)> {
    let (kind, quoted) = event.heading.split_once('「')?;
    let (title, phase) = quoted.rsplit_once('」')?;
    let mut header = false;
    let mut paired = false;
    let mut corroborated = false;
    for (second, text) in crate::evidence::timed_lines(event.seen, &event.ocr) {
        let text = text.trim();
        if text == title && !title.is_empty() {
            paired |= second == event.seen && header;
            corroborated |= second != event.seen
                && (event.start.saturating_sub(3)..=event.seen.saturating_add(3)).contains(&second);
        }
        header = second == event.seen
            && status(text).is_some_and(|s| (s.noun, s.phase) == (kind, phase));
    }
    (paired && corroborated).then_some((title, phase))
}

fn clue(text: &str) -> bool {
    let key = compact(text);
    HEADERS.iter().any(|(header, _, _)| key.contains(header)) || key.contains("クエスト追跡")
}

fn name(raw: &str) -> Option<String> {
    let text = raw.split_whitespace().collect::<String>();
    let text = text.trim_matches(['「', '」', '『', '』', '◆', '◇']);
    ((2..=36).contains(&text.chars().count())
        && japanese(text)
        && !matches!(
            text,
            "完了" | "開始" | "達成" | "追跡" | "更新" | "クエスト" | "ミッション" | "クリア"
        )
        && !text.ends_with(['・', '：', ':', '、'])
        && !text.contains(['。', '/', '／', '…'])
        && ![
            "クエスト追跡",
            "目標を表示",
            "目的地を設定",
            "冒険手帳を開く",
            "クエストを開く",
            "閉じる",
            "ボタン",
            "メニュー",
        ]
        .iter()
        .any(|ui| text.contains(ui))
        && status(text).is_none())
    .then(|| text.to_owned())
}

#[derive(Default)]
struct Reading {
    picture: [u8; 32],
    names: BTreeSet<String>,
    paired: BTreeMap<(Status, String), String>,
}

impl Reading {
    fn add(&mut self, text: &str, localized: bool) {
        let lines: Vec<_> = text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if localized {
            self.names.extend(lines.iter().filter_map(|s| name(s)));
        }
        for adjacent in lines.windows(2) {
            if let Some(phase) = status(adjacent[0])
                && let Some(title) = name(adjacent[1])
                // A full-screen OCR may place an unrelated HUD goal immediately
                // after the banner. The title itself must be in the central crop.
                && self.names.contains(&title)
            {
                self.paired
                    .entry((phase, title))
                    .or_insert_with(|| adjacent[0].to_string());
            }
        }
    }
}

fn crop(img: &DynamicImage, zoom: bool) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    // The full-size band preserves broad titles, the tighter enlargement
    // reads small subtitles and chapter numbers below the status line.
    let (x, y, width, height) = if zoom {
        (25, 11, 50, 18)
    } else {
        (22, 8, 56, 30)
    };
    let mut region = img.crop_imm(
        w * x / 100,
        h * y / 100,
        (w * width / 100).max(1),
        (h * height / 100).max(1),
    );
    if zoom {
        let target = region.width().saturating_mul(2).min(1500);
        region = region
            .resize_exact(
                target,
                (region.height() * target / region.width()).max(1),
                FilterType::Lanczos3,
            )
            .unsharpen(0.8, 3);
    }
    region
}

pub(crate) fn recognize(img: &DynamicImage, command: Option<&Path>) -> Result<String> {
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 92).encode_image(img)?;
    ocr::read(&bytes, command)
}

pub(crate) fn supplemental_ocr(result: Result<String>, warned: &mut bool) -> String {
    match result {
        Ok(text) => text,
        Err(error) => {
            if !*warned {
                *warned = true;
                eprintln!("一部の追加 OCR を読み取れません ({error})");
            }
            String::new()
        }
    }
}

// The sheet only nominates source seconds. Its text can never supply a name
// or a phase in an event; those must be read from individual source images.
pub(crate) fn read_group(
    group: &[(u64, DynamicImage)],
    columns: usize,
    command: Option<&Path>,
) -> Result<String> {
    if group.is_empty() {
        return Ok(String::new());
    }
    let w = group.iter().map(|(_, img)| img.width()).max().unwrap();
    let h = group.iter().map(|(_, img)| img.height()).max().unwrap();
    let cols = group.len().min(columns) as u32;
    let rows = (group.len() as u32).div_ceil(cols);
    let mut sheet = RgbImage::new(w * cols, h * rows);
    for (i, (_, region)) in group.iter().enumerate() {
        sheet.copy_from(&region.to_rgb8(), i as u32 % cols * w, i as u32 / cols * h)?;
    }
    recognize(&DynamicImage::ImageRgb8(sheet), command)
}

fn nominate_group(
    group: &[(u64, DynamicImage)],
    command: Option<&Path>,
    seeds: &mut BTreeSet<u64>,
) -> Result<()> {
    if clue(&read_group(group, 2, command)?) {
        seeds.extend(group.iter().map(|(sec, _)| *sec));
    }
    Ok(())
}

fn read(frame: &Frame, command: Option<&Path>) -> Result<Reading> {
    let img = image::load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg)?;
    let mut reading = Reading {
        picture: Sha256::digest(img.as_bytes()).into(),
        ..Default::default()
    };
    for zoom in [false, true] {
        reading.add(&recognize(&crop(&img, zoom), command)?, true);
    }
    if !reading.names.is_empty() {
        let full = ocr::read(&frame.jpeg, command)?;
        if full.lines().any(|s| {
            matches!(
                s.trim(),
                "クエスト一覧" | "ミッション一覧" | "クエスト履歴" | "完了一覧"
            )
        }) {
            return Ok(Reading::default());
        }
        reading.add(&full, false);
    }
    Ok(reading)
}

#[derive(PartialEq, Eq)]
struct Card {
    status: Status,
    title: String,
    header: String,
    first: u64,
    seen: u64,
    corroborated: u64,
}

// A clipped stage suffix is common while a notice fades in. A recognized
// numeric separator is required so "探検1" is never a prefix match for "探検12".
fn numbered_title(short: &str, full: &str) -> bool {
    full.strip_prefix(short)
        .and_then(|s| s.strip_prefix(['・', '：', ':', '、']))
        .is_some_and(|n| !n.is_empty() && n.chars().all(char::is_numeric))
}

fn cards(readings: &BTreeMap<u64, Reading>) -> Vec<Card> {
    let mut found: Vec<Card> = Vec::new();
    for (&seen, reading) in readings {
        for ((status, title), header) in &reading.paired {
            // A phase visible for a single second can separate two showings
            // even when it lacks the extra reading to become an event itself.
            let same_phase = |second: u64| {
                !readings
                    .range(seen.min(second)..=seen.max(second))
                    .any(|(_, other)| other.paired.keys().any(|(s, n)| n == title && s != status))
            };
            // Held VFR pictures can establish persistence. Prefer a distinct
            // picture when the name is eligible for verified spelling.
            let priority = |second: u64| {
                (
                    readings[&second].picture == reading.picture,
                    second.abs_diff(seen),
                )
            };
            let corroborated = readings
                .range(seen.saturating_sub(3)..=seen.saturating_add(3))
                .filter_map(|(&t, r)| {
                    (t != seen && r.names.contains(title) && same_phase(t)).then_some(t)
                })
                .min_by_key(|&t| priority(t));
            let Some(corroborated) = corroborated else {
                continue;
            };
            let card = Card {
                status: *status,
                title: title.clone(),
                header: header.clone(),
                first: seen,
                seen,
                corroborated,
            };
            if let Some(last) = found.iter_mut().rev().find(|c| c.title == *title)
                && last.status == *status
                && seen - last.seen <= 5
                && same_phase(last.seen)
            {
                // A long hold at the end of a card must not discard an
                // earlier, visually distinct witness from this same showing.
                last.corroborated = [corroborated, last.seen, last.corroborated]
                    .into_iter()
                    .filter(|&t| t != seen)
                    .min_by_key(|&t| priority(t))
                    .unwrap();
                last.seen = seen;
                last.header = header.clone();
            } else {
                found.push(card);
            }
        }
    }
    // A fading number can yield both the title and its visibly longer
    // numbered form in the same card. Prefer the independently corroborated
    // full reading; never combine two different numbers or two phases.
    let chosen: Vec<_> = found
        .iter()
        .map(|c| {
            !found.iter().any(|other| {
                c.status == other.status
                    && c.first <= other.seen.saturating_add(2)
                    && other.first <= c.seen.saturating_add(2)
                    && numbered_title(&c.title, &other.title)
            })
        })
        .collect();
    found
        .into_iter()
        .zip(chosen)
        .filter_map(|(c, keep)| keep.then_some(c))
        .collect()
}

fn seed_seconds(events: &[Event]) -> BTreeSet<u64> {
    let mut seconds = BTreeSet::new();
    for e in events {
        for line in e.ocr.lines().filter(|line| clue(line)) {
            // Several observations retain OCR from neighboring frames. Read its
            // source second rather than the timestamp of the unrelated heading.
            let second = line
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .filter(|t| (e.start.saturating_sub(3)..=e.seen.saturating_add(3)).contains(t))
                .unwrap_or(e.seen);
            seconds.insert(second);
        }
    }
    seconds
}

fn describes(heading: &str, card: &Card) -> bool {
    let phase: &[&str] = match card.status.phase {
        "完了" => &["完了", "達成", "クリア"],
        "開始" => &["開始", "受注", "引き受け"],
        _ => &["更新"],
    };
    let generic = |text: &str| {
        ["依頼", "クエスト", "任務", "ミッション"]
            .iter()
            .any(|noun| {
                text.strip_prefix(noun).is_some_and(|s| {
                    phase.contains(&s.trim_start().trim_start_matches(['の', 'を']).trim())
                })
            })
    };
    let before_title = |text: &str| {
        let text = text.trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, '：' | ':' | '・' | '！' | '!')
        });
        phase.contains(&text) || generic(text)
    };
    if let Some((prefix, quoted)) = heading.split_once(['「', '『'])
        && let Some((title, rest)) = quoted.split_once(['」', '』'])
    {
        return (title == card.title || numbered_title(title, &card.title))
            && (phase.iter().any(|word| rest.contains(word))
                || rest.trim().is_empty() && before_title(prefix));
    }
    if let Some((prefix, rest)) = heading.split_once(&card.title) {
        let rest = rest.trim_start();
        if rest.is_empty() {
            return before_title(prefix);
        }
        return (rest.starts_with(['を', 'が', 'の', 'は', 'に'])
            || phase.iter().any(|verb| rest.starts_with(verb)))
            && phase.iter().any(|verb| rest.contains(verb));
    }
    generic(heading)
}

fn merge(events: &mut Vec<Event>, mut notices: Vec<(Card, Event)>) {
    events.retain(|e| {
        // Associate each pre-existing row with its nearest matching card.
        // A new row can never consume another independently confirmed notice.
        let closest = notices
            .iter_mut()
            .filter(|(card, _)| {
                (card.first.saturating_sub(3)..=card.seen.saturating_add(3)).contains(&e.seen)
                    && describes(&e.heading, card)
            })
            .min_by_key(|(card, _)| e.seen.abs_diff(e.seen.clamp(card.first, card.seen)));
        let Some((_, replacement)) = closest else {
            return true;
        };
        if e.start <= replacement.start && e.start_image.is_some() {
            replacement.start = e.start;
            replacement.start_image = e.start_image.clone();
        }
        false
    });
    events.extend(notices.into_iter().map(|(_, e)| e));
}

pub fn supplement(
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
    step: u32,
    scan: &mut Scan,
    drops: &mut crate::item::Drops,
    visits: &mut crate::visit::Tracker,
    story: &mut crate::story::Tracker,
) -> Result<(crate::phase::Candidates, Option<u64>)> {
    let mut phases = crate::phase::Candidates::default();
    if !a.use_ocr {
        return Ok((phases, None));
    }
    let mut seeds = seed_seconds(&scan.events);
    let mut group = Vec::with_capacity(4);
    let mut previous = None;
    let mut last_sample = None;
    let sweep = media::scan(video, step, |frame| {
        last_sample = Some(frame.second);
        // Anchor the groups on the playback grid so nominations elsewhere
        // cannot change how later, unrelated frames are presented to OCR.
        let block = frame.second / (4 * u64::from(step));
        if previous.replace(block).is_some_and(|prev| prev != block) {
            nominate_group(&group, a.ocr_command, &mut seeds)?;
            group.clear();
        }
        let img = image::load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg)?;
        visits.observe(&frame, &img, a.ocr_command, a.dir);
        story.observe(frame.second, &img);
        phases.observe(frame.second, &img, a.ocr_command);
        if !scan.cursor_seconds.contains(&frame.second) {
            drops.observe(&frame, &img);
            if !seeds.contains(&frame.second) {
                group.push((frame.second, crop(&img, false)));
            }
        }
        Ok(())
    })
    .and_then(|()| nominate_group(&group, a.ocr_command, &mut seeds));
    visits.finish(a.ocr_command, a.dir);
    phases.flush(a.ocr_command);
    if let Err(error) = sweep {
        eprintln!("依頼通知の追加走査を続けられません ({error})");
        return Ok((phases, None));
    }
    let seconds: Vec<_> = seeds
        .iter()
        .flat_map(|t| t.saturating_sub(3)..=t.saturating_add(3))
        .filter(|t| !scan.cursor_seconds.contains(t))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    // Release the images in bounded batches. Their small timestamped readings
    // must remain together to confirm a pair straddling two decode batches.
    let mut readings = BTreeMap::new();
    for chunk in seconds.chunks(48) {
        for (second, frame) in speech::frames::sample(video, chunk.to_vec())? {
            match read(&frame, a.ocr_command) {
                Ok(reading) => {
                    readings.insert(second, reading);
                }
                Err(error) => {
                    eprintln!("依頼通知を再読できません ({error})");
                    return Ok((phases, None));
                }
            }
        }
    }
    let mut notices = Vec::new();
    for card in cards(&readings) {
        let frames = speech::frames::sample(video, vec![card.first, card.seen])?;
        let first = frames
            .get(&card.first)
            .context("依頼通知の最初の画面がありません")?;
        let proof = frames
            .get(&card.seen)
            .context("依頼通知の根拠画面がありません")?;
        let event = Event {
            start: card.first,
            seen: card.seen,
            heading: format!(
                "{}「{}」{}",
                card.status.noun, card.title, card.status.phase
            ),
            basis: format!(
                "{}秒の通知に「{}」「{}」を表示、{}秒にも同名を表示",
                card.seen, card.header, card.title, card.corroborated
            ),
            start_image: Some(save(a.dir, first)?),
            evidence_image: save(a.dir, proof)?,
            screen_label: (readings[&card.seen].picture != readings[&card.corroborated].picture)
                .then(|| card.title.clone()),
            ocr: format!(
                "{} {}\n{} {}\n{} {}",
                card.seen, card.header, card.seen, card.title, card.corroborated, card.title
            ),
        };
        notices.push((card, event));
    }
    merge(&mut scan.events, notices);
    scan.events.sort_by_key(|e| e.start);
    Ok((phases, last_sample))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(crop: &str, full: &str) -> Reading {
        let mut r = Reading::default();
        r.add(crop, true);
        r.add(full, false);
        r
    }

    fn event(start: u64, seen: u64, heading: &str) -> Event {
        Event {
            start,
            seen,
            heading: heading.into(),
            basis: String::new(),
            start_image: Some(format!("frames/{start:08}.jpg")),
            evidence_image: format!("frames/{seen:08}.jpg"),
            screen_label: None,
            ocr: String::new(),
        }
    }

    #[test]
    fn selected_phase_requires_the_header_and_title_together_at_the_proof_second() {
        let mut e = event(11, 19, "クエスト「完了の証・2」完了");
        e.ocr = "19 QUEST CLEAR\n完了の証・2\n11 完了の証・2".into();
        assert_eq!(confirmed_notice(&e), Some(("完了の証・2", "完了")));
        e.heading = "クエスト「完了の証・2」開始".into();
        assert!(confirmed_notice(&e).is_none());
        e.heading = "クエスト「完了の証・2」完了".into();
        e.ocr = "18 QUEST CLEAR\n19 完了の証・2\n20 完了の証・2".into();
        assert!(confirmed_notice(&e).is_none());
        e.ocr = "19 QUEST CLEAR\n19 完了の証・2\n19 完了の証・2".into();
        assert!(confirmed_notice(&e).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_silent_card_outside_an_unrelated_observation_is_recovered() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt, process::Command};

        let tmp = tempfile::tempdir()?;
        let video = tmp.path().join("game.mkv");
        let run = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=160x90:r=1:d=22",
                "-vf",
                "drawbox=x=44:y=15:w=50:h=8:color=blue:t=fill:enable='between(t,14,15)'",
                "-c:v",
                "ffv1",
            ])
            .arg(&video)
            .status()?;
        assert!(run.success());
        let adapter = tmp.path().join("read-color");
        fs::write(
            &adapter,
            r#"#!/usr/bin/env python3
import subprocess, sys
pixels = subprocess.check_output(['ffmpeg', '-v', 'error', '-i', 'pipe:0', '-vf', 'scale=48:30',
    '-frames:v', '1', '-pix_fmt', 'rgb24', '-f', 'rawvideo', 'pipe:1'], input=sys.stdin.buffer.read())
if any(b > 150 and b > r + 60 for r, g, b in zip(pixels[::3], pixels[1::3], pixels[2::3])):
    print('クエスト完了\n北の渡し')
"#,
        )?;
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o755))?;
        fs::create_dir(tmp.path().join("frames"))?;
        let model = crate::model::Model::connect("http://localhost", Some("unused".into()), None)?;
        let analyzer = Analyzer {
            game: "",
            edition: "",
            model: &model,
            dir: tmp.path(),
            use_ocr: true,
            ocr_command: Some(&adapter),
        };
        let mut scan = Scan {
            events: vec![event(0, 0, "動画開始"), event(5, 5, "石碑を発見")],
            cursor_seconds: BTreeSet::new(),
            complete: true,
        };
        let (_, coverage) = supplement(
            &analyzer,
            VideoSource::from_path(&video),
            1,
            &mut scan,
            &mut crate::item::Drops::default(),
            &mut crate::visit::Tracker::default(),
            &mut crate::story::Tracker::default(),
        )?;
        assert_eq!(coverage, Some(21));
        let card = scan.events.last().unwrap();
        assert_eq!(
            (card.start, card.seen, card.heading.as_str()),
            (14, 15, "クエスト「北の渡し」完了")
        );
        assert!(tmp.path().join(&card.evidence_image).is_file());
        // The held frame supports a heading, but it cannot independently
        // verify the spelling on a second source picture.
        assert!(card.screen_label.is_none());
        assert_eq!(scan.events[1].heading, "石碑を発見");

        // Complete sheets can nominate these seconds even if the OCR then
        // fails on an individual notice. Keep the ordinary candidates.
        fs::write(
            &adapter,
            r#"#!/usr/bin/env python3
from pathlib import Path
import subprocess, sys
width = subprocess.check_output(["ffprobe", "-v", "error", "-select_streams", "v:0",
    "-show_entries", "stream=width", "-of", "csv=p=0", "-i", "pipe:0"],
    input=sys.stdin.buffer.read())
if int(width) < 100:
    Path(__file__).with_suffix(".single").touch()
    sys.exit(1)
print("クエスト完了\n北の渡し")
"#,
        )?;
        scan.events.truncate(2);
        let (_, coverage) = supplement(
            &analyzer,
            VideoSource::from_path(&video),
            1,
            &mut scan,
            &mut crate::item::Drops::default(),
            &mut crate::visit::Tracker::default(),
            &mut crate::story::Tracker::default(),
        )?;
        assert!(adapter.with_extension("single").exists());
        assert_eq!(coverage, None);
        assert_eq!(scan.events.len(), 2);
        Ok(())
    }

    #[test]
    fn requires_a_title_by_the_status_and_another_source_second() {
        let reads = BTreeMap::from([
            (18, screen("北の灯台", "")),
            (
                19,
                screen("QUEST CLEAR\n北の灯台", "QUEST CLEAR\n西へ向かう"),
            ),
            (
                20,
                screen("クエスト開始\nクエスト追跡", "クエスト開始\n南の街道"),
            ),
            (21, screen("クエスト完了時の報酬\n南の街道", "")),
            (22, screen("クエスト完了\n孤島の謎・3", "")),
        ]);
        let found = cards(&reads);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (&*found[0].title, found[0].seen, found[0].corroborated),
            ("北の灯台", 19, 18)
        );
    }

    #[test]
    fn repeated_cards_keep_started_and_completed_phases_and_a_later_repeat() {
        let reads = BTreeMap::from([
            (100, screen("クエスト開始\n島の調査・2", "")),
            (101, screen("クエスト開始\n島の調査・2", "")),
            (104, screen("クェスト完了\n島の調査・2", "")),
            (105, screen("島の調査・2", "")),
            (200, screen("クエスト開始\n島の調査・2", "")),
            (201, screen("島の調査・2", "")),
        ]);
        let found = cards(&reads);
        assert_eq!(
            found
                .iter()
                .map(|c| (c.first, c.status.phase))
                .collect::<Vec<_>>(),
            [(100, "開始"), (104, "完了"), (200, "開始")]
        );
    }

    #[test]
    fn another_source_picture_is_preferred_even_before_a_long_hold() {
        let mut reads = BTreeMap::new();
        for second in 30..=37 {
            let mut r = screen("クエスト完了\n北の渡し", "");
            r.picture = if second == 30 { [1; 32] } else { [2; 32] };
            reads.insert(second, r);
        }
        let c = cards(&reads).pop().unwrap();
        assert_eq!((c.first, c.seen, c.corroborated), (30, 37, 30));
        assert_ne!(reads[&c.seen].picture, reads[&c.corroborated].picture);
    }

    #[test]
    fn a_single_observed_phase_separates_two_confirmed_starts() {
        let mut reads = BTreeMap::new();
        for (time, phase) in [
            (14, "開始"),
            (15, "開始"),
            (16, "完了"),
            (17, "開始"),
            (18, "開始"),
        ] {
            reads.insert(
                time,
                screen(&format!("クエスト{phase}\n霧の港を照らす"), ""),
            );
        }
        let found = cards(&reads);
        assert_eq!(
            found
                .iter()
                .map(|c| (c.first, c.seen, c.corroborated, c.status.phase))
                .collect::<Vec<_>>(),
            [(14, 15, 14, "開始"), (17, 18, 17, "開始")]
        );
    }

    #[test]
    fn phase_words_on_either_side_of_the_title_do_not_match_inside_it() {
        let title = "任務完了の証・2";
        let card = Card {
            status: status("クエスト完了").unwrap(),
            title: title.into(),
            header: "クエスト完了".into(),
            first: 16,
            seen: 17,
            corroborated: 16,
        };
        let mut events = vec![
            event(15, 16, "クエスト完了『任務完了の証・2』"),
            event(16, 16, "クエスト「任務完了の証・2」達成"),
            event(16, 17, "クエスト完了：任務完了の証・2"),
            event(16, 17, "任務完了の証・2をクリア"),
            event(16, 16, "クエスト開始「任務完了の証・2」"),
            event(16, 17, "クエスト完了 任務完了の証・20"),
            event(16, 17, "クエスト 任務完了の証・2"),
        ];
        merge(
            &mut events,
            vec![(card, event(16, 17, "クエスト「任務完了の証・2」完了"))],
        );
        assert_eq!(
            events
                .iter()
                .map(|e| (e.start, e.heading.as_str()))
                .collect::<Vec<_>>(),
            [
                (16, "クエスト開始「任務完了の証・2」"),
                (16, "クエスト完了 任務完了の証・20"),
                (16, "クエスト 任務完了の証・2"),
                (15, "クエスト「任務完了の証・2」完了")
            ]
        );
    }

    #[test]
    fn a_title_containing_the_phase_word_and_a_close_restart_keep_their_own_proofs() {
        let mut reads = BTreeMap::new();
        for (second, phase) in [
            (14, "開始"),
            (15, "開始"),
            (16, "完了"),
            (17, "完了"),
            (18, "開始"),
            (19, "開始"),
        ] {
            reads.insert(
                second,
                screen(&format!("クエスト{phase}\n任務完了の証"), ""),
            );
        }
        let mut events = vec![
            event(11, 14, "クエスト「任務完了の証」開始"),
            event(18, 19, "任務完了の証を受注"),
        ];
        let notices = cards(&reads)
            .into_iter()
            .map(|c| {
                assert!((c.first..=c.seen).contains(&c.corroborated));
                let e = event(
                    c.first,
                    c.seen,
                    &format!("クエスト「{}」{}", c.title, c.status.phase),
                );
                (c, e)
            })
            .collect();
        merge(&mut events, notices);
        assert_eq!(
            events
                .iter()
                .map(|e| (e.start, e.seen, e.heading.as_str()))
                .collect::<Vec<_>>(),
            [
                (11, 15, "クエスト「任務完了の証」開始"),
                (16, 17, "クエスト「任務完了の証」完了"),
                (18, 19, "クエスト「任務完了の証」開始"),
            ]
        );
    }

    #[test]
    fn the_numbered_card_replaces_its_clipped_or_generic_completion_only() {
        let reads = BTreeMap::from([
            (47, screen("クエスト完了\n島の調査", "")),
            (
                48,
                screen("島の調査\n島の調査・2", "QUEST CLEAR\n島の調査・2"),
            ),
            (49, screen("QUEST CLEAR\n島の調査・2", "")),
        ]);
        let found = cards(&reads);
        assert_eq!(found.len(), 1);
        let card = found.into_iter().next().unwrap();
        assert_eq!(card.title, "島の調査・2");
        assert_eq!(card.header, "QUEST CLEAR");
        let mut events = vec![
            event(25, 48, "クエスト「島の調査」完了"),
            event(48, 48, "依頼完了"),
            event(48, 49, "島の調査・2を達成"),
            event(46, 48, "クエスト「島の調査・1」完了"),
            event(47, 48, "クエスト「島の調査・2」開始"),
            event(47, 49, "島の調査・20を完了"),
            event(85, 87, "クエスト「島の調査」完了"),
        ];
        merge(
            &mut events,
            vec![(card, event(48, 49, "クエスト「島の調査・2」完了"))],
        );
        assert_eq!(events.len(), 5);
        assert_eq!((events[4].start, events[4].seen), (25, 49));
        assert_eq!(
            events[4].start_image.as_deref(),
            Some("frames/00000025.jpg")
        );
        assert_eq!(events[4].evidence_image, "frames/00000049.jpg");
        assert_eq!(events[2].heading, "島の調査・20を完了");
        assert_eq!(
            (events[0].start, events[1].start, events[3].start),
            (46, 47, 85)
        );
    }
}
