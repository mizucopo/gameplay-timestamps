//! Recheck a destination selected on a map and a spoken request followed by a start banner.
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::RangeInclusive,
};

use anyhow::Result;

use crate::{
    analyze::{Analyzer, Event, japanese, save},
    evidence::timed_lines,
    map,
    media::{Frame, VideoSource},
    ocr, onset, scene,
    speech::frames::sample,
};

fn picker(text: &str) -> bool {
    map::cursor_control(text)
        || text.split_whitespace().any(|word| {
            matches!(
                word.trim_start_matches(['●', '○', '◎']),
                "ファストトラベル" | "ワープ先"
            )
        })
        || text.split_whitespace().any(|word| word.ends_with("を選択"))
            && text
                .split_whitespace()
                .any(|word| word.ends_with("地方") || word.ends_with("地方地図"))
}

pub(super) fn arrival_claim(event: &Event) -> Option<&str> {
    let place = map::movement_destination(&event.heading)?;
    let goal = format!("{place}に向かう");
    let proof = crate::dictionary::Evidence::new(event.seen, &event.ocr, "").ocr;
    if event.screen_label.is_some()
        || !picker(&proof)
        || on_location_card(&proof, place)
        || super::browsing::registration(&proof)
    {
        return None;
    }
    timed_lines(event.seen, &event.ocr)
        .any(|(t, line)| t <= event.seen && event.seen - t <= 6 && line.contains(&goal))
        .then_some(place)
}

fn on_location_card(text: &str, place: &str) -> bool {
    let mut previous: &str = "";
    for word in text.split_whitespace() {
        if crate::location::explicit_place(word) == Some(place)
            || word == place
                && ["Settlement", "Area", "Location", "現在地", "エリア", "地名"]
                    .iter()
                    .any(|v| previous.eq_ignore_ascii_case(v))
        {
            return true;
        }
        previous = word;
    }
    false
}

fn dialogue(text: &str) -> bool {
    text.lines().any(|line| {
        line.contains(['。', '？', '！', '?', '!'])
            && line.chars().any(|c| ('ぁ'..='ん').contains(&c))
    })
}

const ARRIVAL_WINDOW: u64 = 40;

fn first_card(words: &BTreeMap<u64, String>, place: &str) -> Option<u64> {
    words.iter().find_map(|(&t, s)| {
        let card = |s: &str| !picker(s) && on_location_card(s, place);
        (card(s) && words.get(&(t + 1)).is_some_and(|s| card(s))).then_some(t)
    })
}

struct Arrival {
    card: u64,
    start: u64,
    seen: u64,
    words: BTreeMap<u64, String>,
}

// Measure the field sequence from the actual card. Two map observations at
// different times before that card must see the same following objective.
fn arrival_times(
    place: &str,
    selected: u64,
    mut read: impl FnMut(RangeInclusive<u64>) -> Result<BTreeMap<u64, String>>,
) -> Result<Option<Arrival>> {
    let end = selected + ARRIVAL_WINDOW;
    let mut words = read(selected + 1..=end)?;
    let Some(first) = first_card(&words, place) else {
        return Ok(None);
    };
    words.extend(read(end + 1..=first + ARRIVAL_WINDOW)?);
    let (start, seen) = field_entry(&words, first, place);
    Ok(Some(Arrival {
        card: first,
        start,
        seen,
        words,
    }))
}

// When the travel objective leads straight into dialogue, the last witnessed
// field frame is the entrance to that quest scene.
fn field_entry(words: &BTreeMap<u64, String>, first: u64, place: &str) -> (u64, u64) {
    let goal = format!("{place}に向かう");
    for (&t, screen) in words.range(first + 1..) {
        if picker(screen) {
            break;
        }
        if !screen.contains(&goal) {
            continue;
        }
        // A small moving HUD can disappear from OCR on the last field frame.
        // Only bridge that one frame when it contains no intervening text.
        for first_caption in [t + 1, t + 2] {
            if first_caption == t + 2 && words.get(&(t + 1)).is_none_or(|s| japanese(s)) {
                break;
            }
            if (first_caption..=first_caption + 1).all(|second| {
                words
                    .get(&second)
                    .is_some_and(|s| !s.contains(&goal) && !picker(s) && dialogue(s))
            }) {
                return (t, first_caption);
            }
        }
    }
    (first, first + 1)
}

fn record_ocr(words: &BTreeMap<u64, String>, seconds: &[u64]) -> String {
    seconds
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter_map(|t| words.get(&t).map(|s| (t, s)))
        .flat_map(|(t, s)| s.lines().map(move |line| format!("{t} {line}")))
        .collect::<Vec<_>>()
        .join("\n")
}

