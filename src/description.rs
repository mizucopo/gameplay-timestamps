//! Write a pasteable description and keep every confirmed item when it overflows.
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::ops::Bound::{Excluded, Included};
use std::path::Path;

use anyhow::Result;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthChar;

use crate::{analyze::Event, clock, editor, notice, onset, speech};

const LIMIT: usize = 5000;
const REPORT_WINDOW: u64 = 180;

// YouTube's Japanese Studio help expresses its limit in half-width characters.
// Count line endings and keep a UTF-16 unit even for a zero-width character.
fn text_cost(text: &str) -> usize {
    text.chars()
        .map(|c| match c {
            '<' | '>' => 2,
            _ => c.width_cjk().unwrap_or(1).max(c.len_utf16()),
        })
        .sum()
}

fn line_cost(event: &Event) -> usize {
    clock(event.start).len() + 2 + text_cost(&event.heading)
}

fn shorten(event: &Event, line_limit: usize) -> String {
    let mut remaining = line_limit - clock(event.start).len() - 2 - text_cost("…");
    let mut title = String::new();
    for part in event.heading.graphemes(true).take(36) {
        let cost = text_cost(part);
        if cost > remaining {
            break;
        }
        title.push_str(part);
        remaining -= cost;
    }
    if title.is_empty() {
        return "場面の記録".to_owned();
    }
    title.push('…');
    title
}

fn write_pair<'a>(
    dir: &Path,
    suffix: &str,
    events: impl IntoIterator<Item = &'a Event>,
) -> Result<()> {
    let mut text = BufWriter::new(File::create(dir.join(format!("timestamps{suffix}.txt")))?);
    let mut evidence = BufWriter::new(File::create(dir.join(format!("evidence{suffix}.jsonl")))?);
    for event in events {
        writeln!(text, "{} {}", clock(event.start), event.heading)?;
        serde_json::to_writer(&mut evidence, event)?;
        writeln!(evidence)?;
    }
    text.flush()?;
    evidence.flush()?;
    Ok(())
}

// A return objective can be visible during travel or while talking to another
// character. Give the chapter to the ensuing exchange with the named recipient.
fn report_recipient(word: &str) -> Option<&str> {
    let (name, command) = word
        .split_once("に報告")
        .or_else(|| word.split_once("へ報告"))?;
    (matches!(command, "する" | "せよ" | "しよう")
        && (1..=24).contains(&name.chars().count())
        && name.chars().all(char::is_alphabetic))
    .then_some(name)
}

fn letters(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).collect()
}

// The speaker label may share a line with the subtitle or occupy the
// previous line of the same frame. A mention inside a subtitle is no label.
fn speaker_lines<'a>(event: &'a Event, name: &'a str) -> impl Iterator<Item = (u64, &'a str)> {
    let mut after_label = None;
    crate::evidence::timed_lines(event.seen, &event.ocr).filter_map(move |(second, text)| {
        let after = after_label.take() == Some(second);
        let line = text.trim();
        if let Some(rest) = line.strip_prefix(name) {
            if rest.is_empty() {
                after_label = Some(second);
                return None;
            }
            if rest.starts_with(|c: char| c.is_whitespace() || "「『：:".contains(c)) {
                return Some((second, rest));
            }
        }
        after.then_some((second, line))
    })
}

fn witnessed_reply(event: &Event, recipient: &str) -> Option<u64> {
    if !editor::conversation(event)
        || !event.basis.contains(recipient)
        || !["報告", "確認", "感謝", "礼を", "お礼", "渡す", "受け取"]
            .iter()
            .any(|word| event.heading.contains(word))
    {
        return None;
    }
    let mut quotes = Vec::new();
    let mut attributed = false;
    let mut clauses = event.basis.split(['「', '」', '『', '』']);
    while let (Some(lead), Some(quote)) = (clauses.next(), clauses.next()) {
        if !lead.trim().is_empty() {
            attributed = lead
                .rsplit(['、', '。', '\n'])
                .next()
                .is_some_and(|s| s.contains(recipient));
        }
        if attributed {
            let words = letters(quote);
            if words.chars().count() >= 2 {
                quotes.push(words);
            }
        }
    }
    // The speaker portrait can appear a frame before the line begins. Keep
    // the original proof when it shows the words, otherwise seek the adjacent
    // frame that actually supports the observation's quoted utterance.
    [
        event.seen,
        event.seen.saturating_sub(1),
        event.seen.saturating_add(1),
    ]
    .into_iter()
    .filter(|&second| second >= event.start)
    .find(|&second| {
        speaker_lines(event, recipient).any(|(t, words)| {
            let reading = letters(words);
            t == second
                && reading.chars().count() >= if second == event.seen { 2 } else { 4 }
                && (quotes
                    .iter()
                    .any(|q| q.contains(&reading) || reading.contains(q))
                    || second == event.seen
                        && quotes.is_empty()
                        && words.contains(['。', '？', '！', '?', '!']))
        })
    })
}

