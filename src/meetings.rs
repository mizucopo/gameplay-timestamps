//! Verify the two parts of a meeting-and-collection heading independently.
use std::{collections::BTreeSet, sync::LazyLock};

use anyhow::Result;
use regex::Regex;

use crate::media::VideoSource;
use crate::{
    analyze::{Analyzer, Event},
    editor,
    evidence::timed_lines,
    ocr, speech,
};

const LABEL_MARKS: [char; 4] = ['：', ':', '「', '『'];
const SELF_REFERENCE: [&str; 5] = ["私は", "僕は", "俺は", "名前は", "名は"];

fn label_separator(c: char) -> bool {
    c.is_whitespace() || LABEL_MARKS.contains(&c)
}

fn named_line<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let rest = line.trim().strip_prefix(name)?;
    (rest.is_empty() || rest.starts_with(label_separator))
        .then(|| rest.trim().trim_start_matches(['：', ':']).trim_start())
}

fn adjacent_seconds(second: u64) -> impl Iterator<Item = u64> {
    [second.checked_sub(1), second.checked_add(1)]
        .into_iter()
        .flatten()
}

// Two consecutive speaker captions distinguish an actual conversation from
// an instruction to talk to somebody or a mention in somebody else's speech.
fn named_pair(e: &Event, name: &str) -> Option<u64> {
    let labeled = |t| {
        timed_lines(e.seen, &e.ocr)
            .any(|(second, line)| second == t && named_line(line, name).is_some())
    };
    if name.is_empty() || !editor::conversation(e) || !e.basis.contains(name) || !labeled(e.seen) {
        return None;
    }
    adjacent_seconds(e.seen).find(|&t| labeled(t))
}

fn collection(heading: &str) -> Option<(&str, &str)> {
    let (name, tail) = heading
        .split_once("に会って")
        .or_else(|| heading.split_once("と会って"))?;
    let item = tail.trim_start_matches(['、', ' ']);
    let item = [
        "の回収",
        "を回収する",
        "を回収",
        "の入手",
        "を入手する",
        "を入手",
    ]
    .iter()
    .find_map(|suffix| item.strip_suffix(suffix))?;
    (!name.is_empty() && !item.is_empty()).then_some((name, item))
}

fn counter_after_item(tail: &str) -> Option<((u32, u32), &str)> {
    static FRACTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*(?:を(?:回収|入手)する|の(?:回収|入手))\s*[（(［\[]?\s*([0-9]+)\s*[/／]\s*([0-9]+)\s*[)）］\]]?").unwrap()
    });
    let count = FRACTION.captures(tail)?;
    Some((
        (count[1].parse().ok()?, count[2].parse().ok()?),
        &tail[count.get(0)?.end()..],
    ))
}

fn counter(line: &str, item: &str) -> Option<(u32, u32)> {
    let (_, tail) = line.split_once(item)?;
    counter_after_item(tail).map(|(value, _)| value)
}

fn observed_counter(e: &Event, item: &str) -> Option<((u32, u32), bool)> {
    let current = timed_lines(e.seen, &e.ocr)
        .find_map(|(t, line)| (t == e.seen).then(|| counter(line, item)).flatten())?;
    let changed = timed_lines(e.seen, &e.ocr).any(|(t, line)| {
        t < e.seen
            && e.seen - t <= 2
            && counter(line, item)
                .is_some_and(|(done, total)| total == current.1 && done < current.0)
    });
    Some((current, changed))
}

// Only an unchanged, incomplete counter is evidence of a standing objective.
// Other statements about the same item can be an acquisition in any wording.
fn standing_goal(e: &Event, name: &str, item: &str) -> bool {
    let Some(((done, total), false)) = observed_counter(e, item) else {
        return false;
    };
    let talk = format!("{name}に話しかける");
    let only_goal = |line: &str| {
        line.split_once(item).is_some_and(|(prefix, tail)| {
            let prefix = prefix.trim().trim_end_matches('ー');
            (prefix.is_empty() || prefix == talk)
                && counter_after_item(tail)
                    .is_some_and(|(value, rest)| value == (done, total) && rest.trim().is_empty())
        })
    };
    done < total
        && proof_lines(e, e.seen).all(only_goal)
        && timed_lines(e.seen, &e.ocr).any(|(t, line)| t.abs_diff(e.seen) == 1 && only_goal(line))
}