fn confirm_arrival(
    place: &str,
    selected: u64,
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<Option<Event>> {
    let mut frames = BTreeMap::new();
    let readings = arrival_times(place, selected, |seconds| {
        let sampled = sample(video, seconds.collect())?;
        let words = sampled
            .iter()
            .map(|(&t, f)| Ok((t, ocr::read(&f.jpeg, a.ocr_command)?)))
            .collect::<Result<_>>()?;
        frames.extend(sampled);
        Ok(words)
    })?;
    let Some(Arrival {
        card,
        start,
        seen,
        words,
    }) = readings
    else {
        return Ok(None);
    };
    let repeat = card + 1;
    if frames[&card].jpeg == frames[&repeat].jpeg {
        return Ok(None);
    }
    let card_image = save(a.dir, &frames[&card])?;
    let mut basis =
        format!("{card}秒の現地表示（{card_image}）と{repeat}秒の地名表示で「{place}」を確認。");
    if start != card {
        basis.push_str(&format!(
            "{start}秒の移動目標から{seen}秒の会話に切り替わる。"
        ));
    }
    Ok(Some(Event {
        heading: format!("{place}に到着"),
        start,
        seen,
        start_image: Some(save(a.dir, &frames[&start])?),
        evidence_image: save(a.dir, &frames[&seen])?,
        basis,
        screen_label: Some(place.to_owned()),
        ocr: record_ocr(&words, &[card, repeat, start, seen]),
    }))
}

fn order(e: &Event) -> Option<(&str, &str)> {
    if e.screen_label.is_some() {
        return None;
    }
    let before = ["の依頼を受ける", "の依頼を引き受ける", "の依頼を受注"]
        .into_iter()
        .find_map(|s| e.heading.strip_suffix(s))?;
    let item = before
        .rsplit("から")
        .next()?
        .rsplit(['が', 'は', 'に', 'を'])
        .next()?;
    if !(2..=20).contains(&item.chars().count()) {
        return None;
    }
    let (speaker, quote) = e.basis.split_once("が「")?;
    let quote = quote.split_once('」')?.0;
    let request = |s: &str| {
        s.contains(item)
            && ["お願い", "頼む", "頼み", "頼め", "ほしい", "欲しい"]
                .iter()
                .any(|w| s.contains(w))
    };
    (request(quote)
        && (2..=20).contains(&speaker.chars().count())
        && timed_lines(e.seen, &e.ocr)
            .any(|(t, s)| t == e.seen && s.split_whitespace().any(|word| word == speaker))
        && timed_lines(e.seen, &e.ocr).any(|(t, s)| t == e.seen && request(s)))
    .then_some((item, speaker))
}

// Use the complete title from the observation only if the banner repeats
// on two source frames. A flattened OCR row can also contain HUD objectives.
struct Receipt<'a> {
    event: &'a Event,
    title: &'a str,
    repeat: u64,
}

fn receipt<'a>(e: &'a Event, item: &str) -> Option<Receipt<'a>> {
    let (header, title) = e
        .basis
        .split('「')
        .skip(1)
        .filter_map(|quote| {
            let (header, title) = quote.split_once('」')?.0.split_once(char::is_whitespace)?;
            let title = title.trim();
            (matches!(
                header,
                "クエスト開始" | "クエスト受注" | "依頼受注" | "ミッション開始"
            ) && (2..=36).contains(&title.chars().count())
                && japanese(title))
            .then_some((header, title))
        })
        .next()?;
    let mut screens = BTreeMap::<u64, String>::new();
    let mut agreed = false;
    for (t, s) in timed_lines(e.seen, &e.ocr).filter(|(t, _)| t.abs_diff(e.seen) <= 3) {
        let screen = screens.entry(t).or_default();
        screen.push(' ');
        screen.push_str(s);
        agreed |= s.contains(item)
            && ["用意", "協力", "任せ", "引き受け", "届け", "集め"]
                .iter()
                .any(|v| s.contains(v));
    }
    let letters = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
    };
    let expected = letters(title);
    let displays = |s: &str| {
        let mut words = s.split_whitespace();
        if !words.any(|w| w == header) {
            return false;
        }
        let mut seen = String::new();
        for word in words {
            seen.push_str(&letters(word));
            if seen == expected {
                return true;
            }
            if !expected.starts_with(&seen) {
                break;
            }
        }
        false
    };
    if !agreed || !screens.get(&e.seen).is_some_and(|s| displays(s)) {
        return None;
    }
    let (&repeat, _) = screens.iter().find(|(t, s)| **t != e.seen && displays(s))?;
    Some(Receipt {
        event: e,
        title,
        repeat,
    })
}

fn nearby_receipt<'a>(events: &'a [Event], request: u64, item: &str) -> Option<Receipt<'a>> {
    let mut candidates = events
        .iter()
        .filter(|e| e.seen > request && e.seen - request <= 30)
        .filter_map(|e| receipt(e, item));
    let mut first = candidates.next()?;
    for candidate in candidates {
        if candidate.title != first.title {
            return None;
        }
        if candidate.event.seen < first.event.seen {
            first = candidate;
        }
    }
    Some(first)
}