fn quest_offer(event: &Event) -> bool {
    if event
        .heading
        .strip_prefix("依頼「")
        .and_then(|s| s.strip_suffix('」'))
        .is_some_and(|name| Some(name) == event.screen_label.as_deref())
    {
        return true;
    }
    // Some cards show the quest name and requester together above the
    // objective and reward, without a separate "quest started" banner.
    let Some((name, client)) = event.heading.split_once("依頼人") else {
        return false;
    };
    let screen = crate::dictionary::Evidence::new(event.seen, &event.ocr, "").ocr;
    !name.trim().is_empty()
        && !client.trim_matches([' ', '：', ':']).is_empty()
        && screen.contains(&event.heading)
        && screen.contains("達成条件")
        && screen.contains("報酬")
        && !["依頼一覧", "クエスト一覧", "受注済", "受注中", "達成済"]
            .iter()
            .any(|word| screen.contains(word) || event.basis.contains(word))
        && (screen.contains("受注")
            || ["受け取れ", "受けられ", "受注", "引き受け"]
                .iter()
                .any(|word| event.basis.contains(word)))
}

fn quest_chapter_proofs(events: &[Event]) -> Vec<Option<u64>> {
    let mut proofs = vec![None; events.len()];
    let mut changes = BTreeSet::new();
    let mut sightings: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    for (i, event) in events.iter().enumerate() {
        if quest_offer(event) || notice::confirmed_notice(event).is_some() {
            proofs[i] = Some(event.seen);
            changes.insert(event.seen);
        }
        // OCR can come from well after the start that a viewer seeks to.
        for (second, line) in crate::evidence::timed_lines(event.seen, &event.ocr) {
            for name in line
                .split(|c: char| c.is_whitespace() || "「」『』：:、。！？（）()".contains(c))
                .filter_map(report_recipient)
            {
                sightings.entry(name).or_default().push(second);
            }
        }
    }
    if sightings.is_empty() {
        return proofs;
    }
    let mut by_seen: Vec<_> = events.iter().enumerate().collect();
    by_seen.sort_unstable_by_key(|(_, event)| event.seen);
    for (recipient, mut times) in sightings {
        times.sort_unstable();
        // One continuing objective can be visible in many observations.
        // A fresh showing after another quest stage may be a second errand
        // for the same person, even when the two returns are close together.
        for run in times.chunk_by(|a, b| {
            a == b || (b - a <= REPORT_WINDOW && changes.range((a + 1)..=*b).next().is_none())
        }) {
            let begin = run[0];
            let last = run[run.len() - 1];
            let mut end = last.saturating_add(REPORT_WINDOW);
            if let Some(next) = changes.range((Excluded(last), Included(end))).next() {
                end = next - 1;
            }
            // A conversation can start before the return objective appears.
            // Select by the first actual reply in this phase; for the same
            // proof, keep the chapter that covers the earlier introduction.
            let first = by_seen.partition_point(|(_, e)| e.seen.saturating_add(1) < begin);
            let replies: Vec<_> = by_seen[first..]
                .iter()
                .copied()
                .take_while(|(_, e)| e.seen.saturating_sub(1) <= end)
                .filter(|(_, e)| e.start <= end)
                .filter_map(|(i, e)| {
                    let proof = witnessed_reply(e, recipient)?;
                    (begin..=end)
                        .contains(&proof)
                        .then_some((proof, e.start, i))
                })
                .collect();
            if let Some(first_reply) = replies.iter().copied().min() {
                let (_, first_start, first_id) = first_reply;
                // A later line of the same conversation can confirm its
                // outcome while preserving a separately witnessed earlier
                // introduction. The intervening reply belongs to that chapter.
                let (proof, _, i) = replies
                    .into_iter()
                    .filter(|&(_, start, i)| {
                        start <= first_start
                            && events[i].heading == events[first_id].heading
                            && onset::has_conversation_intro(&events[i])
                    })
                    .min_by_key(|&(proof, start, i)| (start, proof, i))
                    .unwrap_or(first_reply);
                proofs[i] = Some(proof);
            }
        }
    }
    proofs
}

