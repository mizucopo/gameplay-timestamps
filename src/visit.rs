//! Corroborate dated location cards across the transition into a scene.
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::Path,
    rc::Rc,
    sync::LazyLock,
};

use anyhow::Result;
use image::{DynamicImage, GenericImageView, ImageFormat, Pixel};
use regex::Regex;

use crate::{
    analyze::{Analyzer, Event, save},
    evidence::timed_lines,
    media::{Frame, VideoSource},
    notice::recognize,
    ocr,
    speech::frames::sample,
};

const LEAD: usize = 4;
const FOLLOW: u64 = 6;

// The stamp can fade in over black before the destination becomes visible.
pub(crate) fn dark(image: &DynamicImage) -> bool {
    let (w, h) = image.dimensions();
    let bright = (0..12)
        .flat_map(|y| (0..20).map(move |x| (x, y)))
        .filter(|&(x, y)| image.get_pixel(x * w / 20, y * h / 12).to_luma()[0] >= 30)
        .take(13)
        .count();
    bright <= 12
}

pub(crate) fn date(text: &str) -> Option<String> {
    static DATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[0-9０-９]{2,3}[0-9０-９XxＸｘ✕×]年[0-9０-９]{1,2}月(?:[0-9０-９]{1,2}|某)日(?:未明|早朝|午前|正午|午後|夕方|深夜|夜)?")
            .unwrap()
    });
    let text = compact(text);
    let matched = DATE.find(&text)?.as_str();
    Some(
        matched
            .chars()
            .map(|c| match c {
                '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
                'x' | 'Ｘ' | 'ｘ' | '✕' | '×' => 'X',
                _ => c,
            })
            .collect(),
    )
}

fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn place(text: &str) -> Option<(String, String)> {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"《?([\p{Han}]{1,12})[》≫]([\p{Han}\p{Hiragana}\p{Katakana}ー]{2,16})").unwrap()
    });
    let text = compact(text);
    let found = PLACE.captures(&text)?;
    Some((found[1].to_owned(), found[2].to_owned()))
}

pub(crate) fn stamp(frame: &Frame, ocr_reader: crate::ocr::Reader<'_>) -> Result<String> {
    let img = image::load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg)?;
    let (w, h) = img.dimensions();
    let (x, y) = (w * 55 / 100, h * 66 / 100);
    let crop = img.crop_imm(x, y, w - x, (h * 94 / 100).saturating_sub(y).max(1));
    recognize(&crop, ocr_reader)
}

struct Visit {
    start: u64,
    seen: u64,
    taken_from: u64,
    date: String,
    area: String,
    place: String,
    selection: Option<(u64, String)>,
    start_image: String,
    evidence_image: String,
    card_image: String,
    late_caption: Option<LateCaption>,
    words: String,
}

struct LateCaption {
    field: (u64, String),
    corroboration: (u64, String),
    date: Option<(u64, String)>,
}

struct Picture {
    frame: Frame,
    dark: bool,
}

#[derive(Default)]
pub(crate) struct Tracker {
    recent: VecDeque<Rc<Picture>>,
    transition: Option<(u64, Vec<Rc<Picture>>)>,
    visits: Vec<Visit>,
    warned: bool,
}

impl Tracker {
    pub(crate) fn observe(
        &mut self,
        frame: &Frame,
        image: &DynamicImage,
        ocr_reader: crate::ocr::Reader<'_>,
        dir: &Path,
    ) {
        let picture = Rc::new(Picture {
            frame: Frame {
                second: frame.second,
                jpeg: frame.jpeg.clone(),
            },
            dark: dark(image),
        });
        if picture.dark && self.recent.back().is_some_and(|previous| !previous.dark) {
            self.finish(ocr_reader, dir);
            self.transition = Some((frame.second, self.recent.iter().cloned().collect()));
        }
        if let Some((start, frames)) = &mut self.transition {
            frames.push(picture.clone());
            if frame.second - *start >= FOLLOW {
                self.finish(ocr_reader, dir);
            }
        }
        self.recent.push_back(picture);
        if self.recent.len() > LEAD {
            self.recent.pop_front();
        }
    }

