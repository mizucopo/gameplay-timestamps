//! Verify the two parts of a meeting-and-collection heading independently.
use std::{collections::BTreeSet, path::Path, sync::LazyLock};

use anyhow::Result;

use regex::Regex;

use crate::{
    analyze::{Analyzer, Event},
    editor,
    evidence::timed_lines,
    ocr, speech,
};

fn named_line<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let rest = line.trim().strip_prefix(name)?;
    (rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace() || "：:「『".contains(c)))
        .then(|| rest.trim())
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
    [e.seen.checked_sub(1), e.seen.checked_add(1)]
        .into_iter()
        .flatten()
        .find(|&t| labeled(t))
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

fn counter(line: &str, item: &str) -> Option<(u32, u32)> {
    static FRACTION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"([0-9]+)\s*[/／]\s*([0-9]+)").unwrap());
    let (_, tail) = line.split_once(item)?;
    if !tail.contains("回収") && !tail.contains("入手") {
        return None;
    }
    let count = FRACTION.captures(tail)?;
    Some((count[1].parse().ok()?, count[2].parse().ok()?))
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

fn earned(e: &Event, item: &str) -> bool {
    let actual = |words: &str| {
        words.split_once(item).is_some_and(|(before, after)| {
            let after = after.trim_start_matches(['「', '」', '『', '』', '：', ':', ' ']);
            [
                "を回収した",
                "を回収しました",
                "回収完了",
                "を入手した",
                "を入手しました",
                "を獲得した",
                "を受け取った",
                "を拾い上げ",
            ]
            .iter()
            .any(|w| after.starts_with(w))
                || ["取得通知", "入手通知", "獲得演出"].iter().any(|word| {
                    before
                        .split(['、', '。', '\n'])
                        .next_back()
                        .is_some_and(|part| part.contains(word))
                        || after.starts_with(&format!("の{word}"))
                })
        })
    };
    actual(&e.basis) || timed_lines(e.seen, &e.ocr).any(|(t, words)| t == e.seen && actual(words))
}

fn self_introduction(e: &Event) -> Option<(&str, &str)> {
    let (name, _) = e
        .heading
        .split_once("との対話")
        .or_else(|| e.heading.split_once("との会話"))?;
    named_pair(e, name)?;
    for (t, line) in timed_lines(e.seen, &e.ocr) {
        if t != e.seen {
            continue;
        }
        // A subtitle can be the next line beneath its speaker label.
        let words = named_line(line, name)
            .unwrap_or(line)
            .trim_matches(['「', '」', '『', '』', '。', '！', '!']);
        let Some(before) = ["です", "だ", "と申します", "といいます"]
            .iter()
            .find_map(|end| words.strip_suffix(end))
            .and_then(|s| s.strip_suffix(name))
        else {
            continue;
        };
        if ["私は", "僕は", "俺は", "名前は", "名は"]
            .iter()
            .any(|s| before.ends_with(s))
            || before.ends_with('の')
                && ["を任され", "を務め", "を預か", "に仕え", "に所属"]
                    .iter()
                    .any(|s| before.contains(s))
        {
            return Some((name, words));
        }
    }
    None
}

fn subtitle<'a>(lines: impl Iterator<Item = &'a str>, name: &str) -> Option<&'a str> {
    let mut lines = lines.map(str::trim).peekable();
    while let Some(line) = lines.next() {
        let Some(rest) = named_line(line, name) else {
            continue;
        };
        let words = if rest.is_empty() {
            lines.peek().copied().unwrap_or_default()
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

fn different_speaker<'a>(lines: impl Iterator<Item = &'a str>, name: &str) -> bool {
    let mut prior = "";
    for text in lines.map(str::trim) {
        if (2..=16).contains(&prior.chars().count())
            && prior.chars().all(char::is_alphabetic)
            && prior != name
            && text.chars().any(|c| ('ぁ'..='ん').contains(&c))
        {
            return true;
        }
        prior = text;
    }
    false
}

pub(crate) fn qualify(events: &mut Vec<Event>, a: &Analyzer<'_>, video: &Path) -> Result<()> {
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
            if different_speaker(text.lines(), name) {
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
    let mut meetings = Vec::new();
    for e in &mut *events {
        if e.screen_label.is_some() {
            continue;
        }
        if let Some((name, words)) = self_introduction(e) {
            let heading = format!("{name}が名乗る");
            let basis = format!(
                "{}秒の話者欄「{name}」と本人の台詞「{words}」を確認",
                e.seen
            );
            e.screen_label = Some(name.to_owned());
            e.heading = heading;
            e.basis = basis;
            continue;
        }
        let Some((name, item)) = collection(&e.heading) else {
            continue;
        };
        if named_pair(e, name).is_none()
            || earned(e, item)
            || observed_counter(e, item).is_some_and(|(_, changed)| changed)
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
        if earned(e, item) {
            if named_pair(e, name).is_none() {
                e.heading = format!("{item}を回収");
            }
            return true;
        }
        if let Some(((done, total), changed)) = observed_counter(e, item) {
            if changed {
                if named_pair(e, name).is_none() {
                    e.heading = format!("{item}の回収が{done}/{total}に進む");
                }
                return true;
            }
            if done < total
                && timed_lines(e.seen, &e.ocr)
                    .filter(|(t, _)| *t == e.seen)
                    .all(|(_, line)| {
                        let line = line.trim();
                        line.is_empty()
                            || line.split_once(item).is_some_and(|(prefix, _)| {
                                let prefix = prefix.trim().trim_end_matches('ー');
                                prefix.is_empty() || prefix == format!("{name}に話しかける")
                            })
                    })
                && timed_lines(e.seen, &e.ocr).any(|(t, line)| {
                    t.abs_diff(e.seen) == 1 && counter(line, item) == Some((done, total))
                })
            {
                return false;
            }
        }
        // A different speaker's labeled subtitle does not establish this
        // nominated meeting. An ambiguous frame leaves the observation intact.
        let proof = timed_lines(e.seen, &e.ocr)
            .filter(|(t, _)| *t == e.seen)
            .map(|(_, s)| s);
        !(speech::supplied_proof(e) && different_speaker(proof, name))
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
            "19 水夫\n19 船を出すぞ",
        );
        mistaken.start = 3;
        mistaken.evidence_image = "frames/speech-00000019.jpg".into();
        let mut rows = vec![
            mistaken,
            row(10, heading, "船長が対話している", "10 船長\n11 船長"),
            row(
                25,
                heading,
                "表示された通行札の目標、船長との会話",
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
                (30, "通行札を回収"),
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
        assert_eq!(rows[0].heading, "ハルが名乗る");
        assert_eq!(rows[1].heading, "ハルとの会話");
        assert_eq!(rows[1].screen_label, None);
    }
}
