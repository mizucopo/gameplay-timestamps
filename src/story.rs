//! Keep independently witnessed starts and stops of narrative sequences.
mod early;
mod late;

use anyhow::Result;
use image::DynamicImage;

use crate::{
    analyze::{Analyzer, Event, save},
    media::{Frame, VideoSource},
};

const PROOF: &str = "物語の切り替わりを確認。";
const ARCHIVE: &str = "切り替わりとは別の画面として全件一覧に記録。";

#[derive(Clone, Copy)]
struct Fade {
    start: u64,
    field: u64,
}

#[derive(Default)]
pub(crate) struct Tracker {
    previous: Option<(u64, bool)>,
    dark_since: Option<u64>,
    fades: Vec<Fade>,
}

impl Tracker {
    pub(crate) fn observe(&mut self, second: u64, image: &DynamicImage) {
        let dark = crate::visit::dark(image);
        match self.previous.replace((second, dark)) {
            Some((last, false)) if dark && last + 1 == second => {
                self.dark_since = Some(second);
            }
            Some((last, true)) if last + 1 == second => {
                if !dark
                    && let Some(start) = self.dark_since.take()
                    && second - start <= 12
                {
                    self.fades.push(Fade {
                        start,
                        field: second,
                    });
                }
            }
            _ => self.dark_since = None,
        }
    }
}

fn milestone(
    a: &Analyzer<'_>,
    start: &Frame,
    seen: &Frame,
    heading: String,
    detail: String,
    ocr: String,
) -> Result<Event> {
    Ok(Event {
        start: start.second,
        seen: seen.second,
        basis: format!("{PROOF}{detail}"),
        start_image: Some(save(a.dir, start)?),
        evidence_image: save(a.dir, seen)?,
        screen_label: Some(heading.clone()),
        heading,
        ocr,
    })
}

pub(crate) fn confirmed(event: &Event) -> bool {
    event.basis.starts_with(PROOF) && event.screen_label.as_deref() == Some(event.heading.as_str())
}

pub(crate) fn archive_only(event: &Event) -> bool {
    event.basis.ends_with(ARCHIVE)
}

fn opening_title(witness: &Event, old: &Event) -> bool {
    witness.heading == "オープニング"
        && old.screen_label.is_none()
        && old.seen == witness.seen
        && old.evidence_image == witness.evidence_image
        && ["ゲームタイトル画面", "タイトル画面"].contains(&old.heading.as_str())
}

pub(crate) fn supplement(
    tracker: Tracker,
    events: &mut Vec<Event>,
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<()> {
    if !a.use_ocr {
        return Ok(());
    }
    let early = early::detect(events, a, video)?;
    let late = late::detect(&tracker.fades, events, a, video)?;
    for event in events.iter_mut() {
        if (early
            .iter()
            .any(|milestone| opening_title(milestone, event))
            || late
                .iter()
                .any(|milestone| late::archive_related(milestone, event)))
            && !archive_only(event)
        {
            event.basis.push_str(ARCHIVE);
        }
    }
    events.extend(early);
    events.extend(late);
    events.sort_by_key(|event| event.start);
    Ok(())
}