fn independent_frames(receipt: &Receipt<'_>, video: VideoSource<'_>) -> Result<bool> {
    let frames = sample(video, vec![receipt.event.seen, receipt.repeat])?;
    Ok(frames
        .get(&receipt.event.seen)
        .zip(frames.get(&receipt.repeat))
        .is_some_and(|(a, b)| a.jpeg != b.jpeg))
}

fn dialogue_opening(
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
    floor: u64,
    seen: u64,
    speaker: &str,
) -> Result<Option<Frame>> {
    let mut frames = sample(video, (floor..=seen).collect())?;
    let mut dark_from = None;
    let mut entries = Vec::new();
    for (&t, frame) in &frames {
        if scene::Signal::measure(frame, None)?.dark {
            dark_from.get_or_insert(t);
        } else if let Some(start) = dark_from.take()
            && (1..=8).contains(&(t - start))
            && start > floor
        {
            entries.push(start);
        }
    }
    for start in entries {
        let Some(before) = frames.get(&(start - 1)) else {
            continue;
        };
        if picker(&ocr::read(&before.jpeg, a.ocr_command)?)
            && onset::same_request_dialogue(&frames, start, seen, speaker, a)?
        {
            return Ok(frames.remove(&start));
        }
    }
    Ok(None)
}

fn accepted_request(
    request: &Event,
    notice: &Event,
    item: &str,
    speaker: &str,
    title: &str,
) -> Event {
    Event {
        heading: format!("クエスト「{title}」受注（{item}）"),
        start: request.start,
        seen: notice.seen,
        start_image: request.start_image.clone(),
        evidence_image: notice.evidence_image.clone(),
        basis: format!(
            "{}秒の会話（{}）で{speaker}が「{item}」を頼み、{}秒の開始通知に「{title}」と表示。",
            request.seen, request.evidence_image, notice.seen
        ),
        screen_label: Some(title.to_owned()),
        ocr: format!("{}\n{}", request.ocr, notice.ocr),
    }
}

fn proof_key(e: &Event) -> (u64, String, String) {
    (e.seen, e.heading.clone(), e.evidence_image.clone())
}

fn coalesce_confirmed(events: &mut Vec<Event>, confirmed: &BTreeSet<(u64, String, String)>) {
    events.sort_by_key(|e| e.start);
    if confirmed.is_empty() {
        return;
    }
    let mut kept = BTreeSet::new();
    events.retain(|e| {
        let k = proof_key(e);
        !confirmed.contains(&k) || (e.screen_label.is_some() && kept.insert(k))
    });
}

