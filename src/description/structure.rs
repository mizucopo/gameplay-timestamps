//! Prefer chapter and phase cards when they describe the recording as a whole.
use crate::{analyze::Event, chapter_opening, item, map, phase};

#[derive(PartialEq, Eq)]
pub(super) enum Boundary<'a> {
    Phase(&'a str),
    Chapter(String),
}

pub(super) fn boundary(event: &Event) -> Option<Boundary<'_>> {
    if phase::confirmed_label(event).is_some() {
        Some(Boundary::Phase(&event.heading))
    } else {
        chapter_opening::card_number(event).map(Boundary::Chapter)
    }
}

// Independently verified names from arrival cards, enemy gauges, item
// receipts, fishing endings and quest offers can still be landmarks.
fn named_progress(event: &Event) -> bool {
    let Some(name) = event.screen_label.as_deref().filter(|s| !s.is_empty()) else {
        return false;
    };
    crate::visit::confirmed(event)
        || crate::scenario::confirmed(event)
        || crate::story::confirmed(event)
        || item::confirmed_fishing_ending(event)
        || map::movement_destination(&event.heading) == Some(name)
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
        .position(|e| chapter_opening::loaded_play(e) && e.start <= first);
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
