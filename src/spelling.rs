//! Check a written place, date, or addressee against the part of the original
//! scene where the lettering is complete.
mod dialogue;
mod repeated;
mod scene;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use anyhow::Result;
use image::{DynamicImage, ImageFormat, codecs::jpeg::JpegEncoder, imageops::FilterType};
use regex::Regex;

use crate::media::VideoSource;
use crate::{
    analyze::{Analyzer, Event, japanese, save},
    dictionary::{Dictionary, Evidence},
    evidence::timed_lines,
    map, ocr, speech,
};

static DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([0-9]{1,2})月([0-9]{1,2})日").unwrap());
static MONTH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]{1,2}月").unwrap());

fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !"「」『』".contains(*c))
        .collect()
}

fn date(text: &str) -> Option<String> {
    let text = compact(text);
    let c = DATE.captures(&text)?;
    if text[..c.get(0)?.start()].ends_with(|ch: char| ch.is_ascii_digit()) {
        return None;
    }
    let month: u8 = c[1].parse().ok()?;
    let day: u8 = c[2].parse().ok()?;
    let last = match month {
        2 => 29,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    (1..=last)
        .contains(&day)
        .then(|| format!("{month}月{day}日"))
}

fn close_spelling(a: &str, b: &str) -> bool {
    let a = compact(a);
    let b = compact(b);
    a.chars().count() >= 3
        && a.chars().count() == b.chars().count()
        && a.chars().zip(b.chars()).filter(|(x, y)| x != y).count() <= 1
}

#[derive(Debug)]
enum Claim<'a> {
    Date { written: String, nearby: String },
    Place(&'a str),
    Visit(&'a str),
    Sign,
}

// A sign and a routine exchange at a gate establish a visit. They cannot
// establish a heading's stronger claim that the party infiltrated the site.
fn entrance_visit(e: &Event) -> Option<&str> {
    let site = ["に潜入する", "に潜入", "に侵入する", "に侵入"]
        .iter()
        .find_map(|suffix| e.heading.strip_suffix(suffix))?;
    let site = site.rsplit_once('が').map_or(site, |(_, name)| name);
    if site.is_empty()
        || !e.basis.contains(site)
        || !["看板", "表札", "門標"]
            .iter()
            .any(|word| e.basis.contains(word))
        || ["潜入", "侵入", "忍び込", "突破"]
            .iter()
            .any(|word| e.basis.contains(word))
    {
        return None;
    }
    timed_lines(e.seen, &e.ocr)
        .any(|(second, line)| {
            second == e.seen
                && ["入口", "入り口", "正門", "受付"]
                    .iter()
                    .any(|word| line.contains(word))
                && ["見せ", "提示", "尋ね", "問い合わ", "手続"]
                    .iter()
                    .any(|word| line.contains(word))
        })
        .then_some(site)
}

fn card_claim(e: &Event) -> Option<Claim<'_>> {
    if e.screen_label.is_some() {
        return None;
    }
    if let Some(site) = entrance_visit(e) {
        return Some(Claim::Visit(site));
    }
    if e.heading.starts_with("日付が") || e.heading.starts_with("日付表示") {
        let written = date(&e.heading)?;
        let own = compact(&Evidence::new(e.seen, &e.ocr, "").ocr);
        // A complete day at the proof second is evidence of a genuine
        // change. Only an unfinished number can be completed from later frames.
        if date(&own).is_none() && own.ends_with(written.strip_suffix('日')?) {
            let nearby = timed_lines(e.seen, &e.ocr)
                .filter(|(s, _)| *s <= e.seen && e.seen - s <= 1)
                .map(|(_, line)| compact(line))
                .collect::<Vec<_>>()
                .join("\n");
            return Some(Claim::Date { written, nearby });
        }
    }
    let destination = map::movement_destination(&e.heading)?;
    let name = destination
        .rsplit_once('が')
        .map_or(destination, |(_, s)| s);
    if e.basis.contains("看板") && name.matches('・').count() >= 2 {
        // A list of separate shop signs can be mistaken for the name of the street.
        let own = Evidence::new(e.seen, &e.ocr, "").ocr;
        return name
            .split('・')
            .all(|s| own.split_whitespace().any(|word| word == s))
            .then_some(Claim::Sign);
    }
    (MONTH.is_match(&e.ocr) || MONTH.is_match(&e.basis) || e.basis.contains("日付"))
        .then_some(Claim::Place(name))
}

/// Enlarge the text panels separately. On small stylised fonts a full-screen
/// read can repeatedly miss the same stroke or the last digit of the day.
fn read_panel(
    image: &DynamicImage,
    rect: [u32; 4],
    zoom: u32,
    ocr_reader: crate::ocr::Reader<'_>,
) -> Result<String> {
    let (w, h) = (image.width(), image.height());
    let [left, top, right, bottom] = rect;
    let (x, y) = (w * left / 1000, h * top / 1000);
    let width = (w * right / 1000 - x).max(1);
    let height = (h * bottom / 1000 - y).max(1);
    let crop = image.crop_imm(x, y, width, height);
    let crop = crop.resize_exact(width * zoom, height * zoom, FilterType::CatmullRom);
    let mut buf = Vec::new();
    JpegEncoder::new_with_quality(&mut buf, 92).encode_image(&crop)?;
    ocr::read(&buf, ocr_reader)
}

#[derive(Default)]
struct Reading {
    view: scene::View,
    brightness: u8,
    places: BTreeSet<String>,
    dates: BTreeSet<String>,
    preceding: String,
}

fn place_line(line: &str) -> bool {
    (2..=32).contains(&line.chars().count())
        && japanese(line)
        && !MONTH.is_match(line)
        && line
            .chars()
            .all(|c| c.is_alphanumeric() || c.is_whitespace() || "・ー々ヶ-".contains(c))
}

/// A dated title card has two light text strips near the top and bottom.
/// Skip dialogue, gameplay, and map pickers before interpreting their text.
fn light_panels(image: &DynamicImage) -> bool {
    use image::GenericImageView;
    [85, 140, 846, 911].iter().all(|y| {
        [315, 360, 400, 445]
            .iter()
            .filter(|x| {
                let pixel = image.get_pixel(image.width() * **x / 1000, image.height() * y / 1000);
                pixel.0[..3].iter().all(|c| *c >= 225)
            })
            .count()
            >= 3
    })
}

fn read_card(
    image: &DynamicImage,
    ocr_reader: crate::ocr::Reader<'_>,
    need_date: bool,
) -> Result<Reading> {
    let mut out = Reading::default();
    for (bounds, zoom) in [([100, 780, 800, 940], 2), ([220, 825, 630, 926], 1)] {
        let text = read_panel(image, bounds, zoom, ocr_reader)?;
        out.dates.extend(text.lines().filter_map(date));
        if !out.dates.is_empty() {
            break;
        }
    }
    if need_date && out.dates.is_empty() {
        return Ok(out);
    }
    for (bounds, zoom) in [
        ([280, 74, 680, 150], 2),
        ([290, 74, 520, 149], 1),
        ([280, 74, 680, 150], 3),
        ([0, 0, 1000, 220], 1),
    ] {
        let text = read_panel(image, bounds, zoom, ocr_reader)?;
        out.places.extend(
            text.lines()
                .map(str::trim)
                .filter(|s| place_line(s))
                .map(str::to_owned),
        );
    }
    Ok(out)
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Card {
    place: String,
    day: Option<String>,
}

struct Proof {
    card: Card,
    seen: u64,
    other: u64,
    preceding: bool,
}

// Forward corrections must stay on the original card. The exception is a
// place already named on the departing map, immediately followed by its card.
// A backwards lookup uses only the last card before the street or gate; allow
// a fade between the card and that one continuing destination shot.
fn eligible_card(
    readings: &BTreeMap<u64, Reading>,
    claim: &Claim<'_>,
    seen: u64,
) -> Option<scene::View> {
    let at = readings.get(&seen)?;
    if at.view.panel {
        return Some(at.view);
    }
    match claim {
        Claim::Date { .. } => None,
        Claim::Place(name) => {
            if !at.preceding.lines().any(|s| close_spelling(s, name)) {
                return None;
            }
            let (&first, card) = readings.range(seen..).find(|(_, r)| r.view.panel)?;
            (first - seen <= 2).then_some(card.view)
        }
        Claim::Sign | Claim::Visit(_) => {
            let (&last, card) = readings.range(..seen).rev().find(|(_, r)| r.view.panel)?;
            let tail = at.view.start.checked_sub(last)?;
            if tail > 3
                || seen - last > if matches!(claim, Claim::Sign) { 6 } else { 16 }
                || readings.range(last..=seen).count() as u64 != seen - last + 1
            {
                return None;
            }
            let mut transition = readings
                .range(last + 1..at.view.start)
                .map(|(_, r)| r.brightness);
            if tail > 1
                && (!transition.clone().any(|level| level < 18)
                    || transition.any(|level| level > 95))
            {
                return None;
            }
            Some(card.view)
        }
    }
}

fn choose_card(
    readings: &BTreeMap<u64, Reading>,
    claim: &Claim<'_>,
    dictionary: &Dictionary,
    seen: u64,
) -> Option<Proof> {
    let view = eligible_card(readings, claim, seen)?;
    let mut card_readings = readings.iter().filter(|(_, r)| r.view == view);
    let first_on_card = *card_readings.next()?.0;
    // A date can change without a cut or a new background. Conflicting days
    // cannot corroborate either the spelling or an earlier arrival.
    if readings
        .values()
        .filter(|r| r.view == view)
        .flat_map(|r| &r.dates)
        .collect::<BTreeSet<_>>()
        .len()
        > 1
    {
        return None;
    }
    if let Claim::Place(expected) = claim {
        let raw = compact(expected);
        if readings
            .values()
            .filter(|r| r.view == view)
            .flat_map(|r| &r.places)
            .any(|p| {
                let place = compact(p);
                place == raw || (!close_spelling(expected, p) && !raw.starts_with(&place))
            })
        {
            return None;
        }
    }
    let mut votes: BTreeMap<Card, Vec<u64>> = BTreeMap::new();
    let earlier_card = matches!(claim, Claim::Sign | Claim::Visit(_));
    for (&second, r) in readings {
        if r.view != view {
            continue;
        }
        if (earlier_card && second > seen) || (!earlier_card && second < seen) {
            continue;
        }
        for place in &r.places {
            if let Claim::Visit(site) = claim
                && compact(place) != compact(site)
            {
                continue;
            }
            if let Claim::Place(name) = claim {
                let at = &readings[&seen];
                if close_spelling(name, place)
                    && (at.view.panel || at.preceding.lines().any(|s| compact(s) == compact(place)))
                {
                    votes
                        .entry(Card {
                            place: place.clone(),
                            day: None,
                        })
                        .or_default()
                        .push(second);
                }
                continue;
            }
            for day in &r.dates {
                if let Claim::Date { written, nearby } = claim {
                    // Reject a conflicting complete date on this card, and require
                    // the place to have been present when the original digits appeared.
                    if day == written
                        || !day.starts_with(written.strip_suffix('日')?)
                        || !nearby.contains(&compact(place))
                    {
                        return None;
                    }
                }
                votes
                    .entry(Card {
                        place: place.clone(),
                        day: Some(day.clone()),
                    })
                    .or_default()
                    .push(second);
            }
        }
    }
    let mut choices = Vec::new();
    for (card, times) in votes {
        if matches!(claim, Claim::Visit(_)) {
            // Use the first legible display of this card and a second source
            // frame. An intervening different dated place belongs to a new visit.
            let pair = times.windows(2).find(|p| p[1] - p[0] <= 3);
            let Some(pair) = pair else { continue };
            if readings.range(pair[0]..=seen).any(|(_, r)| {
                !r.dates.is_empty()
                    && !r.places.is_empty()
                    && !r
                        .places
                        .iter()
                        .any(|name| compact(name) == compact(&card.place))
            }) {
                continue;
            }
            choices.push((
                (false, times.len(), false),
                Proof {
                    card,
                    seen: pair[0],
                    other: pair[1],
                    preceding: false,
                },
            ));
            continue;
        }
        let close_pair = times
            .windows(2)
            .filter(|p| p[1] - p[0] <= 3)
            .min_by_key(|p| p[0].abs_diff(seen).min(p[1].abs_diff(seen)));
        let first = *times.iter().min_by_key(|t| t.abs_diff(seen))?;
        // A preceding map may list many places. Use it only in addition to a
        // matching name on the actual location card. A map alone is insufficient.
        let preceding = readings
            .range(..first_on_card)
            .rev()
            .take_while(|(s, r)| first - *s <= 12 && !r.view.panel)
            .find(|(t, r)| {
                let map = map::cursor_control(&r.preceding)
                    || r.preceding
                        .split_whitespace()
                        .any(|s| matches!(s, "Map" | "MAP" | "マップ" | "地図"));
                (map || (**t == seen && matches!(claim, Claim::Place(_))))
                    && r.preceding
                        .lines()
                        .any(|s| compact(s) == compact(&card.place))
            })
            .map(|(&s, _)| s);
        let (proof, other, prior) = match (claim, preceding, close_pair) {
            (Claim::Place(_), Some(s), _) => (first, s, true),
            (Claim::Sign, None, _) | (_, _, None) => continue,
            (_, _, Some(p)) if p[0].abs_diff(seen) <= p[1].abs_diff(seen) => (p[0], p[1], false),
            (_, _, Some(p)) => (p[1], p[0], false),
        };
        if matches!(claim, Claim::Sign) && seen - proof > 6 {
            continue;
        }
        let rank = (
            prior,
            times.len(),
            dictionary.contains_spelling(&card.place),
        );
        choices.push((
            rank,
            Proof {
                card,
                seen: proof,
                other,
                preceding: prior,
            },
        ));
    }
    choices.sort_unstable_by_key(|c| c.0);
    let (rank, winner) = choices.pop()?;
    // A dictionary never selects between different locations or different days.
    if choices.iter().any(|(r, p)| {
        *r == rank
            || p.card.day != winner.card.day
            || !close_spelling(&p.card.place, &winner.card.place)
    }) {
        return None;
    }
    Some(winner)
}

fn corrected_place(heading: &str, old: &str, written: &str) -> Option<String> {
    let start = heading
        .match_indices(old)
        .find_map(|(i, _)| (map::movement_destination(&heading[i..]) == Some(old)).then_some(i))?;
    let (offset, before, after) = old
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace() && !"「」『』".contains(*c))
        .zip(compact(written).chars())
        .find_map(|((i, a), b)| (a != b).then_some((i, a, b)))?;
    let mut result = heading.to_owned();
    result.replace_range(
        start + offset..start + offset + before.len_utf8(),
        &after.to_string(),
    );
    Some(result)
}

fn verify_card(
    e: &mut Event,
    a: &Analyzer<'_>,
    dictionary: &Dictionary,
    video: VideoSource<'_>,
    previous: u64,
    next: u64,
) -> Result<()> {
    let Some(claim) = card_claim(e) else {
        return Ok(());
    };
    let (before, after) = match claim {
        Claim::Visit(_) => (24, 0),
        Claim::Sign => (18, 0),
        Claim::Place(_) => (7, 6),
        Claim::Date { .. } => (0, 5),
    };
    let begin = e.seen.saturating_sub(before).max(previous);
    let end = e.seen.saturating_add(after).min(next.saturating_sub(1));
    let frames = speech::frames::sample(video, (begin..=end).collect())?;
    let mut readings = BTreeMap::new();
    let mut shots = scene::Shots::default();
    for (&second, frame) in &frames {
        let image = image::load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg)?;
        let reading = if light_panels(&image) {
            read_card(&image, a.ocr_reader, !matches!(claim, Claim::Place(_)))
        } else if second <= e.seen && matches!(claim, Claim::Sign | Claim::Place(_)) {
            ocr::read(&frame.jpeg, a.ocr_reader).map(|preceding| Reading {
                preceding,
                ..Reading::default()
            })
        } else {
            Ok(Reading::default())
        };
        let Ok(mut reading) = reading else {
            return Ok(());
        };
        (reading.view, reading.brightness) = shots.observe(second, &image);
        readings.insert(second, reading);
    }
    let Some(proof) = choose_card(&readings, &claim, dictionary, e.seen) else {
        return Ok(());
    };
    let place = &proof.card.place;
    let label = proof.card.day.as_ref().map_or_else(
        || format!("「{place}」"),
        |day| format!("「{place}」「{day}」"),
    );
    let visit = matches!(claim, Claim::Visit(_));
    let heading = match claim {
        Claim::Place(name) => match corrected_place(&e.heading, name, place) {
            Some(s) => s,
            None => return Ok(()),
        },
        Claim::Visit(_) | Claim::Sign => format!("{place}に到着"),
        Claim::Date { written, .. } => match proof.card.day.as_deref() {
            Some(day) if day != written => format!("{place}（{day}）"),
            _ => return Ok(()),
        },
    };
    let evidence = speech::save_replacement(a.dir, e, &frames[&proof.seen])?;
    let other_image = save(a.dir, &frames[&proof.other])?;
    if visit || proof.seen < e.start {
        e.start = proof.seen;
        e.start_image = Some(evidence.clone());
    }
    // Unprefixed OCR belongs to the old proof even when the evidence moves.
    let mut ocr: Vec<_> = timed_lines(e.seen, &e.ocr)
        .map(|(t, s)| format!("{t} {s}"))
        .collect();
    for t in [proof.seen, proof.other] {
        ocr.push(format!("{t} {place}"));
        if let Some(day) = &proof.card.day {
            ocr.push(format!("{t} {day}"));
        }
    }
    e.ocr = ocr.join("\n");
    e.heading = heading;
    e.seen = proof.seen;
    e.evidence_image = evidence;
    let comparison = if proof.preceding {
        "直前の画面の地名"
    } else {
        "別画像の場所カード"
    };
    e.basis = format!(
        "{}秒の場所カードに{label}と表示。{}秒の{comparison}（{other_image}）でも同じ表記を確認",
        proof.seen, proof.other
    );
    e.screen_label = Some(place.clone());
    Ok(())
}
pub(crate) fn refine(
    events: &mut Vec<Event>,
    dictionary: &Dictionary,
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<()> {
    if a.use_ocr {
        let boundaries: BTreeSet<_> = events.iter().map(|e| e.seen).collect();
        let mut verified = vec![false; events.len()];
        for (event, fresh) in events.iter_mut().zip(&mut verified) {
            let had_label = event.screen_label.is_some();
            let previous = boundaries
                .range(..event.seen)
                .next_back()
                .copied()
                .unwrap_or(0);
            let next = boundaries
                .range(event.seen.saturating_add(1)..)
                .next()
                .copied()
                .unwrap_or(u64::MAX);
            verify_card(event, a, dictionary, video, previous, next)?;
            *fresh = !had_label && event.screen_label.is_some();
            dialogue::verify(event, a, video, previous, next)?;
        }
        if verified.contains(&true) {
            repeated::consolidate(events, &verified, video, a.ocr_reader)?;
        } else {
            events.sort_by_key(|e| e.start);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn event(heading: &str, ocr: &str) -> Event {
        Event {
            start: 20,
            seen: 20,
            heading: heading.into(),
            basis: String::new(),
            start_image: None,
            evidence_image: "frames/00000020.jpg".into(),
            screen_label: None,
            ocr: ocr.into(),
        }
    }

    fn reading(places: &[&str], day: Option<&str>, preceding: &str) -> Reading {
        Reading {
            brightness: 128,
            view: scene::View {
                start: if preceding.is_empty() { 1 } else { 18 },
                panel: preceding.is_empty(),
            },
            places: places.iter().map(|s| (*s).to_owned()).collect(),
            dates: day.into_iter().map(str::to_owned).collect(),
            preceding: preceding.into(),
        }
    }

    #[test]
    fn an_entrance_visit_uses_the_first_matching_dated_card_and_stops_at_another_site() {
        let mut e = event(
            "北の資料館に潜入する",
            "20 正門で通行証を見せ、受付に向かった。",
        );
        e.basis = "「北の資料館」の看板と、通行証を見せる説明が出る。".into();
        let claim = card_claim(&e).unwrap();
        let dict = Dictionary::default();
        let mut readings = BTreeMap::from([
            (3, reading(&["北の資料館"], None, "")),
            (4, reading(&["北の資料館"], Some("4月20日"), "")),
            (5, reading(&["北の資料館"], Some("4月20日"), "")),
            (6, reading(&["北の資料館"], Some("4月20日"), "")),
        ]);
        for t in 7..=20 {
            let mut gate = reading(&[], None, "正門で通行証を見せる");
            gate.view.start = 7;
            readings.insert(t, gate);
        }
        let proof = choose_card(&readings, &claim, &dict, 20).unwrap();
        assert_eq!((proof.seen, proof.other), (4, 5));
        readings.insert(12, reading(&["南の広場"], Some("4月20日"), ""));
        assert!(choose_card(&readings, &claim, &dict, 20).is_none());
        let wrong = BTreeMap::from([
            (18, reading(&["南の広場"], Some("4月20日"), "")),
            (19, reading(&["南の広場"], Some("4月20日"), "")),
        ]);
        assert!(choose_card(&wrong, &claim, &dict, 20).is_none());
        e.basis.push_str(" 門を突破して侵入する様子が映る。");
        assert!(card_claim(&e).is_none());
    }

    #[test]
    fn a_truncated_day_requires_the_same_place_and_two_completed_dates() {
        let e = event("日付が3月2日に更新される", "19 東公園\n20 3月2");
        let claim = card_claim(&e).unwrap();
        let off = Dictionary::default();
        let mut readings = BTreeMap::from([
            (20, reading(&[], None, "")),
            (21, reading(&["東公園"], Some("3月21日"), "")),
        ]);
        assert!(choose_card(&readings, &claim, &off, 20).is_none());
        readings.insert(22, reading(&["東公園"], Some("3月21日"), ""));
        let proof = choose_card(&readings, &claim, &off, 20).unwrap();
        assert_eq!(
            (proof.card.day.as_deref(), proof.seen, proof.other),
            (Some("3月21日"), 21, 22)
        );
        // A real change of date, or a completed date on a later location's
        // card, cannot complete the unfinished caption.
        readings.insert(20, reading(&["東公園"], Some("3月2日"), ""));
        assert!(choose_card(&readings, &claim, &off, 20).is_none());
        readings.insert(20, reading(&[], None, ""));
        for r in readings.values_mut() {
            r.places = BTreeSet::from(["隣の施設".to_string()]);
        }
        assert!(choose_card(&readings, &claim, &off, 20).is_none());
        assert!(card_claim(&event(&e.heading, "20 3月2日")).is_none());
        assert!(card_claim(&event("3月2日に来てと頼まれる", "20 3月2")).is_none());
        for text in ["0月1日", "101月1日", "2月30日", "7月0日", "4月31日", "3月2"] {
            assert!(date(text).is_none(), "{text}");
        }
    }

    #[test]
    fn the_picker_confirms_a_glyph_only_when_the_place_card_shows_it() {
        let claim = Claim::Place("施設「青谷館");
        let off = Dictionary::default();
        let mut reads = BTreeMap::from([(17, reading(&[], None, "Map\n施設 青合館\n施設 青古館"))]);
        assert!(choose_card(&reads, &claim, &off, 20).is_none());
        reads.insert(20, reading(&[], None, ""));
        reads.insert(21, reading(&["施設 青合館"], None, ""));
        reads.insert(22, reading(&["別の施設"], None, ""));
        reads.get_mut(&22).unwrap().view.start = 22;
        let p = choose_card(&reads, &claim, &off, 20).unwrap();
        assert_eq!(
            (p.card.place.as_str(), p.seen, p.other),
            ("施設 青合館", 21, 17)
        );
        assert_eq!(
            corrected_place(
                "主人公が施設「青谷館」に到着",
                "施設「青谷館",
                &p.card.place
            )
            .as_deref(),
            Some("主人公が施設「青合館」に到着")
        );
        reads.insert(21, reading(&["施設 青合館", "施設 青古館"], None, ""));
        assert!(choose_card(&reads, &claim, &off, 20).is_none());
    }

    #[test]
    fn a_correction_does_not_borrow_the_next_places_card_or_a_different_day() {
        use image::{Rgb, RgbImage};
        let sky = |color| {
            DynamicImage::ImageRgb8(RgbImage::from_fn(240, 160, |_, y| {
                if !(32..128).contains(&y) {
                    Rgb([250; 3])
                } else {
                    Rgb(color)
                }
            }))
        };
        let first = sky([60, 90, 140]);
        let next = sky([180, 60, 20]);
        let fade = DynamicImage::ImageRgb8(RgbImage::new(240, 160));
        let mut shots = scene::Shots::default();
        let mut reads = BTreeMap::new();
        for (t, image, places, day) in [
            (20, &first, &["東市公園"][..], Some("3月1日")),
            (21, &fade, &[][..], None),
            (22, &next, &["東木公園"][..], Some("3月1日")),
            (23, &next, &["東木公園"][..], Some("3月1日")),
        ] {
            let mut r = reading(places, day, "");
            (r.view, r.brightness) = shots.observe(t, image);
            reads.insert(t, r);
        }
        let claim = Claim::Place("東市公園");
        let dict = Dictionary::default();
        assert!(choose_card(&reads, &claim, &dict, 20).is_none());
        // Even an unreadable title at the original second stays on its own shot.
        reads.get_mut(&20).unwrap().places.clear();
        assert!(choose_card(&reads, &claim, &dict, 20).is_none());
        let date_claim = Claim::Date {
            written: "3月1日".into(),
            nearby: "東木公園".into(),
        };
        for t in [22, 23] {
            reads.get_mut(&t).unwrap().dates = BTreeSet::from(["3月12日".to_owned()]);
        }
        assert!(choose_card(&reads, &date_claim, &dict, 20).is_none());
        // An incoming card may only corroborate the exact place on the departing map.
        reads.insert(20, reading(&[], None, "Map\n東市公園"));
        assert!(choose_card(&reads, &claim, &dict, 20).is_none());
        reads.get_mut(&20).unwrap().preceding = "Map\n東木公園".into();
        assert!(choose_card(&reads, &claim, &dict, 20).is_some());
        reads.get_mut(&20).unwrap().view = scene::View {
            start: 20,
            panel: true,
        };
        reads.get_mut(&20).unwrap().dates.insert("3月1日".into());
        // Identical scenery does not turn a completed day into the next day's card.
        let view = reads[&20].view;
        for r in reads.values_mut() {
            r.view = view;
        }
        assert!(choose_card(&reads, &claim, &dict, 20).is_none());
        assert!(choose_card(&reads, &date_claim, &dict, 20).is_none());
    }

    #[test]
    fn only_the_destination_occurrence_changes_when_the_subject_contains_it() {
        assert_eq!(
            corrected_place("東市公園の係員が東市公園に到着", "東市公園", "東木公園").as_deref(),
            Some("東市公園の係員が東木公園に到着")
        );
    }

    #[test]
    fn a_dictionary_tie_breaker_requires_repeated_pixels_from_this_work() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("local.json"),
            r#"[{"game":"作品A","edition":"","entries":[{"name":"紅木公園","url":"https://example.org/park"}]}]"#,
        )?;
        let known = crate::dictionary::load("作品A", "", dir.path(), &Default::default());
        let other = crate::dictionary::load("作品B", "", dir.path(), &Default::default());
        let claim = Claim::Place("紅市公園");
        let mut reads = BTreeMap::from([
            (20, reading(&["紅木公園", "紅末公園"], None, "")),
            (21, reading(&["紅木公園", "紅末公園"], None, "")),
        ]);
        assert_eq!(
            choose_card(&reads, &claim, &known, 20).unwrap().card.place,
            "紅木公園"
        );
        assert!(choose_card(&reads, &claim, &other, 20).is_none());
        reads.insert(21, reading(&["紅末公園"], None, ""));
        assert_eq!(
            choose_card(&reads, &claim, &known, 20).unwrap().card.place,
            "紅末公園"
        );
        Ok(())
    }

    #[test]
    fn separate_shop_signs_do_not_license_a_previous_unrelated_location() {
        let mut e = event("主人公が松・竹・梅に到着", "20 松 竹 梅");
        e.basis = "通りに店の看板が並ぶ".into();
        let claim = card_claim(&e).unwrap();
        let off = Dictionary::default();
        let mut reads = BTreeMap::from([
            (12, reading(&[], None, "Map\n東市場")),
            (16, reading(&["西市場"], Some("3月21日"), "")),
            (17, reading(&["西市場"], Some("3月21日"), "")),
        ]);
        assert!(choose_card(&reads, &claim, &off, 20).is_none());
        for t in 18..=20 {
            reads.insert(t, reading(&[], None, "松 竹 梅"));
        }
        reads.insert(12, reading(&[], None, "Map\n西市場"));
        assert_eq!(
            choose_card(&reads, &claim, &off, 20).unwrap().card.place,
            "西市場"
        );
        assert!(choose_card(&reads, &claim, &off, 24).is_none());
        reads.get_mut(&18).unwrap().view.start = 18;
        for t in 19..=20 {
            reads.get_mut(&t).unwrap().view.start = 19;
        }
        // A second fully lit scene between the card and the shop is not a fade.
        assert!(choose_card(&reads, &claim, &off, 20).is_none());
        reads.get_mut(&18).unwrap().brightness = 0;
        assert!(choose_card(&reads, &claim, &off, 20).is_some());
        e.ocr = "20 松・竹・梅".into();
        assert!(card_claim(&e).is_none());
    }
}