fn proof_lines(e: &Event, second: u64) -> impl Iterator<Item = &str> {
    timed_lines(e.seen, &e.ocr)
        .filter(move |(t, _)| *t == second)
        .map(|(_, line)| line.trim())
        .filter(|s| !s.is_empty())
}

fn separate_item_evidence(e: &Event, item: &str) -> bool {
    // An item mentioned outside the counter may be a real pickup; the
    // conversation alone cannot disprove it. Keep its original wording/proof.
    e.basis
        .split(['。', '、', '\n'])
        .chain(proof_lines(e, e.seen))
        .any(|line| {
            line.match_indices(item)
                .any(|(i, _)| counter_after_item(&line[i + item.len()..]).is_none())
        })
}

fn introduction_subject(words: &str) -> Option<&str> {
    let words = words.trim_matches(['「', '」', '『', '』', '。', '！', '!']);
    ["です", "だ", "と申します", "といいます"]
        .iter()
        .find_map(|end| words.strip_suffix(end))
}

fn first_person_name(subject: &str, name: &str) -> bool {
    subject
        .strip_suffix(name)
        .is_some_and(|prefix| SELF_REFERENCE.contains(&prefix.trim()))
}

enum Support {
    SelfIntroduction,
    RepeatedDialogue(u64),
}

fn confirmed_dialogue(e: &Event) -> Option<(&str, &str, Support)> {
    let (name, _) = e
        .heading
        .split_once("との対話")
        .or_else(|| e.heading.split_once("との会話"))?;
    named_pair(e, name)?;
    let words = subtitle(proof_lines(e, e.seen), name)?;
    let subject = introduction_subject(words)?;
    if first_person_name(subject, name) {
        return Some((name, words, Support::SelfIntroduction));
    }
    let before = subject.strip_suffix(name)?;
    let role = before.ends_with('の')
        && ["を任され", "を務め", "を預か", "に仕え", "に所属"]
            .iter()
            .any(|s| before.contains(s));
    if !role {
        return None;
    }
    // A description of a role can refer to someone else. Repeated, matching
    // labels and lines confirm the conversation, without claiming who is
    // being introduced.
    let second =
        adjacent_seconds(e.seen).find(|&t| subtitle(proof_lines(e, t), name) == Some(words))?;
    Some((name, words, Support::RepeatedDialogue(second)))
}

fn possible_label(s: &str) -> bool {
    (2..=16).contains(&s.chars().count())
        && s.chars()
            .all(|c| matches!(c,'ァ'..='ヺ'|'ー'|'一'..='龯') || c.is_ascii_alphabetic())
}

// After a bare label, a colon or quote explicitly identifies a new speaker.
// OCR also inserts spaces within a sentence. A space alone cannot detach it
// from its label, but a separate first-person introduction can.
fn begins_with_label(line: &str, name: &str) -> bool {
    let Some(at) = line.find(label_separator) else {
        return false;
    };
    let (prefix, rest) = line.split_at(at);
    let rest = rest.trim_start();
    !prefix.is_empty()
        && (rest.starts_with(LABEL_MARKS)
            || introduction_subject(rest).is_some_and(|subject| {
                first_person_name(subject, name) || first_person_name(subject, prefix)
            }))
}

pub(crate) fn subtitle<'a>(lines: impl Iterator<Item = &'a str>, name: &str) -> Option<&'a str> {
    let mut lines = lines.map(str::trim).peekable();
    while let Some(line) = lines.next() {
        let Some(rest) = named_line(line, name) else {
            continue;
        };
        let words = if rest.is_empty() {
            let next = lines.peek().copied().unwrap_or_default();
            if begins_with_label(next, name) {
                continue;
            }
            next
        } else {
            rest
        };
        if words.chars().filter(|c| c.is_alphanumeric()).count() >= 4
            && words.chars().any(|c| ('ぁ'..='ん').contains(&c))
        {
            return Some(words);
        }
    }
    None
}