    pub(crate) fn finish(&mut self, ocr_reader: crate::ocr::Reader<'_>, dir: &Path) {
        let Some((start, frames)) = self.transition.take() else {
            return;
        };
        match read_visit(start, &frames, dir, |frame, full| {
            if full {
                ocr::read(&frame.jpeg, ocr_reader)
            } else {
                stamp(frame, ocr_reader)
            }
        }) {
            Ok(Some(visit)) => self.visits.push(visit),
            Ok(None) => {}
            Err(error) if !self.warned => {
                self.warned = true;
                eprintln!("一部の到着画面を再確認できません ({error})");
            }
            Err(_) => {}
        }
    }
}

fn read_visit(
    start: u64,
    pictures: &[Rc<Picture>],
    dir: &Path,
    read: impl Fn(&Frame, bool) -> Result<String>,
) -> Result<Option<Visit>> {
    let offset = pictures.partition_point(|p| p.frame.second < start);
    let after = &pictures[offset..];
    let Some(field_index) = after.iter().position(|p| !p.dark) else {
        return Ok(None);
    };
    let first = &after[0].frame;
    let mut readings = Vec::new();
    let mut known_place = false;
    // Resolve early crops before later ones so a full-screen reread can
    // supply an earlier caption. Keep later frames for corroboration.
    for batch in after.chunks(4) {
        let offset = readings.len();
        for (i, picture) in batch.iter().enumerate() {
            let text = match read(&picture.frame, false) {
                Ok(text) => text,
                // A later, optional corroboration can fail while the early
                // card and the first visible scene still prove the arrival.
                Err(_) if known_place && offset + i != field_index => String::new(),
                Err(error) => return Err(error),
            };
            let reading = place(&text);
            readings.push((&picture.frame, text, reading));
        }
        if readings.iter().all(|(_, _, place)| place.is_none()) {
            for (frame, text, label) in readings[offset..]
                .iter_mut()
                .filter(|(_, text, _)| date(text).is_some())
            {
                let full = read(frame, true)?;
                *label = place(&full);
                text.push('\n');
                text.push_str(&full);
            }
        }
        known_place = readings.iter().any(|(_, _, place)| place.is_some());
    }
    let Some((card_index, (card, card_text, Some((area, name))))) = readings
        .iter()
        .enumerate()
        .find(|(_, (_, _, place))| place.is_some())
    else {
        return Ok(None);
    };
    let card = *card;
    let (area, name) = (area.clone(), name.clone());
    let delayed = field_index < card_index;
    let adjacent_date = || {
        readings
            .iter()
            .filter(|(frame, _, found)| {
                frame.second.abs_diff(card.second) <= 1
                    && found.as_ref().is_none_or(|(a, p)| a == &area && p == &name)
            })
            .find_map(|(frame, text, _)| date(text).map(|date| (*frame, date)))
    };
    let mut actual_date = if delayed {
        date(card_text)
            .map(|date| (card, date))
            .or_else(adjacent_date)
    } else {
        adjacent_date()
    };
    let mut full_card = String::new();
    if actual_date.is_none() {
        full_card = read(card, true)?;
        actual_date = date(&full_card).map(|date| (card, date));
    }
    let Some((date_frame, actual_date)) = actual_date else {
        return Ok(None);
    };
    let matches = |(a, p): &(String, String)| a == &area && p == &name;
    let (field, field_text, field_place) = &readings[field_index];
    let different_date = |text: &str| {
        date(text).is_some_and(|d| !d.starts_with(&actual_date) && !actual_date.starts_with(&d))
    };
    if field_place.as_ref().is_some_and(|p| !matches(p))
        || different_date(field_text)
        || delayed
            && readings[field_index + 1..card_index]
                .iter()
                .any(|(_, text, _)| different_date(text))
    {
        return Ok(None);
    }
    let field = *field;
    let mut corroboration = None;
    for (frame, text, found) in &mut readings[card_index + 1..] {
        if frame.second <= card.second {
            continue;
        }
        if different_date(text) || found.as_ref().is_some_and(|place| !matches(place)) {
            break;
        }
        // The crop may read the date but clip the destination. Check the
        // whole frame before trusting any still later copy of this caption.
        if delayed
            && found.is_none()
            && date(text).is_some()
            && let Ok(full) = read(frame, true)
        {
            *found = place(&full);
            text.push('\n');
            text.push_str(&full);
            if different_date(&full) || found.as_ref().is_some_and(|place| !matches(place)) {
                break;
            }
        }
        if frame.jpeg != card.jpeg && found.as_ref().is_some_and(matches) {
            corroboration = Some(*frame);
            break;
        }
    }
    // A destination picker cannot fill the gap between the scene becoming
    // visible and its caption appearing. Require a second reading in play.
    let late_corroboration = if delayed {
        let Some(frame) = corroboration else {
            return Ok(None);
        };
        Some(frame)
    } else {
        None
    };
    if let Some(prior) = pictures[..offset].last() {
        let previous = read(&prior.frame, false)?;
        if place(&previous).as_ref().is_some_and(matches) && !different_date(&previous) {
            // This location display was already on screen before the fade.
            return Ok(None);
        }
    }
    // A map name can be shorter than its arrival caption, as in 「桟橋」 and 「桟橋前」.
    let base = name.strip_suffix('前').unwrap_or(&name);
    let mut selected = None;
    for prior in pictures[..offset]
        .iter()
        .rev()
        .take_while(|p| !p.dark)
        .map(|p| &p.frame)
    {
        let text = read(prior, true)?;
        let labels: Vec<_> = text
            .lines()
            .map(compact)
            .filter(|line| {
                (2..=16).contains(&line.chars().count())
                    && crate::analyze::japanese(line)
                    && line.chars().all(char::is_alphabetic)
            })
            .collect();
        if labels.len() < 3
            || !labels.iter().any(|label| label == &name || label == base)
            || date(&text).is_some()
        {
            continue;
        }
        selected = Some((prior, text));
        break;
    }
    if selected.is_none() && corroboration.is_none() {
        return Ok(None);
    }
    let words = selected
        .iter()
        .map(|(frame, text)| (frame.second, text.as_str()))
        .chain([(card.second, full_card.as_str())])
        .chain(
            readings
                .iter()
                .map(|(frame, text, _)| (frame.second, text.as_str())),
        )
        .flat_map(|(second, text)| text.lines().map(move |line| format!("{second} {line}")))
        .collect::<Vec<_>>()
        .join("\n");
    let selection = selected
        .map(|(f, _)| save(dir, f).map(|image| (f.second, image)))
        .transpose()?;
    let late_caption = late_corroboration
        .map(|frame| -> Result<LateCaption> {
            let date = (![field.second, card.second, frame.second].contains(&date_frame.second))
                .then(|| save(dir, date_frame).map(|image| (date_frame.second, image)))
                .transpose()?;
            Ok(LateCaption {
                field: (field.second, save(dir, field)?),
                corroboration: (frame.second, save(dir, frame)?),
                date,
            })
        })
        .transpose()?;
    let evidence = if delayed { card } else { field };
    Ok(Some(Visit {
        start,
        seen: evidence.second,
        taken_from: card.second,
        date: actual_date,
        area,
        place: name,
        selection,
        start_image: save(dir, first)?,
        evidence_image: save(dir, evidence)?,
        card_image: save(dir, card)?,
        late_caption,
        words,
    }))
}