pub(crate) fn report_proof_updates(events: &[Event]) -> Vec<(usize, u64)> {
    quest_chapter_proofs(events)
        .into_iter()
        .enumerate()
        // This label was confirmed at its existing proof. Keep that frame
        // even when another second also corroborates a spoken turn-in.
        .filter(|(i, _)| events[*i].screen_label.is_none())
        .filter_map(|(i, proof)| proof.filter(|&t| t != events[i].seen).map(|t| (i, t)))
        .collect()
}

// A named speaker alone is not a chapter. Look for the introduction and a
// spoken line, or for a turning point with a quoted line visible on screen.
fn witnessed_conversation(event: &Event) -> bool {
    if !editor::conversation(event) {
        return false;
    }
    if let Some(name) = ["との会話開始", "との対話開始"]
        .iter()
        .find_map(|suffix| event.heading.strip_suffix(suffix))
    {
        return event.start < event.seen
            && event
                .start_image
                .as_ref()
                .is_some_and(|s| *s != event.evidence_image)
            && !name.is_empty()
            && speaker_lines(event, name).any(|(second, words)| {
                second == event.seen && words.chars().any(|c| ('ぁ'..='ん').contains(&c))
            });
    }
    let Some((speaker, action)) = event.heading.split_once(['が', 'と']) else {
        return false;
    };
    if speaker.is_empty() || !event.basis.contains(speaker) {
        return false;
    }
    let screen = crate::dictionary::Evidence::new(event.seen, &event.ocr, "").ocr;
    // A question about a specifically named subject is independently useful
    // even when a later chapter shows the formal offer. Require the subject
    // in both the utterance on the proof frame and the quoted observation.
    let question = action.contains("尋ね")
        && action.split_once('の').is_some_and(|(topic, _)| {
            topic.chars().count() >= 3 && screen.contains(topic) && event.basis.contains(topic)
        });
    if !question
        && !["謝罪", "仲直り", "和解", "告白"]
            .iter()
            .any(|word| action.contains(word))
    {
        return false;
    }
    let screen = letters(&screen);
    let lines: Vec<_> = speaker_lines(event, speaker)
        .filter(|(second, _)| second.abs_diff(event.seen) <= 1)
        .map(|(_, words)| letters(words))
        .collect();
    event
        .basis
        .split(['「', '」', '『', '』'])
        .skip(1)
        .step_by(2)
        .any(|quote| {
            let quote: Vec<_> = letters(quote).chars().collect();
            quote.windows(5).any(|words| {
                let part: String = words.iter().collect();
                screen.contains(&part) && lines.iter().any(|line| line.contains(&part))
            })
        })
}

fn select(events: &[Event]) -> Vec<bool> {
    let mut keep = vec![false; events.len()];
    let costs: Vec<_> = events.iter().map(line_cost).collect();
    let supplemental: Vec<_> = events.iter().map(speech::supplied_proof).collect();
    let mut resume = None;
    let mut last_turn = None;
    let priorities: Vec<_> = events
        .iter()
        .zip(quest_chapter_proofs(events))
        .map(|(event, proof)| {
            if editor::resumes_play(event) {
                resume = Some(event.start);
                return 4;
            }
            // Keep an immediate, independently witnessed introduction after a
            // resume even when there are many later on-screen names.
            let turn = witnessed_conversation(event)
                && last_turn.is_none_or(|(heading, seen)| {
                    heading != event.heading || event.seen.abs_diff(seen) > REPORT_WINDOW
                });
            if turn {
                last_turn = Some((event.heading.as_str(), event.seen));
            }
            let priority = if proof.is_some() {
                3
            } else {
                editor::chapter_priority(event)
                    .max(u8::from(turn || onset::has_conversation_intro(event)))
            };
            if priority > 0
                && !event.basis.trim().is_empty()
                && resume.is_some_and(|t| event.start.abs_diff(t) <= 10)
            {
                return 4;
            }
            priority
        })
        .collect();
    let mut distances = vec![u64::MAX; events.len()];
    let mut remaining = LIMIT;
    // Keep the ends of the recording. For entries of equal importance, fill
    // parts of the timeline that are farthest from an already selected entry.
    let mut ends = [0, events.len() - 1].into_iter();
    loop {
        let fits = |&i: &usize| !keep[i] && costs[i] <= remaining;
        let next = ends.find(fits).or_else(|| {
            (0..events.len()).filter(fits).max_by_key(|&i| {
                (
                    priorities[i],
                    priorities[i] != 0 || !supplemental[i],
                    distances[i],
                    Reverse(i),
                )
            })
        });
        let Some(i) = next else { break };
        keep[i] = true;
        remaining -= costs[i];
        for (j, distance) in distances.iter_mut().enumerate() {
            // A speech-nominated chapter may fill a gap. Keep the spacing
            // order among independently detected visual chapters stable.
            if !supplemental[i] || supplemental[j] {
                *distance = (*distance).min(events[j].start.abs_diff(events[i].start));
            }
        }
    }
    keep
}