// A free-standing Japanese sentence fragment is not a speaker label. When
// rejecting a nomination, the same alternative label must recur on a second frame.
fn other_label<'a>(mut lines: impl Iterator<Item = &'a str>, name: &str) -> Option<&'a str> {
    let label = lines.next()?.trim();
    let words = lines.next()?.trim();
    (possible_label(label) && label != name && words.chars().any(|c| ('ぁ'..='ん').contains(&c)))
        .then_some(label)
}

pub(crate) fn qualify(
    events: &mut Vec<Event>,
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<()> {
    // A speaker label can appear before the lettering of the first line finishes.
    let cuts: BTreeSet<_> = events.iter().map(|e| e.seen).collect();
    qualify_with(events, |e, name| {
        if !a.use_ocr {
            return Ok(None);
        }
        let begin = e.seen.saturating_add(1);
        let end = e.seen.saturating_add(5).min(
            cuts.range(begin..)
                .next()
                .copied()
                .unwrap_or(u64::MAX)
                .saturating_sub(1),
        );
        for (second, frame) in speech::frames::sample(video, (begin..=end).collect())? {
            let Ok(text) = ocr::read(&frame.jpeg, a.ocr_command) else {
                break;
            };
            if let Some(words) = subtitle(text.lines(), name) {
                let proof = speech::save_replacement(a.dir, e, &frame)?;
                return Ok(Some((second, words.to_owned(), proof)));
            }
            if other_label(text.lines(), name).is_some() {
                break;
            }
        }
        Ok(None)
    })
}

fn qualify_with(
    events: &mut Vec<Event>,
    mut next_line: impl FnMut(&Event, &str) -> Result<Option<(u64, String, String)>>,
) -> Result<()> {
    let goals: Vec<_> = events
        .iter()
        .filter_map(|e| {
            let (name, item) = collection(&e.heading)?;
            standing_goal(e, name, item).then(|| (e.seen, name.to_owned(), item.to_owned()))
        })
        .collect();
    let mut meetings = Vec::new();
    for e in &mut *events {
        if e.screen_label.is_some() {
            continue;
        }
        if let Some((name, words, support)) = confirmed_dialogue(e) {
            // Naming oneself corroborates the conversation, not the outcome of
            // another action in the same heading (for example receiving a gift).
            let plain_meeting = ["との会話", "との対話"]
                .iter()
                .any(|suffix| e.heading.strip_suffix(suffix) == Some(name));
            let heading = (matches!(support, Support::SelfIntroduction) && plain_meeting)
                .then(|| format!("{name}が名乗る"));
            let basis = match support {
                Support::SelfIntroduction => format!(
                    "{}秒の話者欄「{name}」と本人の台詞「{words}」を確認",
                    e.seen
                ),
                Support::RepeatedDialogue(t) => format!(
                    "{}秒と{t}秒の両方で同じ話者欄「{name}」と台詞「{words}」を確認",
                    e.seen
                ),
            };
            e.screen_label = Some(name.to_owned());
            if let Some(heading) = heading {
                e.heading = heading;
            }
            e.basis.push_str(&format!("。{basis}"));
            continue;
        }
        let Some((name, item)) = collection(&e.heading) else {
            continue;
        };
        if named_pair(e, name).is_none()
            || !goals
                .iter()
                .any(|(t, who, goal)| t.abs_diff(e.seen) <= 180 && who == name && goal == item)
            || e.basis.contains(item)
            || proof_lines(e, e.seen).any(|text| text.contains(item))
        {
            continue;
        }
        let lines = timed_lines(e.seen, &e.ocr)
            .filter(|(t, _)| *t == e.seen)
            .map(|(_, words)| words);
        let (proof, words, image) = if let Some(words) = subtitle(lines, name) {
            (e.seen, words.to_owned(), e.evidence_image.clone())
        } else if let Some(later) = next_line(e, name)? {
            later
        } else {
            continue;
        };
        meetings.push((e.seen, name.to_owned(), item.to_owned()));
        if !timed_lines(e.seen, &e.ocr)
            .any(|(t, line)| t == e.start && named_line(line, name).is_some())
        {
            e.start = e.seen;
            e.start_image = Some(e.evidence_image.clone());
        }
        if proof != e.seen {
            let mut ocr: Vec<_> = timed_lines(e.seen, &e.ocr)
                .map(|(t, s)| format!("{t} {s}"))
                .collect();
            ocr.push(format!("{proof} {name}\n{proof} {words}"));
            e.ocr = ocr.join("\n");
        }
        e.basis = format!(
            "{}秒の話者欄と{proof}秒の同じ話者「{name}」の台詞「{words}」を確認",
            e.seen
        );
        e.seen = proof;
        e.evidence_image = image;
        e.screen_label = Some(name.to_owned());
        e.heading = format!("{name}との会話");
    }
    events.retain_mut(|e| {
        if e.screen_label.is_some() {
            return true;
        }
        let Some((name, item)) = collection(&e.heading) else {
            return true;
        };
        let local = meetings
            .iter()
            .any(|(t, who, goal)| t.abs_diff(e.seen) <= 180 && who == name && goal == item);
        if !local {
            return true;
        }
        // A single readable label suffices to keep a possible encounter, even
        // when the stronger evidence needed to rename it is missing.
        if proof_lines(e, e.seen).any(|line| named_line(line, name).is_some())
            || separate_item_evidence(e, item)
        {
            return true;
        }
        if let Some(((done, total), true)) = observed_counter(e, item) {
            e.heading = format!("{item}の回収が{done}/{total}に進む");
            return true;
        }
        if standing_goal(e, name, item) {
            return false;
        }
        let Some(other) = other_label(proof_lines(e, e.seen), name) else {
            return true;
        };
        !(speech::supplied_proof(e)
            && adjacent_seconds(e.seen)
                .any(|t| other_label(proof_lines(e, t), name) == Some(other)))
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(t: u64, heading: &str, basis: &str, text: &str) -> Event {
        Event {
            start: t,
            seen: t,
            heading: heading.into(),
            basis: basis.into(),
            start_image: Some(format!("frames/{t:08}.jpg")),
            evidence_image: format!("frames/{t:08}.jpg"),
            screen_label: None,
            ocr: text.into(),
        }
    }

    #[test]
    fn the_meeting_and_a_real_collection_survive_an_unrelated_hud_goal() {
        let heading = "船長に会って通行札の回収";
        let mut mistaken = row(
            19,
            heading,
            "船長の台詞「船は無事か？」",
            "19 水夫\n19 船を出すぞ\n20 水夫\n20 船を出すぞ",
        );
        mistaken.start = 3;
        mistaken.evidence_image = "frames/speech-00000019.jpg".into();
        let mut rows = vec![
            mistaken,
            row(10, heading, "船長が対話している", "10 船長\n11 船長"),
            row(
                25,
                heading,
                "画面に「通行札を回収する（2/3）」と表示、船長との会話",
                "25 通行札を回収する（2/3）\n26 通行札を回収する（2/3）",
            ),
            row(
                30,
                heading,
                "画面に通行札を入手したと表示",
                "30 通行札を入手した",
            ),
            row(
                38,
                heading,
                "回収数の表示",
                "37 通行札を回収する（2/3）\n38 通行札を回収する（3/3）",
            ),
            row(
                43,
                "漁師が橋の修理を頼む",
                "漁師が修理を依頼する発言",
                "43 通行札を回収する（2/3）\n43 漁師 橋を直せるか？",
            ),
        ];
        qualify_with(&mut rows, |_, _| {
            Ok(Some((
                13,
                "よく来てくれた".into(),
                "frames/00000013.jpg".into(),
            )))
        })
        .unwrap();
        assert_eq!(rows[0].seen, 13);
        assert_eq!(
            rows.iter()
                .map(|e| (e.start, e.heading.as_str()))
                .collect::<Vec<_>>(),
            [
                (10, "船長との会話"),
                (30, heading),
                (38, "通行札の回収が3/3に進む"),
                (43, "漁師が橋の修理を頼む")
            ]
        );
        assert_eq!(rows[0].screen_label.as_deref(), Some("船長"));
    }

    #[test]
    fn a_speakers_own_introduction_is_distinct_from_mentioning_someone() {
        let mut rows = vec![
            row(
                10,
                "ハルとの対話と港の説明",
                "ハルの台詞が出る",
                "10 ハル 港を任された船長のハルです。\n11 ハル 港を任された船長のハルです。",
            ),
            row(
                30,
                "ハルとの会話",
                "ハルの台詞が出る",
                "30 ハル あれは偽物のハルだ。\n31 ハル あれは偽物のハルだ。",
            ),
        ];
        qualify_with(&mut rows, |_, _| Ok(None)).unwrap();
        assert_eq!(rows[0].heading, "ハルとの対話と港の説明");
        assert!(rows[0].basis.contains("10秒と11秒の両方"));
        assert_eq!(rows[0].screen_label.as_deref(), Some("ハル"));
        assert_eq!(rows[1].heading, "ハルとの会話");
        assert_eq!(rows[1].screen_label, None);
    }

    #[test]
    fn a_pickup_in_the_speakers_scene_survives_a_nearby_standing_objective() {
        let heading = "船長に会って通行札を入手";
        let received = "20 船長 よく戻った！\n20 通行札を手に入れた！\n21 船長";
        let mixed = "27 通行札を回収する（2/3） 通行札を手に入れた！\n28 通行札を回収する（2/3）";
        let mut rows = vec![
            row(10, heading, "船長が話す", "10 船長 よく来たね\n11 船長"),
            row(20, heading, "船長が話す", received),
            row(
                25,
                heading,
                "「通行札を回収する（2/3）」と表示",
                "25 通行札を回収する（2/3）\n26 通行札を回収する（2/3）",
            ),
            row(27, heading, "目的と取得通知が出ている", mixed),
        ];
        qualify_with(&mut rows, |_, _| Ok(None)).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].heading, "船長との会話");
        assert_eq!(
            (rows[1].heading.as_str(), rows[1].ocr.as_str()),
            (heading, received)
        );
        assert_eq!(
            (rows[2].heading.as_str(), rows[2].ocr.as_str()),
            (heading, mixed)
        );
    }

    #[test]
    fn a_speakers_single_label_and_wrapped_dialogue_keep_the_audio_nomination() {
        let heading = "船長に会って通行札の回収";
        let words = "19 船長\n19 ここへ来た理由は\n19 教えてくれるか";
        let mut spoken = row(19, heading, "船長の台詞", words);
        spoken.evidence_image = "frames/speech-00000019.jpg".into();
        let mut rows = vec![
            row(10, heading, "船長が話す", "10 船長 よく来たね\n11 船長"),
            spoken,
            row(
                25,
                heading,
                "「通行札を回収する（2/3）」と表示",
                "25 通行札を回収する（2/3）\n26 通行札を回収する（2/3）",
            ),
        ];
        qualify_with(&mut rows, |_, _| Ok(None)).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].heading, "船長との会話");
        assert_eq!(
            (
                rows[1].start,
                rows[1].heading.as_str(),
                rows[1].ocr.as_str()
            ),
            (19, heading, words)
        );
    }

    #[test]
    fn an_introduction_belongs_to_its_own_speaker_and_preserves_a_gift() {
        let gift = "ハルとの会話で王冠を受け取る";
        let mut rows = vec![
            row(
                10,
                "ハルとの会話",
                "ハルの台詞",
                "10 ハル こんにちは\n10 役者 私はハルです。\n11 ハル おいで",
            ),
            row(
                20,
                "ハルとの会話",
                "ハルの台詞",
                "20 ハル\n20 役者 私はハルです。\n21 ハル おいで",
            ),
            row(
                30,
                gift,
                "ハルの台詞と王冠の取得通知",
                "30 ハル\n30 私はハルです。\n30 王冠を手に入れた！\n31 ハル",
            ),
            row(
                40,
                "ハルとの会話",
                "ハルの台詞",
                "40 ハル 私はハルです。\n41 ハル",
            ),
        ];
        qualify_with(&mut rows, |_, _| Ok(None)).unwrap();
        for e in &rows[..2] {
            assert_eq!(
                (
                    e.heading.as_str(),
                    e.basis.as_str(),
                    e.screen_label.as_deref()
                ),
                ("ハルとの会話", "ハルの台詞", None)
            );
        }
        assert_eq!(rows[2].heading, gift);
        assert!(rows[2].basis.contains("王冠の取得通知"));
        assert_eq!(rows[2].screen_label.as_deref(), Some("ハル"));
        assert_eq!(rows[3].heading, "ハルが名乗る");
    }

    #[test]
    fn a_second_speaker_label_starts_a_new_utterance() {
        for other in ["役者", "ユウ", "ゆう", "王"] {
            for separator in ["：", ":", "「", "『", "　", " "] {
                let ocr = format!("10 ハル\n10 {other}{separator}私はハルです。\n11 ハル おいで");
                let mut rows = vec![row(10, "ハルとの会話", "ハルの台詞", &ocr)];
                qualify_with(&mut rows, |_, _| Ok(None)).unwrap();
                assert_eq!(rows[0].heading, "ハルとの会話", "{ocr}");
                assert_eq!(rows[0].screen_label, None, "{ocr}");
            }
        }
        for words in [
            "ハル：私はハルです。",
            "ハル「私はハルです。」",
            "ハル\n10 私は ハルです。",
        ] {
            let mut rows = vec![row(
                10,
                "ハルとの会話",
                "ハルの台詞",
                &format!("10 {words}\n11 ハル おいで"),
            )];
            qualify_with(&mut rows, |_, _| Ok(None)).unwrap();
            assert_eq!(rows[0].heading, "ハルが名乗る", "{words}");
        }
    }

    #[test]
    fn spaces_between_ocr_words_preserve_the_named_caption() {
        assert_eq!(
            subtitle(["ハル", "よく 戻ってきたな"].into_iter(), "ハル"),
            Some("よく 戻ってきたな")
        );
        assert_eq!(
            subtitle(["ハル", "でも 私は心配です。"].into_iter(), "ハル"),
            Some("でも 私は心配です。")
        );
        let words = "港を任された 船長のハルです。";
        assert_eq!(subtitle(["ハル", words].into_iter(), "ハル"), Some(words));
    }

    #[test]
    fn a_role_needs_the_same_named_dialogue_on_consecutive_frames() {
        let words = "港を任された 船長のハルです。";
        let mut rows = vec![
            row(
                10,
                "ハルとの会話",
                "ハルの台詞",
                "9 ハル おいで\n10 ハル\n10 ミオ あの人が港を任された船長のハルです。\n11 ミオ あの人が港を任された船長のハルです。",
            ),
            row(
                20,
                "ハルとの会話",
                "ハルの台詞",
                &format!("20 ハル\n20 {words}\n21 ハル"),
            ),
            row(
                30,
                "ハルとの会話",
                "ハルの台詞",
                &format!("30 ハル\n30 {words}\n31 ハル\n31 {words}"),
            ),
        ];
        qualify_with(&mut rows, |_, _| Ok(None)).unwrap();
        for event in &rows[..2] {
            assert_eq!(event.heading, "ハルとの会話");
            assert_eq!(event.screen_label, None);
            assert_eq!(event.basis, "ハルの台詞");
        }
        assert_eq!(rows[2].heading, "ハルとの会話");
        assert_eq!(rows[2].screen_label.as_deref(), Some("ハル"));
        assert!(rows[2].basis.contains("30秒と31秒の両方"));
        assert!(rows[2].basis.contains(words));
    }
}