pub(crate) fn actor_name(s: &str) -> bool {
    (2..=10).contains(&s.chars().count())
        && s.chars().all(|c| matches!(c, '\u{4e00}'..='\u{9fff}'))
        && !["前回", "追想", "突然", "今日", "昨日", "今回"].contains(&s)
}

// The actor can be a separate field or the subject immediately after 「追想」.
pub(crate) fn scenario_actor(event: &Event) -> Option<(u64, &str, Option<&str>)> {
    timed_lines(event.seen, &event.ocr)
        .filter(|(second, _)| second.abs_diff(event.seen) <= 1)
        .filter_map(|(second, line)| {
            let (title, rest) = line.trim_start().strip_prefix('「')?.split_once('」')?;
            if title.is_empty() || !rest.split_whitespace().any(|w| w == "はじめる") {
                return None;
            }
            let mut fields = rest.split_whitespace();
            let first = fields.next()?;
            let name = if first == "【追想】" {
                fields
                    .next()
                    .and_then(|field| field.split_once('は').map(|(subject, _)| subject))
            } else {
                Some(first)
            };
            Some((second, title, name.filter(|name| actor_name(name))))
        })
        .max_by_key(|(t, _, name)| (name.is_some(), *t == event.seen))
}

fn actor_field(
    jpeg: &[u8],
    ocr_reader: crate::ocr::Reader<'_>,
    title: &str,
) -> Result<Option<String>> {
    let image = image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg)?;
    let (w, h) = image.dimensions();
    let crop = image.crop_imm(
        w * 49 / 100,
        h * 15 / 100,
        (w * 43 / 100).max(1),
        (h * 19 / 100).max(1),
    );
    let text = recognize(&crop, ocr_reader)?;
    let mut lines = text.lines().map(compact);
    let expected = compact(title);
    let label = lines.find(|line| line.trim_matches(['「', '」']) == expected);
    Ok(label
        .and_then(|_| lines.next())
        .filter(|name| actor_name(name)))
}