pub(crate) fn confirm(
    events: &mut Vec<Event>,
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<()> {
    if !a.use_ocr {
        return Ok(());
    }
    let mut confirmed = BTreeSet::new();
    for i in 0..events.len() {
        let e = &events[i];
        let checked = if let Some(place) = arrival_claim(e) {
            confirm_arrival(place, e.seen, a, video)
        } else if let Some((item, speaker)) = order(e) {
            let Some(notice) = nearby_receipt(events, e.seen, item) else {
                continue;
            };
            match independent_frames(&notice, video) {
                Ok(true) => (),
                Ok(false) => continue,
                Err(err) => {
                    eprintln!(
                        "{}秒の依頼通知を再確認できません ({err})",
                        notice.event.seen
                    );
                    continue;
                }
            }
            let floor = events
                .iter()
                .filter(|n| {
                    n.seen < e.seen && (n.screen_label.is_some() || crate::editor::resumes_play(n))
                })
                .map(|n| n.seen)
                .max()
                .unwrap_or(0)
                .max(e.seen.saturating_sub(240));
            let mut event = accepted_request(e, notice.event, item, speaker, notice.title);
            if let Ok(Some(frame)) = dialogue_opening(a, video, floor, e.seen, speaker) {
                event.start = frame.second;
                event.start_image = Some(save(a.dir, &frame)?);
                event.basis.push_str(&format!(
                    "{}秒の移動選択後の暗転から、同じ依頼人との会話が続く。",
                    frame.second
                ));
            }
            Ok(Some(event))
        } else {
            continue;
        };
        match checked {
            Ok(Some(revised)) => {
                confirmed.insert(proof_key(&revised));
                events[i] = revised;
            }
            Ok(None) => (),
            Err(err) => eprintln!("{}秒の進行を再確認できません ({err})", e.seen),
        }
    }
    coalesce_confirmed(events, &confirmed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(t: u64, heading: &str, basis: &str, ocr: &str) -> Event {
        Event {
            start: t,
            seen: t,
            heading: heading.into(),
            basis: basis.into(),
            ocr: ocr.into(),
            start_image: Some(format!("frames/{t}.jpg")),
            evidence_image: format!("frames/{t}.jpg"),
            screen_label: None,
        }
    }

    #[test]
    fn a_destination_picker_needs_a_repeated_card_in_play() {
        let map = event(
            18,
            "水鳥の森へ移動",
            "地図に目的地を表示",
            "17 水鳥の森に向かう\n18 目的地を選択",
        );
        assert_eq!(arrival_claim(&map), Some("水鳥の森"));
        let mut words = BTreeMap::from([
            (19, "現在地：水鳥の森\n目的地を選択".into()),
            (20, "Area\n水鳥の森".into()),
            (21, "Area\n水鳥の森".into()),
            (26, "水鳥の森に向かう".into()),
            (27, "28".into()),
            (28, "ようやく着きましたね。".into()),
            (29, "ようやく着きましたね。".into()),
        ]);
        assert_eq!(field_entry(&words, 20, "水鳥の森"), (26, 28));
        words.insert(27, "別の目標が開始".into());
        assert_eq!(field_entry(&words, 20, "水鳥の森"), (20, 21));
        words.remove(&21);
        assert!(first_card(&words, "水鳥の森").is_none());
    }

    #[test]
    fn repeated_map_selections_follow_the_same_card_to_the_same_conversation() -> Result<()> {
        let source = BTreeMap::from([
            (8, "Area\n南の港".to_owned()),
            (9, "Area\n南の港".into()),
            (42, "南の港に向かう".into()),
            (43, "どこから来たのですか？".into()),
            (44, "どこから来たのですか？".into()),
        ]);
        for selected in [1, 6] {
            let result = arrival_times("南の港", selected, |range| {
                Ok(source.range(range).map(|(&t, v)| (t, v.clone())).collect())
            })?
            .unwrap();
            assert_eq!((result.card, result.start, result.seen), (8, 42, 43));
        }
        Ok(())
    }

    #[test]
    fn a_travel_unlock_or_unrelated_choice_does_not_hide_a_real_arrival() {
        for screen in [
            "北の谷に向かう ファストトラベル先が追加されました",
            "北の谷に向かう 武器を選択",
            "北地方 装備を選択 現在地：北の谷 北の谷に向かう",
        ] {
            let reached = event(8, "北の谷に到着", "現地に到着", screen);
            assert!(arrival_claim(&reached).is_none());
            assert!(!super::super::browsing::browsing_only(&reached));
        }
    }

    #[test]
    fn only_alternative_candidates_for_the_same_confirmed_frame_are_combined() {
        let reached = |start, seen| {
            let mut e = event(seen, "水鳥の森に到着", "現地のカード", "現在地：水鳥の森");
            e.start = start;
            e.screen_label = Some("水鳥の森".into());
            e
        };
        let papers = BTreeSet::from([proof_key(&reached(10, 12))]);
        let mut rows = vec![
            reached(11, 12),
            reached(10, 12),
            reached(15, 16),
            event(12, "門番と話す", "門番が話す", "門番"),
        ];
        coalesce_confirmed(&mut rows, &papers);
        assert_eq!(
            rows.iter().map(|e| e.start).collect::<Vec<_>>(),
            [10, 12, 15]
        );
    }

    #[test]
    fn a_spoken_request_and_named_receipt_have_to_agree_on_the_item() {
        let e = event(
            10,
            "村長から貝殻の依頼を受ける",
            "村長が「貝殻のことお願いね！」と話す。",
            "9 貝殻の採れる浜\n10 村長 貝殻のことお願いね！",
        );
        assert_eq!(order(&e), Some(("貝殻", "村長")));
        let receipt = |t, title: &str| {
            event(
                t,
                "村に戻る",
                &format!("画面に「クエスト開始 {title}」と表示。"),
                &format!(
                    "{} クエスト開始 {title}\n{t} クエスト開始 {title} 貝殻を用意しよう",
                    t - 1
                ),
            )
        };
        let notices = [receipt(22, "海辺の 宝物・2")];
        let proof = nearby_receipt(&notices, 10, "貝殻").unwrap();
        assert_eq!(
            (proof.event.seen, proof.repeat, proof.title),
            (22, 21, "海辺の 宝物・2")
        );
        assert!(nearby_receipt(&notices, 10, "羽根").is_none());
        let conflicting = [receipt(21, "海辺の宝物"), receipt(23, "浜の巡回")];
        assert!(nearby_receipt(&conflicting, 10, "貝殻").is_none());
        let journal = event(
            23,
            "依頼を確認",
            "画面に「クエスト開始 海辺の宝物」と表示。",
            "22 依頼一覧 海辺の宝物\n23 クエスト開始 海辺の宝物 貝殻を用意しよう",
        );
        assert!(super::receipt(&journal, "貝殻").is_none());
    }
}
