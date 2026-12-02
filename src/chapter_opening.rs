//! Verify chapter openings and carry the chapter shown on screen into phase headings.
mod card;
mod load;

use std::{collections::BTreeSet, sync::LazyLock};

use anyhow::Result;
use regex::Regex;

use crate::media::VideoSource;
use crate::{
    analyze::{Analyzer, Event},
    dictionary::Dictionary,
    editor,
    evidence::timed_lines,
    phase,
};

pub(crate) use card::{clue, color_clue};

static CHAPTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:chapter\s*([0-9０-９]+)|第\s*([0-9０-９〇零一二三四五六七八九十百]+)\s*章)")
        .unwrap()
});

pub(crate) fn chapter_heading(text: &str) -> Option<(&str, &str)> {
    let text = text.trim();
    let parts = CHAPTER.captures(text)?;
    let marker = parts.get(0)?;
    (marker.start() == 0).then_some((
        parts.get(1).or_else(|| parts.get(2))?.as_str(),
        &text[marker.end()..],
    ))
}

fn title(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || "「」『』：:".contains(c))
}

fn title_follows(marker_suffix: &str) -> bool {
    marker_suffix.is_empty()
        || marker_suffix.starts_with(|c: char| c.is_whitespace() || "「『：:".contains(c))
}

fn digit(c: char) -> Option<u8> {
    match c {
        '0'..='9' => Some(c as u8 - b'0'),
        '０'..='９' => Some((c as u32 - '０' as u32) as u8),
        '零' => Some(0),
        _ => "〇一二三四五六七八九"
            .chars()
            .position(|d| d == c)
            .map(|i| i as u8),
    }
}

// Preserve the printed heading. Use a decimal identity to compare the number
// on a chapter card, whether written as 20, ０２０, 二〇 or 二十.
pub(crate) fn normalized_number(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    if !text.contains(['十', '百']) {
        let digits: String = text
            .chars()
            .map(|c| digit(c).map(|n| char::from(b'0' + n)))
            .collect::<Option<_>>()?;
        let significant = digits.trim_start_matches('0');
        return Some(
            if significant.is_empty() {
                "0"
            } else {
                significant
            }
            .to_owned(),
        );
    }
    let mut value = 0_u16;
    let mut previous_unit = 1000;
    let mut coefficient = None;
    for c in text.chars() {
        if let Some(n) = digit(c) {
            if coefficient.replace(n).is_some_and(|old| old != 0) {
                return None;
            }
            continue;
        }
        let unit = match c {
            '百' => 100,
            '十' => 10,
            _ => return None,
        };
        if unit >= previous_unit || coefficient == Some(0) {
            return None;
        }
        value += u16::from(coefficient.take().unwrap_or(1)) * unit;
        previous_unit = unit;
    }
    Some((value + u16::from(coefficient.unwrap_or(0))).to_string())
}

// Admit an existing chapter observation only when the proof frame itself is a
// title card for that chapter. A number mentioned in dialogue or a chapter
// selector cannot establish that play has entered it.
pub(crate) fn card_number(event: &Event) -> Option<String> {
    let (number, claim) = chapter_heading(&event.heading)?;
    let lines: Vec<_> = timed_lines(event.seen, &event.ocr)
        .filter_map(|(t, text)| (t == event.seen).then_some(text.trim()))
        .collect();
    if lines.iter().any(|line| card::controls(line)) {
        return None;
    }
    let proof = lines.join(" ");
    let (shown, after) = chapter_heading(&proof)?;
    let number = normalized_number(number)?;
    if normalized_number(shown)? != number || !title_follows(after) || CHAPTER.is_match(after) {
        return None;
    }
    let claim = title(claim);
    let shown_title = title(after);
    ((matches!(shown_title, "" | "開始") && matches!(claim, "" | "開始" | "の開始" | "が始まる"))
        || shown_title == claim
        || claim
            .strip_suffix("開始")
            .is_some_and(|prefix| title(prefix) == shown_title))
    .then_some(number)
}

pub(crate) fn loaded_play(event: &Event) -> bool {
    // The visual scan records the menu second before the fade and the return
    // to play. A "resume" choice or a guess from the heading lacks this proof.
    let Some((second, basis)) = event.basis.split_once(' ') else {
        return false;
    };
    let Ok(menu) = second.parse::<u64>() else {
        return false;
    };
    editor::resumes_play(event)
        && event.start_image.is_some()
        && (menu < event.start
            || (menu == event.start && chapter_heading(&event.heading).is_some()))
        && basis.contains("ロード")
        && basis.contains("操作画面に復帰")
}

pub(crate) fn supplement(
    events: &mut Vec<Event>,
    analyzer: &Analyzer<'_>,
    video: VideoSource<'_>,
    step: u32,
    candidates: &BTreeSet<u64>,
    dictionary: &Dictionary,
) -> Result<bool> {
    if !analyzer.use_ocr {
        return Ok(false);
    }
    let complete = card::supplement(events, analyzer, video, step, candidates)?;
    let loads = load::refine(events, analyzer, video)?;
    qualify_phases(events, &loads, dictionary);
    Ok(complete)
}

pub(crate) fn qualify_phases(
    events: &mut [Event],
    loads: &[(u64, String)],
    dictionary: &Dictionary,
) {
    // The two supplemental scans can append a phase before its chapter card.
    // At an equal playback second, establish the chapter before naming phases.
    events.sort_by_cached_key(|e| (e.start, !(loaded_play(e) || card_number(e).is_some())));
    let mut chapter = None;
    for event in events {
        if loaded_play(event) {
            // Loading another save can take play back to any chapter. Drop
            // the previous number even when this save doesn't show one.
            chapter = None;
            let Some(number) = chapter_heading(&event.heading)
                .and_then(|(shown, _)| normalized_number(shown))
                .filter(|n| {
                    loads
                        .iter()
                        .any(|(t, saved)| *t == event.start && saved == n)
                })
            else {
                continue;
            };
            if let Some((name, source)) = dictionary.chapter_title(&number) {
                event.heading = format!("第{number}章「{name}」プレイ再開");
                event.basis.push_str(&format!("。章名の出典 {source}"));
            }
            chapter = Some((number, event.seen));
        } else if let Some(label) = phase::confirmed_label(event) {
            if let Some((number, proof)) = &chapter
                && event.start >= *proof
            {
                event.heading = format!("第{number}章 {label}");
                event
                    .basis
                    .push_str(&format!("。章番号は{proof}秒の画面で確認"));
            } else {
                event.heading = label.to_owned();
            }
        } else if let Some(number) = card_number(event) {
            chapter = Some((number, event.seen));
        }
    }
}