impl Visit {
    fn replaces(&self, event: &Event, through: u64) -> bool {
        if !(self.start..=through).contains(&event.start) {
            return false;
        }
        let nearby = event.start <= self.seen + 3 && event.seen <= self.seen + 3;
        let greeting = event.screen_label.is_none() && event.ocr.contains("ようこそ");
        if !nearby && !greeting {
            return false;
        }
        let heading = compact(&event.heading);
        let same_place = |text: &str| {
            let text = text
                .rsplit(['、', '》', '」', '，', ','])
                .next()
                .unwrap_or(text);
            let text = text.strip_prefix("場所が").unwrap_or(text);
            let area = text
                .strip_prefix(&self.area)
                .map(|rest| rest.strip_prefix('の').unwrap_or(rest))
                .unwrap_or(text);
            area == self.place || self.place.strip_suffix('前') == Some(area)
        };
        crate::map::movement_destination(&heading).is_some_and(same_place)
            || (same_place(&heading)
                && date(&heading).is_some()
                && event.seen.abs_diff(self.taken_from) <= 2)
    }

    fn event(self, actor: Option<(&str, u64, &str)>) -> Event {
        let mut heading = self.date;
        let mut basis = if let Some(late) = self.late_caption {
            let (field, field_image) = late.field;
            let (repeat, repeat_image) = late.corroboration;
            let mut basis = format!(
                "{field}秒に現地が映り（{field_image}）、{}秒の地名表示（{}）を{repeat}秒の表示（{repeat_image}）で確認。",
                self.taken_from, self.card_image
            );
            if let Some((second, image)) = late.date {
                basis.push_str(&format!("{second}秒の作中日時（{image}）と照合。"));
            }
            basis
        } else {
            format!(
                "{}秒の地名表示（{}）と{}秒の現地画面で到着を確認。",
                self.taken_from, self.card_image, self.seen
            )
        };
        if let Some((t, image)) = self.selection {
            basis.push_str(&format!("{t}秒の移動先の候補表示（{image}）と照合。"));
        }
        if let Some((name, second, image)) = actor {
            heading.push_str(&format!(" {name}"));
            basis.push_str(&format!(
                "{second}秒のシナリオカード（{image}）に視点人物を表示。"
            ));
        }
        heading.push_str(&format!(" 《{}》{}に到着", self.area, self.place));
        Event {
            start: self.start,
            seen: self.seen,
            heading,
            basis,
            start_image: Some(self.start_image),
            evidence_image: self.evidence_image,
            screen_label: Some(self.place),
            ocr: self.words,
        }
    }
}

pub(crate) fn confirmed(event: &Event) -> bool {
    event.screen_label.as_ref().is_some_and(|name| {
        event.heading.ends_with(&format!("》{name}に到着")) && date(&event.heading).is_some()
    })
}

