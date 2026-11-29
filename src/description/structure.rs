//! Prefer chapter and phase cards when they describe the recording as a whole.
use std::sync::LazyLock;

use regex::Regex;

use crate::{analyze::Event, editor, evidence::timed_lines, map, phase};

static CHAPTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:chapter\s*([0-9０-９]+)|第\s*([0-9０-９〇零一二三四五六七八九十百]+)\s*章)")
        .unwrap()
});

fn chapter_heading(text: &str) -> Option<(&str, &str)> {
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
fn normalized_number(text: &str) -> Option<String> {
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
fn chapter_number(event: &Event) -> Option<String> {
    let (number, claim) = chapter_heading(&event.heading)?;
    let proof = timed_lines(event.seen, &event.ocr)
        .filter_map(|(t, text)| (t == event.seen).then_some(text.trim()))
        .collect::<Vec<_>>()
        .join(" ");
    let (shown, after) = chapter_heading(&proof)?;
    let number = normalized_number(number)?;
    if normalized_number(shown)? != number
        || (!after.is_empty()
            && !after.starts_with(|c: char| c.is_whitespace() || "「『：:".contains(c)))
        || CHAPTER.is_match(after)
        || proof.contains(['。', '？', '?'])
        || ["選択", "目次", "セーブ", "ロード", "決定", "つづきから"]
            .iter()
            .any(|word| proof.contains(word))
    {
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

#[derive(PartialEq, Eq)]
pub(super) enum Boundary<'a> {
    Phase(&'a str),
    Chapter(String),
}

pub(super) fn boundary(event: &Event) -> Option<Boundary<'_>> {
    if phase::confirmed(event) {
        event.screen_label.as_deref().map(Boundary::Phase)
    } else {
        chapter_number(event).map(Boundary::Chapter)
    }
}

fn loaded_play(event: &Event) -> bool {
    // The visual scan records the menu second before the fade and the return
    // to play. A "resume" choice or a guess from the heading lacks this proof.
    editor::resumes_play(event)
        && event.start_image.is_some()
        && event.basis.split_once(' ').is_some_and(|(second, basis)| {
            second.parse::<u64>().is_ok_and(|menu| menu < event.start)
                && basis.contains("ロード")
                && basis.contains("操作画面に復帰")
        })
}

// Independently verified names from arrival cards, enemy gauges, item
// receipts and quest offers can still be landmarks in a mixed recording.
fn named_progress(event: &Event) -> bool {
    let Some(name) = event.screen_label.as_deref().filter(|s| !s.is_empty()) else {
        return false;
    };
    map::movement_destination(&event.heading) == Some(name)
        || event.heading.strip_suffix("戦開始") == Some(name)
        || event
            .heading
            .strip_prefix('「')
            .and_then(|s| s.strip_suffix("」を入手"))
            == Some(name)
        || event
            .heading
            .strip_prefix("クエスト「")
            .and_then(|s| s.split_once("」受注"))
            .is_some_and(|(quest, _)| quest == name)
}

/// A short minigame can have several real phases of its own. Switch the
/// whole description to milestones only when distinct cards span at least
/// half the scanned video, including portions with no event observations.
pub(super) fn milestones(events: &[Event], last_sample: u64) -> Option<Vec<bool>> {
    let mut last_chapter = None;
    let cards: Vec<_> = events
        .iter()
        .map(|e| {
            let card = boundary(e)?;
            if let Boundary::Chapter(number) = &card
                && last_chapter
                    .replace((number.clone(), e.seen))
                    .is_some_and(|(old, t)| old == *number && e.seen.abs_diff(t) <= 1)
            {
                return None;
            }
            Some(card)
        })
        .collect();
    let mut names = cards.iter().flatten();
    let first_name = names.next()?;
    if names.all(|name| name == first_name) {
        return None;
    }
    let proofs = events
        .iter()
        .zip(&cards)
        .filter_map(|(e, card)| card.as_ref().map(|_| e.seen));
    let first = proofs.clone().min()?;
    let span = proofs.max()? - first;
    if span == 0 || last_sample == 0 || span < last_sample.div_ceil(2) {
        return None;
    }
    let resume = events
        .iter()
        .position(|e| loaded_play(e) && e.start <= first);
    Some(
        events
            .iter()
            .zip(cards)
            .zip(super::quest_chapter_proofs(events))
            .enumerate()
            .map(|(i, ((e, card), quest))| {
                card.is_some()
                    || super::generic_opening(e)
                    || Some(i) == resume
                    || quest.is_some()
                    || named_progress(e)
                    || super::witnessed_information(e)
            })
            .collect(),
    )
}
