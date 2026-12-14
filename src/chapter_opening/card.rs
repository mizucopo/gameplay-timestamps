//! Recover numbered chapter title cards and date montages leading into them.
mod lettering;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use anyhow::{Context, Result};
use regex::Regex;

use super::{card_number, chapter_heading, normalized_number};
use crate::{
    analyze::{Analyzer, Event, save},
    evidence::timed_lines,
    media::{Frame, VideoSource},
    notice::recognize,
    ocr,
    speech::frames::sample,
};

const INTRO_SECONDS: u64 = 30;
static DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[0-9]{4}[-/.年](?:0?[1-9]|1[0-2])[-/.月](?:[12][0-9]|3[01]|0?[1-9])日?").unwrap()
});
static ENGLISH_CONTROL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^(
        (?:save|load)(?:\s+(?:game|data))?$ | (?:download|select|cancel|chapter\s+select)$ |
        slot(?:\s+[0-9]+)?$ |
        (?:please\s+)?(?:select|choose)\s+(?:(?:a|the|your)\s+)?(?:chapter|slot|file|save)\b |
        (?:do\s+you\s+want\s+to\s+|would\s+you\s+like\s+to\s+)?(?:load|save)\s+
            (?:this|the|a|your)\s+(?:save|data|file|game|slot)\b
    )",
    )
    .unwrap()
});

pub(crate) fn clue(text: &str) -> bool {
    text.lines().any(|line| {
        // OCR can join several panels into one line. Only the single-frame
        // reread below is allowed to interpret the words following a marker.
        super::CHAPTER.find_iter(line).any(|marker| {
            !line[..marker.start()].ends_with(char::is_alphanumeric)
                && super::title_follows(&line[marker.end()..])
        }) || (DATE.is_match(line)
            && line
                .chars()
                .all(|c| c.is_ascii_digit() || c.is_whitespace() || "-/.年月日".contains(c)))
    })
}

pub(crate) fn color_clue(image: &image::DynamicImage) -> bool {
    lettering::color_clue(image)
}