pub fn write(dir: &Path, mut events: Vec<Event>) -> Result<()> {
    let overflow = events.iter().map(line_cost).sum::<usize>() > LIMIT;
    if overflow
        || events
            .iter()
            .any(|event| event.heading.contains(['<', '>']))
    {
        write_pair(dir, "-full", &events)?;
    }
    for event in &mut events {
        // The ASCII angle brackets are reserved in video descriptions.
        if event.heading.contains(['<', '>']) {
            event.heading = event.heading.replace('<', "＜").replace('>', "＞");
        }
        if line_cost(event) > LIMIT {
            // A backend may ignore the requested 36-character heading schema.
            event.heading = shorten(event, LIMIT);
        }
    }
    if !overflow {
        return write_pair(dir, "", &events);
    }
    // Each end may fit on its own while the pair is too long. Reserve room
    // for both before selecting any intermediate chapters.
    if let [first, .., last] = events.as_mut_slice() {
        let first_budget = LIMIT - line_cost(last).min(LIMIT / 2);
        if line_cost(first) > first_budget {
            first.heading = shorten(first, first_budget);
        }
        let last_budget = LIMIT - line_cost(first);
        if line_cost(last) > last_budget {
            last.heading = shorten(last, last_budget);
        }
    }
    let keep = select(&events);
    let count = keep.iter().filter(|&&item| item).count();
    eprintln!(
        "概要欄に収まる {count} 行を出力します。全 {} 行は timestamps-full.txt に保存します",
        events.len()
    );
    write_pair(
        dir,
        "",
        events
            .iter()
            .zip(keep)
            .filter_map(|(event, keep)| keep.then_some(event)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn event(start: u64, heading: &str) -> Event {
        Event {
            start,
            seen: start,
            heading: heading.into(),
            basis: "画面表示".into(),
            start_image: Some(format!("frames/{start:08}.jpg")),
            evidence_image: format!("frames/{start:08}.jpg"),
            screen_label: None,
            ocr: String::new(),
        }
    }

    #[test]
    fn a_new_spoken_scene_leaves_the_visual_chapters_in_their_original_spacing_order() {
        let mut rows = [
            event(0, "録画開始"),
            event(250, "小道をたどる"),
            event(500, "丘から見渡す"),
            event(510, "水夫との会話開始"),
            event(750, "広場を横切る"),
            event(1000, "録画終了"),
        ];
        // Only this existing chapter's opening was refined with speech.
        rows[2].start_image = Some("frames/speech-00000500.jpg".into());
        rows[2].seen = 503;
        rows[2].evidence_image = "frames/00000503.jpg".into();
        rows[3].seen = 521;
        rows[3].basis = "水夫との会話。画面に本人の台詞が出る".into();
        rows[3].start_image = Some("frames/speech-00000510.jpg".into());
        rows[3].evidence_image = "frames/speech-00000521.jpg".into();
        rows[3].ocr = "521 水夫\n521 来てくれてありがとう".into();

        let cost: usize = [0, 1, 2, 3, 5].iter().map(|&i| line_cost(&rows[i])).sum();
        rows[0].heading.push_str(&"a".repeat(LIMIT - cost));
        // The genuinely new encounter fits. Its proximity to the hill does
        // not make the hill disappear in favour of the distant square.
        assert_eq!(select(&rows), [true, true, true, true, false, true]);
        let without: Vec<_> = rows
            .into_iter()
            .enumerate()
            .filter_map(|(i, e)| (i != 3).then_some(e))
            .collect();
        assert!(select(&without)[2]);
    }

    #[test]
    fn a_rechecked_spoken_report_does_not_displace_the_nearby_visual_chapter() -> Result<()> {
        let dir = tempdir()?;
        fs::create_dir(dir.path().join("frames"))?;
        let video = dir.path().join("report.mp4");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x48:rate=1:duration=17",
                "-c:v",
                "mpeg4",
            ])
            .arg(&video)
            .status()?;
        anyhow::ensure!(status.success(), "report fixture");
        let mut rows = vec![
            event(0, "録画開始"),
            event(4, "小道をたどる"),
            event(8, "丘から見渡す"),
            event(9, "水夫が修理の結果を確認"),
            event(12, "広場を横切る"),
            event(16, "録画終了"),
        ];
        rows[0].ocr = "4 水夫に報告する".into();
        rows[3].basis = "水夫の台詞「直ったか？」".into();
        rows[3].ocr = "9 スキップ\n10 水夫 直ったか？".into();
        rows[3].evidence_image = "frames/speech-00000009.jpg".into();
        rows[3].start_image = Some(rows[3].evidence_image.clone());
        let frames = speech::frames::sample(&video, vec![9, 10])?;
        fs::write(dir.path().join(&rows[3].evidence_image), &frames[&9].jpeg)?;
        crate::chapters::save_report_proofs(&mut rows, &video, dir.path())?;
        assert_eq!((rows[3].start, rows[3].seen), (9, 10));
        assert_eq!(
            fs::read(dir.path().join(&rows[3].evidence_image))?,
            frames[&10].jpeg
        );
        let cost: usize = [0, 1, 2, 3, 5].iter().map(|&i| line_cost(&rows[i])).sum();
        rows[0].heading.push_str(&"a".repeat(LIMIT - cost));
        write(dir.path(), rows)?;
        let paste = fs::read_to_string(dir.path().join("timestamps.txt"))?;
        let chapters: Vec<_> = paste.lines().skip(1).collect();
        assert_eq!(
            chapters,
            [
                "0:04 小道をたどる",
                "0:08 丘から見渡す",
                "0:09 水夫が修理の結果を確認",
                "0:16 録画終了",
            ]
        );
        Ok(())
    }

    #[test]
    fn quoted_turns_require_the_line_and_its_speaker_in_the_recording() {
        let mut row = event(80, "旅人が通行手形の使い方を尋ねる");
        row.basis = "旅人の台詞「この通行手形はどう使うんだ？」が出る".into();
        row.ocr = "80 この通行手形はどう使うんだ？\n81 旅人 この通行手形はどう使うんだ？".into();
        assert!(witnessed_conversation(&row));
        row.ocr = row.ocr.replace("81 旅人", "81 商人");
        assert!(!witnessed_conversation(&row));
        row.ocr = "80 旅人 登り坂はここからだよ。\n81 旅人 この通行手形はどう使うんだ？".into();
        assert!(!witnessed_conversation(&row));
        row.heading = "旅人との対話開始".into();
        row.start = 71;
        row.start_image = Some("frames/00000071.jpg".into());
        row.ocr = "79 旅人\n80 また明日".into();
        assert!(!witnessed_conversation(&row));
    }

    #[test]
    fn exact_limit_and_reserved_punctuation_keep_text_and_evidence_in_sync() -> Result<()> {
        let exact = tempdir()?;
        let heading = format!("{}<2>", "あ".repeat(2494));
        let first = event(0, &heading);
        assert_eq!(line_cost(&first), LIMIT - 1);
        let heading = format!("{heading}!");
        assert_eq!(line_cost(&event(0, &heading)), LIMIT);
        write(exact.path(), vec![event(0, &heading)])?;
        let normalized = heading.replace("<2>", "＜2＞");
        assert_eq!(
            fs::read_to_string(exact.path().join("timestamps.txt"))?,
            format!("0:00 {normalized}\n")
        );
        let evidence: Event =
            serde_json::from_str(&fs::read_to_string(exact.path().join("evidence.jsonl"))?)?;
        assert_eq!(evidence.heading, normalized);
        assert_eq!(
            fs::read_to_string(exact.path().join("timestamps-full.txt"))?,
            format!("0:00 {heading}\n")
        );
        let raw: Event = serde_json::from_str(&fs::read_to_string(
            exact.path().join("evidence-full.jsonl"),
        )?)?;
        assert_eq!(raw.heading, heading);
        Ok(())
    }

    #[test]
    fn shortening_keeps_graphemes_whole_and_always_leaves_room_for_time() -> Result<()> {
        let dir = tempdir()?;
        let prefix = format!("{}か\u{3099}", "章".repeat(35));
        let heading = format!("{prefix}{}", "雪".repeat(2500));
        let large_cluster = format!("字{}", "\u{3099}".repeat(5000));
        write(
            dir.path(),
            vec![event(0, &heading), event(1, &large_cluster)],
        )?;
        let paste = fs::read_to_string(dir.path().join("timestamps.txt"))?;
        assert_eq!(paste, format!("0:00 {prefix}…\n0:01 場面の記録\n"));
        assert!(
            fs::read_to_string(dir.path().join("timestamps-full.txt"))?.contains(&large_cluster)
        );
        Ok(())
    }

    #[test]
    fn both_ends_survive_when_their_combined_headings_exceed_the_limit() -> Result<()> {
        let dir = tempdir()?;
        let mut ends = [event(0, "冒頭"), event(99, "終盤")];
        for e in &mut ends {
            e.heading.push_str(&"長".repeat(1800));
            assert!(line_cost(e) < LIMIT);
        }
        write(dir.path(), ends.into())?;
        let paste = fs::read_to_string(dir.path().join("timestamps.txt"))?;
        let full = fs::read_to_string(dir.path().join("timestamps-full.txt"))?;
        assert_eq!(paste.lines().count(), 2);
        assert!(paste.starts_with("0:00 冒頭") && paste.contains("\n1:39 終盤"));
        assert!(text_cost(&paste) <= LIMIT && text_cost(&full) > LIMIT);
        Ok(())
    }

    #[test]
    fn report_cycles_follow_source_seconds_and_new_quest_stages_for_the_same_recipient() {
        let mut rows = vec![
            event(1, "目標の記録"),
            event(8, "職人が修理の結果を確認"),
            event(12, "別の旅人が修理の結果を確認"),
            event(15, "職人が修理の結果を確認"),
            event(20, "クエスト「橋の修理」完了"),
            event(25, "職人が配達の結果を確認"),
            event(30, "職人が結果を確認"),
            event(300, "職人が結果を確認"),
        ];
        rows[0].seen = 21;
        rows[0].ocr = "10 職人に報告する\n21 職人に報告する".into();
        for row in &mut rows[1..] {
            row.basis = "職人の台詞「終わったか？」".into();
            row.ocr = format!("{} 職人 終わったか？", row.seen);
        }
        rows[2].ocr = "3 職人\n12 旅人 職人と話した？".into();
        rows[3].ocr = "14 職人 終わったか？\n15 職人\nスキップ\n16 職人\n終わったか？".into();
        rows[4].ocr = "20 クエスト完了\n20 橋の修理\n19 橋の修理".into();
        assert_eq!(
            quest_chapter_proofs(&rows),
            [None, None, None, Some(16), Some(20), Some(25), None, None]
        );
        assert_eq!(report_proof_updates(&rows), [(3, 16)]);
        rows[3].screen_label = Some("東の橋".into());
        assert!(report_proof_updates(&rows).is_empty());
        rows[3].screen_label = None;
        rows[4].heading = "依頼一覧".into();
        assert_eq!(
            quest_chapter_proofs(&rows),
            [None, None, None, Some(16), None, None, None, None]
        );
        rows[3].seen = 16;
        assert!(report_proof_updates(&rows).is_empty());
    }

    #[test]
    fn another_utterance_or_another_speakers_quote_cannot_move_the_proof() {
        let mut row = event(41, "職人が修理の結果を確認");
        row.basis = "漁師が「久しぶりだね」と話し、職人が「直ったかな？」と尋ねる台詞".into();
        row.ocr = "41 職人\nスキップ\n42 職人 久しぶりだね".into();
        assert_eq!(witnessed_reply(&row, "職人"), None);
        row.ocr = "41 職人\nスキップ\n42 職人 荷物は届いたかな？".into();
        assert_eq!(witnessed_reply(&row, "職人"), None);
    }

    #[test]
    fn a_turn_in_can_begin_before_the_goal_if_its_reply_is_witnessed_during_that_phase() {
        let reply = |start, seen| {
            let mut r = event(start, "職人が修理の結果を確認");
            r.seen = seen;
            r.basis = "職人の台詞「直ったかな？」".into();
            r.ocr = format!("{seen} 職人 直ったかな？");
            r
        };
        for start in [98, 100] {
            let mut rows = vec![
                event(1, "目標の記録"),
                reply(94, 99),  // Earlier conversation.
                reply(95, 281), // The goal has expired by the time this reply appears.
                reply(96, 112), // Only witnessed after the next quest starts.
                reply(97, 106), // Earlier introduction but a later reply.
                reply(start, 104),
                reply(103, 104), // Same proof, less of the introduction.
                event(109, "クエスト「西の修理」開始"),
            ];
            rows[0].ocr = "100 職人に報告する".into();
            // The provisional seen second falls at the boundary, but the
            // actual spoken line is outside it on an adjacent frame.
            rows[1].seen = 100;
            rows[2].seen = 280;
            rows[7].ocr = "109 クエスト開始\n109 西の修理\n108 西の修理".into();
            assert_eq!(
                quest_chapter_proofs(&rows),
                [None, None, None, None, None, Some(104), None, Some(109)]
            );
            for r in &mut rows[4..7] {
                r.ocr.clear();
            }
            assert_eq!(
                quest_chapter_proofs(&rows),
                [None, None, None, None, None, None, None, Some(109)]
            );
            rows[7].ocr.clear();
            rows[3].ocr.clear();
            assert_eq!(quest_chapter_proofs(&rows), [None; 8]);
        }
    }

    #[test]
    fn a_mid_conversation_reply_keeps_its_already_witnessed_intro() {
        let mut objective = event(100, "記録");
        objective.ocr = "100 職人に報告する".into();
        let mut intro = event(115, "職人が船員に感謝する");
        intro.seen = 130;
        intro.evidence_image = "frames/00000130.jpg".into();
        intro.basis = "職人の台詞「手伝ってくれてありがとう！」".into();
        intro.ocr = "130 職人 手伝ってくれてありがとう！".into();
        let mut reply = event(120, "職人が船員に感謝する");
        reply.basis = "職人の台詞「助かったよ！」".into();
        reply.ocr = "120 職人 助かったよ！".into();
        let mut rows = [objective, intro, reply];
        assert_eq!(quest_chapter_proofs(&rows), [None, Some(130), None]);
        rows[1].heading = "職人が別の調査に感謝する".into();
        assert_eq!(quest_chapter_proofs(&rows), [None, None, Some(120)]);
    }

    #[test]
    fn overflowing_description_keeps_the_offer_actual_report_and_completion_separately()
    -> Result<()> {
        let mut rows = vec![
            event(0, "録画開始"),
            event(69, "プレイ再開"),
            event(73, "港の入口の紹介"),
            event(100, "東の灯 依頼人：灯台守"),
            event(180, "灯台守に報告する"),
            event(190, "水夫が進み具合を確認"),
            event(200, "灯台守が修理の結果を確認"),
            event(205, "海図を見る"),
            event(210, "灯台守が船員に感謝する"),
            event(218, "クエスト「東の灯」完了"),
            event(300, "録画終了"),
        ];
        rows[3].ocr = "100 東の灯 依頼人：灯台守 報酬 銀貨 達成条件 修理する 受注".into();
        rows[4].ocr = "180 目標 灯台守に報告する".into();
        rows[5].basis = "水夫の台詞「灯台守には会った？」".into();
        rows[5].ocr = "190 水夫 灯台守には会った？".into();
        rows[6].basis = "灯台守が「直ったか？」と尋ねる台詞".into();
        rows[6].ocr = "200 スキップ\n201 灯台守 直ったか？".into();
        rows[7].ocr = "205 海図 灯台守に報告する".into();
        rows[8].basis = "灯台守の台詞「ありがとう！」".into();
        rows[8].ocr = "210 灯台守 ありがとう！".into();
        rows[9].ocr = "218 QUEST CLEAR\n218 東の灯\n217 東の灯".into();

        let selected = [0, 1, 2, 3, 6, 9, 10];
        let cost: usize = selected.iter().map(|&i| line_cost(&rows[i])).sum();
        rows[0].heading.push_str(&"a".repeat(LIMIT - cost));
        let expected = selected.map(|i| serde_json::to_value(&rows[i]).unwrap());
        let all: Vec<_> = rows
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()?;
        let dir = tempdir()?;
        write(dir.path(), rows)?;
        for (suffix, expected) in [("", expected.as_slice()), ("-full", all.as_slice())] {
            let file = fs::read_to_string(dir.path().join(format!("evidence{suffix}.jsonl")))?;
            let actual: Vec<serde_json::Value> = file
                .lines()
                .map(serde_json::from_str)
                .collect::<Result<_, _>>()?;
            assert_eq!(actual, expected);
            let text = fs::read_to_string(dir.path().join(format!("timestamps{suffix}.txt")))?;
            assert_eq!(text_cost(&text) <= LIMIT, suffix.is_empty());
            for (line, e) in text.lines().zip(actual) {
                assert_eq!(
                    line,
                    format!(
                        "{} {}",
                        clock(e["start"].as_u64().unwrap()),
                        e["heading"].as_str().unwrap()
                    )
                );
            }
        }
        Ok(())
    }

    #[test]
    fn overflowing_description_spans_the_recording_and_keeps_independent_close_events() -> Result<()>
    {
        let mut events: Vec<_> = (0..300)
            .map(|i| {
                let name = format!("星の記録の第{i}巻");
                let mut item = event(i * 120, &format!("{name}を手に取る"));
                item.screen_label = Some(name);
                item
            })
            .collect();
        let mut place = event(73, "北の砦の紹介");
        place.basis = "場面が切り替わり、砦の入口が映る".into();
        events.splice(1..1, [event(69, "プレイ再開"), place]);
        let dir = tempdir()?;
        write(dir.path(), events)?;
        let paste = fs::read_to_string(dir.path().join("timestamps.txt"))?;
        let raw = fs::read_to_string(dir.path().join("timestamps-full.txt"))?;
        assert_eq!(raw.lines().count(), 302);
        assert!(paste.lines().count() < raw.lines().count());
        assert!(paste.contains("1:09 プレイ再開\n1:13 北の砦の紹介\n"));
        assert_eq!(paste.lines().next(), raw.lines().next());
        assert_eq!(paste.lines().last(), raw.lines().last());
        for (suffix, text) in [("", paste), ("-full", raw)] {
            let saved = fs::read_to_string(dir.path().join(format!("evidence{suffix}.jsonl")))?;
            let rows: Vec<Event> = saved
                .lines()
                .map(serde_json::from_str)
                .collect::<Result<_, _>>()?;
            assert_eq!(text.lines().count(), rows.len());
            assert!(rows.windows(2).all(|w| w[0].start <= w[1].start));
            if suffix.is_empty() {
                assert!(rows.iter().map(line_cost).sum::<usize>() <= LIMIT);
            }
            for (line, row) in text.lines().zip(rows) {
                assert_eq!(line, format!("{} {}", clock(row.start), row.heading));
            }
        }
        Ok(())
    }

    #[test]
    fn an_earlier_conversation_intro_keeps_its_later_outcome_in_a_full_description() {
        let mut intro = event(21, "商人が船員に感謝する");
        intro.seen = 90;
        intro.evidence_image = "frames/00000090.jpg".into();
        intro.basis = "商人が感謝の台詞を発する".into();
        let mut place = event(20, "橋のたもと");
        place.screen_label = Some("橋のたもと".into());
        let mut events = [
            event(0, "動画開始"),
            place,
            intro,
            event(300, "遠くの山を見渡す"),
            event(600, "夕暮れの港"),
        ];
        // The description can fit the location and just one of the two other
        // entries. The distant view would win on spacing alone.
        let cost = events.iter().map(line_cost).sum::<usize>();
        let padding = LIMIT - cost + line_cost(&events[2]).min(line_cost(&events[3]));
        events[1].heading.push_str(&"a".repeat(padding));
        assert_eq!(select(&events), [true, true, true, false, true]);
        events[2].start_image = None;
        assert_eq!(select(&events), [true, true, false, true, true]);
    }
}