pub(crate) fn merge(
    tracker: Tracker,
    events: &mut Vec<Event>,
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) {
    merge_with(tracker, events, |second, title, name, image| {
        let (jpeg, image) = if let Some(image) = image {
            (fs::read(a.dir.join(image)).ok()?, image.to_owned())
        } else {
            let frames = sample(video, vec![second]).ok()?;
            let frame = frames.get(&second)?;
            (frame.jpeg.clone(), save(a.dir, frame).ok()?)
        };
        let actor = actor_field(&jpeg, a.ocr_reader, title)
            .ok()
            .flatten()
            .or_else(|| name.map(str::to_owned))?;
        Some((actor, image))
    });
}

fn merge_with(
    mut tracker: Tracker,
    events: &mut Vec<Event>,
    mut read_actor: impl FnMut(u64, &str, Option<&str>, Option<&str>) -> Option<(String, String)>,
) {
    if tracker.visits.is_empty() {
        return;
    }
    tracker.visits.sort_by_key(|v| v.start);
    let mut actors: Vec<_> = events
        .iter()
        .filter_map(|e| {
            let (t, title, name) = scenario_actor(e)?;
            let image = (t == e.seen).then_some(e.evidence_image.as_str());
            Some((t, title, name, image))
        })
        .collect();
    actors.sort_by_key(|(second, _, name, _)| (*second, name.is_some()));
    let mut actors_read = BTreeMap::new();
    let mut found = Vec::new();
    for (i, visit) in tracker.visits.iter().enumerate() {
        let through = tracker
            .visits
            .get(i + 1)
            .map_or(visit.start + 35, |v| (visit.start + 35).min(v.start - 1));
        let before = &actors[..actors.partition_point(|(t, _, _, _)| *t <= visit.start)];
        let context = before.last().and_then(|&(t, title, _, _)| {
            let &(second, _, name, image) = before
                .iter()
                .rev()
                .take_while(|(second, other, _, _)| t - second <= 8 && *other == title)
                .max_by_key(|(second, _, name, image)| {
                    (name.is_some(), image.is_some(), *second)
                })?;
            let (actor, image) = actors_read
                .entry(second)
                .or_insert_with(|| match (name, image) {
                    (Some(name), Some(image)) => Some((name.to_owned(), image.to_owned())),
                    _ => read_actor(second, title, name, image),
                })
                .clone()?;
            Some((actor, second, image))
        });
        found.push((through, context));
    }
    events.retain(|e| {
        !tracker
            .visits
            .iter()
            .zip(&found)
            .any(|(visit, (through, _))| visit.replaces(e, *through))
    });
    events.extend(
        tracker
            .visits
            .into_iter()
            .zip(found)
            .map(|(visit, (_, actor))| {
                visit.event(
                    actor
                        .as_ref()
                        .map(|(name, t, image)| (name.as_str(), *t, image.as_str())),
                )
            }),
    );
    events.sort_by_key(|event| event.start);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(start: u64, heading: &str, ocr: &str) -> Event {
        Event {
            start,
            seen: start,
            heading: heading.into(),
            basis: String::new(),
            start_image: None,
            evidence_image: format!("frames/{start:08}.jpg"),
            screen_label: None,
            ocr: ocr.into(),
        }
    }

    fn pictures_with_fade(start: u64, dark_seconds: u64) -> Vec<Rc<Picture>> {
        (start - 2..=start + FOLLOW)
            .map(|second| {
                Rc::new(Picture {
                    frame: Frame {
                        second,
                        jpeg: vec![(second - (start - 2)) as u8],
                    },
                    dark: (start..start + dark_seconds).contains(&second),
                })
            })
            .collect()
    }

    fn pictures(start: u64) -> Vec<Rc<Picture>> {
        pictures_with_fade(start, 3)
    }

    #[test]
    fn confirmed_arrivals_use_independent_evidence_and_keep_the_later_visit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("frames"))?;
        let mut tracker = Tracker::default();
        for start in [20, 47] {
            let visit = read_visit(start, &pictures(start), dir.path(), |frame, full| {
                Ok(match (frame.second as i64 - start as i64, full) {
                    (-1, true) => "東門\n広場\n西の桟橋",
                    (1, false) => "１９８✕年７月２日 午後\n《霧島》西の桟橋前",
                    (2, false) => "《霧島》西の桟橋前",
                    _ => "",
                }
                .into())
            })?
            .unwrap();
            tracker.visits.push(visit);
        }
        let mut events = vec![
            event(
                10,
                "「桟橋へ」の章",
                "10 「桟橋へ」 海野拓海 旅支度が整った。 はじめる",
            ),
            event(22, "霧島西の桟橋に到着", ""),
            event(30, "東の桟橋に到着", ""),
            event(52, "場所が霧島の西の桟橋へ移動", ""),
            event(70, "西の桟橋前に到着", ""),
        ];
        events.last_mut().unwrap().screen_label = Some("西の桟橋前".into());
        merge_with(tracker, &mut events, |_, _, _, _| None);
        assert_eq!(
            events.iter().map(|e| e.start).collect::<Vec<_>>(),
            [10, 20, 30, 47, 70]
        );
        for index in [1, 3] {
            let event = &events[index];
            assert_eq!(
                event.heading,
                "198X年7月2日午後 海野拓海 《霧島》西の桟橋前に到着"
            );
            assert!(confirmed(event));
            assert_eq!(event.seen, event.start + 3);
            assert!(
                event
                    .basis
                    .contains(&format!("{}秒の移動先", event.start - 1))
            );
            assert_eq!(std::fs::read(dir.path().join(&event.evidence_image))?, [5]);
            assert_eq!(
                std::fs::read(dir.path().join(event.start_image.as_ref().unwrap()))?,
                [2]
            );
        }
        Ok(())
    }

    #[test]
    fn a_picker_or_a_date_without_a_named_arrival_does_not_create_a_visit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for stamp in ["198X年7月2日 午後", "《霧島》西の桟橋前"] {
            let captured = read_visit(20, &pictures(20), dir.path(), |_, full| {
                Ok(if full {
                    "西の桟橋前\n東門"
                } else {
                    stamp
                }
                .into())
            })?;
            assert!(captured.is_none());
        }
        Ok(())
    }

    #[test]
    fn a_different_destination_in_the_arrival_frame_overrides_the_picker() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let visit = read_visit(20, &pictures(20), dir.path(), |frame, full| {
            let text = match (frame.second, full) {
                (19, true) => "東の桟橋\n広場\n西の桟橋",
                (21, false) => "198X年7月2日午後\n《霧島》西の桟橋前",
                (23, false) => "198X年7月2日午後\n《霧島》東の桟橋前",
                _ => "",
            };
            Ok(text.into())
        })?;
        assert!(visit.is_none());
        Ok(())
    }

    #[test]
    fn a_caption_after_a_four_second_fade_uses_the_original_start() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("frames"))?;
        let visit = read_visit(20, &pictures_with_fade(20, 4), dir.path(), |frame, full| {
            Ok(match (frame.second, full) {
                (24 | 25, false) => "198X年7月2日午後\n《霧島》西の桟橋前",
                _ => "",
            }
            .into())
        })?
        .unwrap();
        assert_eq!((visit.start, visit.seen, visit.taken_from), (20, 24, 24));
        assert_eq!(visit.place, "西の桟橋前");
        assert_eq!(std::fs::read(dir.path().join(visit.card_image))?, [6]);
        Ok(())
    }

    #[test]
    fn a_caption_with_no_picker_can_be_confirmed_across_the_reading_batches() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("frames"))?;
        let visit = read_visit(20, &pictures(20), dir.path(), |frame, full| {
            Ok(match (frame.second, full) {
                (23 | 24, false) => "198X年7月2日午後\n《霧島》西の桟橋前",
                _ => "",
            }
            .into())
        })?
        .unwrap();
        assert_eq!((visit.start, visit.taken_from, visit.seen), (20, 23, 23));
        assert!(visit.words.contains("24 《霧島》西の桟橋前"));
        assert!(visit.selection.is_none());
        Ok(())
    }

    #[test]
    fn a_late_caption_keeps_the_fade_start_and_independent_revisits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("frames"))?;
        let mut tracker = Tracker::default();
        for (start, picker) in [(20, false), (47, true)] {
            let visit = read_visit(
                start,
                &pictures_with_fade(start, 2),
                dir.path(),
                |frame, full| {
                    Ok(match (frame.second as i64 - start as i64, full) {
                        (-1, true) if picker => "東門\n広場\n西の桟橋",
                        (3 | 4, false) => "198X年7月2日午後\n《霧島》西の桟橋前",
                        _ => "",
                    }
                    .into())
                },
            )?
            .unwrap();
            tracker.visits.push(visit);
        }
        let mut events = vec![
            event(22, "霧島西の桟橋に到着", ""),
            event(51, "霧島西の桟橋前に到着", ""),
        ];
        merge_with(tracker, &mut events, |_, _, _, _| None);
        assert_eq!(
            events.iter().map(|event| event.start).collect::<Vec<_>>(),
            [20, 47]
        );
        for event in &events {
            let start = event.start;
            assert_eq!(event.heading, "198X年7月2日午後 《霧島》西の桟橋前に到着");
            assert_eq!(event.seen, start + 3);
            assert!(confirmed(event));
            let proof_images = [(start + 2, [4]), (start + 3, [5]), (start + 4, [6])];
            for (second, bytes) in proof_images {
                let path = format!("frames/{second:08}.jpg");
                assert!(event.basis.contains(&path));
                assert_eq!(fs::read(dir.path().join(path))?, bytes);
            }
            assert_eq!(event.evidence_image, format!("frames/{:08}.jpg", start + 3));
            assert_eq!(
                fs::read(dir.path().join(event.start_image.as_ref().unwrap()))?,
                [2]
            );
            assert_eq!(event.basis.contains("移動先の候補表示"), start == 47);
            if start == 47 {
                let picker = format!("frames/{:08}.jpg", start - 1);
                assert!(event.basis.contains(&picker));
                assert_eq!(fs::read(dir.path().join(picker))?, [1]);
            }
        }
        Ok(())
    }

    #[test]
    fn a_late_caption_links_the_nearby_date_if_ocr_reads_it_separately() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("frames"))?;
        let visit = read_visit(20, &pictures_with_fade(20, 2), dir.path(), |frame, full| {
            Ok(match (frame.second, full) {
                (23, false) => "198X年7月2日午後",
                (24 | 25, false) => "《霧島》西の桟橋前",
                _ => "",
            }
            .into())
        })?
        .unwrap()
        .event(None);
        assert_eq!(visit.heading, "198X年7月2日午後 《霧島》西の桟橋前に到着");
        assert_eq!(visit.evidence_image, "frames/00000024.jpg");
        assert!(
            visit
                .basis
                .contains("23秒の作中日時（frames/00000023.jpg）")
        );
        assert_eq!(fs::read(dir.path().join("frames/00000023.jpg"))?, [5]);
        Ok(())
    }

    #[test]
    fn a_late_caption_needs_a_repeated_destination_and_compatible_date_in_play() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let west = "198X年7月2日午後\n《霧島》西の桟橋前";
        let east = "198X年7月2日午後\n《霧島》東の桟橋前";
        let other_day = "198X年7月3日午後\n《霧島》西の桟橋前";
        for (field_text, next, later) in [
            ("", "", ""),
            ("", east, west),
            ("", other_day, west),
            ("198X年7月3日午後", west, ""),
        ] {
            let visit = read_visit(20, &pictures_with_fade(20, 2), dir.path(), |frame, full| {
                Ok(match (frame.second, full) {
                    (19, true) => "東門\n広場\n西の桟橋",
                    (22, false) => field_text,
                    (23, false) => west,
                    (24, false) => next,
                    (25, false) => later,
                    _ => "",
                }
                .into())
            })?;
            assert!(visit.is_none(), "{field_text}, {next}, {later}");
        }
        Ok(())
    }

    #[test]
    fn a_late_date_only_crop_is_checked_against_the_whole_frame() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("frames"))?;
        let day = "198X年7月2日午後";
        let west = "198X年7月2日午後\n《霧島》西の桟橋前";
        let east = "198X年7月2日午後\n《霧島》東の桟橋前";
        let other_day = "198X年7月3日午後\n《霧島》西の桟橋前";
        for (full_caption, expected) in [
            (Some(west), Some(24)),
            (Some(east), None),
            (Some(other_day), None),
            (None, Some(25)),
        ] {
            let visit = read_visit(20, &pictures_with_fade(20, 2), dir.path(), |frame, full| {
                Ok(match (frame.second, full) {
                    (23 | 25, false) => west,
                    (24, false) => day,
                    (24, true) => full_caption
                        .ok_or_else(|| anyhow::anyhow!("optional full-frame OCR failed"))?,
                    _ => "",
                }
                .into())
            })?;
            assert_eq!(
                visit
                    .as_ref()
                    .and_then(|visit| visit.late_caption.as_ref())
                    .map(|caption| caption.corroboration.0),
                expected
            );
            if let Some(visit) = visit.filter(|_| expected == Some(24)) {
                assert!(visit.words.contains("24 《霧島》西の桟橋前"));
                assert_eq!(fs::read(dir.path().join("frames/00000024.jpg"))?, [6]);
            }
        }
        Ok(())
    }

    #[test]
    fn a_failed_later_crop_does_not_discard_a_confirmed_early_caption() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("frames"))?;
        let visit = read_visit(20, &pictures(20), dir.path(), |frame, full| {
            if (frame.second, full) == (24, false) {
                anyhow::bail!("later crop could not be read");
            }
            Ok(match (frame.second, full) {
                (21 | 22, false) => "198X年7月2日午後\n《霧島》西の桟橋前",
                _ => "",
            }
            .into())
        })?
        .unwrap();
        assert_eq!((visit.start, visit.taken_from, visit.seen), (20, 21, 23));
        Ok(())
    }

    #[test]
    fn full_screen_reread_can_keep_an_earlier_caption_than_the_later_crop() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("frames"))?;
        let visit = read_visit(20, &pictures(20), dir.path(), |frame, full| {
            Ok(match (frame.second, full) {
                (19, true) => "東門\n広場\n西の桟橋",
                (21, false) => "198X年7月2日午後",
                (21, true) | (24, false) => "《霧島》西の桟橋前",
                _ => "",
            }
            .into())
        })?
        .unwrap();
        assert_eq!((visit.start, visit.taken_from, visit.seen), (20, 21, 23));
        Ok(())
    }

    #[test]
    fn a_held_location_card_and_a_conflicting_arrival_date_do_not_supply_an_arrival() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let current = "198X年7月2日午後\n《霧島》西の桟橋前";
        for (preceding, destination) in [
            (current, current),
            ("", "198X年7月3日午前\n《霧島》西の桟橋前"),
        ] {
            let visit = read_visit(20, &pictures(20), dir.path(), |frame, full| {
                let text = match (frame.second, full) {
                    (19, true) => "東の桟橋\n広場\n西の桟橋",
                    (19, false) => preceding,
                    (21, false) => current,
                    (23, false) => destination,
                    _ => "",
                };
                Ok(text.into())
            })?;
            assert!(visit.is_none());
        }
        Ok(())
    }

    #[test]
    fn a_new_scenario_can_confirm_the_actor_on_the_adjacent_original_frame() {
        let record = event(
            134,
            "別のシナリオを選択",
            "134 「渡し守」\n135 「渡し守」 【追想】 海野拓海は船を待っていた。 はじめる",
        );
        assert_eq!(
            scenario_actor(&record),
            Some((135, "渡し守", Some("海野拓海")))
        );
        let unknown = event(
            189,
            "別のシナリオを選択",
            "189 「秘密」 船長が先に話し出した。 はじめる",
        );
        assert_eq!(scenario_actor(&unknown), Some((189, "秘密", None)));
    }
}