// Tesseract places spaces between Japanese characters. Preserve spaces in
// Western titles and express a Japanese title the way it is typeset.
fn printed(line: &str) -> String {
    if line.chars().any(|c| matches!(c, 'ぁ'..='ヿ' | '一'..='龯')) {
        line.split_whitespace().collect()
    } else {
        line.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

fn date(text: &str) -> Option<String> {
    let text: String = text.split_whitespace().collect();
    let text = text.trim_end_matches('/');
    DATE.find(text)
        .filter(|m| m.as_str() == text)
        .map(|m| m.as_str().to_owned())
}

pub(super) fn controls(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "セーブ",
        "ロード",
        "スロット",
        "決定",
        "選択",
        "目次",
        "つづきから",
        "続きから",
        "項目を選んで",
        "キャンセル",
    ]
    .iter()
    .any(|term| lower.contains(term))
        || lower.lines().any(|line| {
            let row = chapter_heading(line).map_or(line, |(_, suffix)| suffix);
            row.split(['|', '｜', '/', '／']).any(|part| {
                let label = part.trim_matches(|c: char| !c.is_alphanumeric());
                ENGLISH_CONTROL.is_match(label)
            })
        })
        || text.contains('。')
}

#[derive(Clone, PartialEq, Eq)]
struct Reading {
    number: String,
    marker: String,
    title: String,
}

fn reading(text: &str) -> Option<Reading> {
    if controls(text) {
        return None;
    }
    let mut lines = text.lines().map(str::trim).filter(|s| !s.is_empty());
    let first = lines.next()?;
    let (number, suffix) = chapter_heading(first)?;
    if !super::title_follows(suffix) {
        return None;
    }
    let marker = first.strip_suffix(suffix)?.trim().to_string();
    let suffix = suffix.trim();
    let title = if suffix.is_empty() {
        lines.next().unwrap_or("")
    } else {
        suffix
    };
    if lines.next().is_some()
        || chapter_heading(title).is_some()
        || date(title).is_some()
        || title.chars().count() > 60
        || (!title.is_empty() && !title.chars().any(char::is_alphabetic))
    {
        return None;
    }
    Some(Reading {
        number: normalized_number(number)?,
        marker,
        title: printed(title),
    })
}

#[derive(Default)]
struct Screen {
    date: Option<String>,
    card: Option<Reading>,
    // A menu or sentence interrupts any date sequence, even during a cut.
    interrupted: bool,
}

fn inspect(
    frame: &Frame,
    image: &image::DynamicImage,
    ocr_reader: crate::ocr::Reader<'_>,
) -> Result<Screen> {
    let full = ocr::read(&frame.jpeg, ocr_reader)?;
    if controls(&full) {
        return Ok(Screen {
            interrupted: true,
            ..Default::default()
        });
    }
    // Sparse OCR can read a header cleanly while returning background noise
    // for the large illustrated title. A header alone only nominates a
    // neighbour; the two full readings below still have to establish its name.
    let card = reading(&full).or_else(|| {
        let mut markers = full
            .lines()
            .filter_map(reading)
            .filter(|r| r.title.is_empty());
        let marker = markers.next()?;
        markers.next().is_none().then_some(marker)
    });
    let mut screen = Screen {
        date: date(&full),
        interrupted: card.is_none()
            && full.lines().any(|s| {
                !s.split_whitespace()
                    .next()
                    .is_some_and(|w| w.eq_ignore_ascii_case("chapter"))
                    && s.chars().filter(|c| c.is_alphabetic()).count() >= 9
            }),
        card,
    };
    if screen.date.is_some() || screen.card.as_ref().is_some_and(|r| !r.title.is_empty()) {
        return Ok(screen);
    }
    let Some(ink) = lettering::Ink::extract(image) else {
        return Ok(screen);
    };
    let Some(top) = ink.line(0) else {
        return Ok(screen);
    };
    let line = recognize(&top, ocr_reader)?;
    if ink.rows() == 1 {
        screen.date = date(&line);
        return Ok(screen);
    }
    let Some(marker) = reading(&line).filter(|r| r.title.is_empty()) else {
        return Ok(screen);
    };
    if screen
        .card
        .as_ref()
        .is_some_and(|r| r.number != marker.number)
    {
        return Ok(screen);
    }
    if let Some(lower) = ink.line(1)
        && let Some(card) = reading(&format!(
            "{}\n{}",
            marker.marker,
            recognize(&lower, ocr_reader)?
        ))
    {
        screen.card = Some(card);
    }
    Ok(screen)
}

fn read_seconds(
    video: VideoSource<'_>,
    seconds: &BTreeSet<u64>,
    ocr_reader: crate::ocr::Reader<'_>,
    screens: &mut BTreeMap<u64, Screen>,
) -> Result<bool> {
    let missing: Vec<_> = seconds
        .iter()
        .copied()
        .filter(|t| !screens.contains_key(t))
        .collect();
    for chunk in missing.chunks(48) {
        for (t, frame) in sample(video, chunk.to_vec())? {
            let image = image::load_from_memory(&frame.jpeg)?;
            match inspect(&frame, &image, ocr_reader) {
                Ok(screen) => {
                    screens.insert(t, screen);
                }
                Err(error) => {
                    eprintln!("章カードを再読できません ({error})");
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

// A date in a menu or an isolated date in an unrelated scene cannot move a
// chapter. Follow successive, distinct full-screen dates up to its title.
fn introduction(screens: &BTreeMap<u64, Screen>, first: u64) -> u64 {
    let mut edge = first;
    let mut dates = BTreeSet::new();
    for (&t, screen) in screens
        .range(first.saturating_sub(INTRO_SECONDS)..first)
        .rev()
    {
        // A date must lead straight into the card. The earlier photos in the
        // sequence can each spend several seconds fading to the next one.
        let gap = if dates.is_empty() { 4 } else { 8 };
        if edge - t > gap || screen.interrupted {
            break;
        }
        if let Some(date) = &screen.date {
            edge = t;
            dates.insert(date);
        }
    }
    if dates.len() >= 2 { edge } else { first }
}

struct Opening<'a> {
    first: u64,
    last: u64,
    seen: u64,
    card: &'a Reading,
}

fn openings(screens: &BTreeMap<u64, Screen>) -> Vec<Opening<'_>> {
    let mut result = Vec::new();
    let readings: Vec<_> = screens
        .iter()
        .filter_map(|(&t, s)| s.card.as_ref().map(|r| (t, r)))
        .collect();
    for run in readings.chunk_by(|(t, a), (u, b)| *u == t + 1 && a.number == b.number) {
        // A letter can still be fading in. Choose the first complete title
        // corroborated by a second source frame rather than its clipped form.
        let mut counts = BTreeMap::<&str, usize>::new();
        for (_, reading) in run.iter().filter(|(_, r)| !r.title.is_empty()) {
            *counts.entry(&reading.title).or_default() += 1;
        }
        let Some(count) = counts.values().max().filter(|&&v| v >= 2) else {
            continue;
        };
        let mut best = counts
            .keys()
            .copied()
            .filter(|title| counts[title] == *count);
        let Some(title) = best.next() else { continue };
        if best.next().is_none()
            && let Some(&(seen, card)) = run.iter().find(|(_, r)| r.title == title)
        {
            result.push(Opening {
                first: run[0].0,
                last: run[run.len() - 1].0,
                seen,
                card,
            });
        }
    }
    result
}

fn merge(events: &mut Vec<Event>, first: u64, last: u64, number: &str, new: Event) {
    events
        .retain(|e| !(first..=last).contains(&e.seen) || card_number(e).as_deref() != Some(number));
    events.push(new);
}

pub(super) fn supplement(
    events: &mut Vec<Event>,
    analyzer: &Analyzer<'_>,
    video: VideoSource<'_>,
    step: u32,
    candidates: &BTreeSet<u64>,
) -> Result<bool> {
    if !analyzer.use_ocr {
        return Ok(false);
    }
    let mut seeds = candidates.clone();
    seeds.extend(
        events
            .iter()
            .flat_map(|e| timed_lines(e.seen, &e.ocr).filter_map(|(t, s)| clue(s).then_some(t))),
    );
    if seeds.is_empty() {
        return Ok(true);
    }
    let mut screens = BTreeMap::new();
    if !read_seconds(video, &seeds, analyzer.ocr_reader, &mut screens)? {
        return Ok(false);
    }
    let mut follow = BTreeSet::new();
    let mut last_date = None;
    let radius = u64::from(step).clamp(2, INTRO_SECONDS);
    for (&t, screen) in &screens {
        if screen.card.is_some() {
            follow.extend(t.saturating_sub(radius)..=t.saturating_add(radius));
        }
        if let Some(date) = &screen.date {
            if last_date.is_some_and(|(second, prev)| t - second <= 5 && date != prev) {
                follow.extend(t..=t.saturating_add(INTRO_SECONDS));
            }
            last_date = Some((t, date));
        }
    }
    if !read_seconds(video, &follow, analyzer.ocr_reader, &mut screens)? {
        return Ok(false);
    }
    let before: BTreeSet<_> = openings(&screens)
        .into_iter()
        .flat_map(|o| o.first.saturating_sub(INTRO_SECONDS)..o.first)
        .collect();
    if !read_seconds(video, &before, analyzer.ocr_reader, &mut screens)? {
        return Ok(false);
    }
    for Opening {
        first,
        last,
        seen,
        card,
    } in openings(&screens)
    {
        let start = introduction(&screens, first);
        let frames = sample(video, vec![start, seen])?;
        let initial = frames.get(&start).context("章の導入の元画像がありません")?;
        let proof = frames.get(&seen).context("章カードの元画像がありません")?;
        let heading = format!("{} {}", card.marker, card.title);
        let basis = match &screens[&start].date {
            Some(date) => format!(
                "{start} 秒の日付「{date}」から続く導入。{seen} 秒の章カードに「{heading}」"
            ),
            None => format!("{seen} 秒の章カードに「{heading}」"),
        };
        let new = Event {
            start,
            seen,
            heading,
            basis,
            start_image: Some(save(analyzer.dir, initial)?),
            evidence_image: save(analyzer.dir, proof)?,
            ocr: format!("{seen} {}\n{seen} {}", card.marker, card.title),
            screen_label: None,
        };
        merge(events, first, last, &card.number, new);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_numbered_card_can_supply_its_title() {
        let r = reading("CHAPTER ０３\n霧 の 港").unwrap();
        assert_eq!((r.number.as_str(), r.title.as_str()), ("3", "霧の港"));
        assert_eq!(reading("第三章「The Last Harbour」").unwrap().number, "3");
        assert_eq!(
            reading("CHAPTER 3\nSave the Queen").unwrap().title,
            "Save the Queen"
        );
        assert_eq!(
            reading("CHAPTER 3\nWho Are You?").unwrap().title,
            "Who Are You?"
        );
        for other in [
            "CHAPTER3abc",
            "第2章へ",
            "第2章からは続きです",
            "彼は CHAPTER 3 に戻った",
            "目次\n第3章 霧の港",
            "CHAPTER 3 Select",
            "CHAPTER 3\nSelect a chapter",
            "CHAPTER 3\nSelect a chapter to play.",
            "CHAPTER 3\nLoad this save?",
            "CHAPTER 3\nSave game",
            "CHAPTER 1\nCHAPTER 2",
            "Download",
            "CHAPTER 3\nDownload",
            "CHAPTER 2\n霧の港\n選択",
            "CHAPTER 3\n2022/07/12",
        ] {
            assert!(reading(other).is_none(), "{other}");
        }
        assert!(clue("2026/08/03 2026/08/02"));
        assert!(!clue("2026/08/03 12:23:01"));
        let sheet = "CHAPTER 4 CHAPTER 4 CHAPTER 4\nThe Harbour The Harbour The Harbour";
        assert!(clue(sheet));
        assert!(reading(sheet).is_none());
    }

    #[test]
    fn only_a_continuous_series_of_different_date_cards_leads_into_a_chapter() {
        let day = |s: &str| Screen {
            date: date(s),
            ..Default::default()
        };
        let mut frames = BTreeMap::from([
            (3, day("2000/07/01")),
            (22, day("2001/03/10")),
            (24, day("2001/03/07")),
            (29, day("2001/03/05")),
        ]);
        assert_eq!(introduction(&frames, 31), 22);
        frames.insert(
            27,
            Screen {
                interrupted: true,
                ..Default::default()
            },
        );
        assert_eq!(introduction(&frames, 31), 31);
        frames.remove(&27);
        assert_eq!(introduction(&frames, 35), 35);
        for s in frames.values_mut() {
            *s = day("2001/03/05")
        }
        assert_eq!(introduction(&frames, 31), 31);
    }

    fn screen(s: &str) -> Screen {
        Screen {
            card: reading(s),
            ..Default::default()
        }
    }

    #[test]
    fn a_held_card_has_one_stable_title_and_a_later_return_is_separate() {
        let mut frames = BTreeMap::from([
            (10, screen("第3章")),
            (11, screen("第3章 冬")),
            (12, screen("第3章 冬の港")),
            (13, screen("第3章 冬の港")),
            (14, screen("第3章 冬の港")),
            (21, screen("CHAPTER 3 冬の港")),
            (22, screen("CHAPTER 3 冬の港")),
        ]);
        let found = openings(&frames);
        assert_eq!(
            found
                .iter()
                .map(|o| (o.first, o.seen, o.last))
                .collect::<Vec<_>>(),
            [(10, 12, 14), (21, 21, 22)]
        );
        frames.insert(11, screen("第3章 船"));
        frames.insert(12, screen("第3章 船"));
        assert_eq!(openings(&frames).len(), 1); // two incompatible titles tie
    }

    #[test]
    fn an_existing_observation_at_the_end_of_the_title_is_replaced_only_once() {
        let event = |seen: u64, heading: &str| Event {
            start: seen,
            seen,
            heading: heading.to_owned(),
            basis: String::new(),
            start_image: None,
            evidence_image: String::new(),
            ocr: format!("{seen} {heading}"),
            screen_label: None,
        };
        let mut events = vec![
            event(14, "第3章 冬の港"),
            event(18, "第三章"),
            event(18, "会話"),
            event(38, "第3章 冬の港"),
        ];
        merge(&mut events, 12, 18, "3", event(13, "CHAPTER 3 冬の港"));
        assert_eq!(
            events
                .iter()
                .map(|e| (e.seen, e.heading.as_str()))
                .collect::<Vec<_>>(),
            [(18, "会話"), (38, "第3章 冬の港"), (13, "CHAPTER 3 冬の港")]
        );
    }
}
