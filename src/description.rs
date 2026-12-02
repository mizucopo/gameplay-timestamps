//! Select chapters for the pasteable description and archive the full evidence.
mod browsing;
mod progress;
mod structure;

pub(crate) use progress::confirm as confirm_progress;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::ops::Bound::{Excluded, Included};
use std::path::Path;
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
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
    timestamp_cost(event.start, &event.heading)
}

fn timestamp_cost(start: u64, heading: &str) -> usize {
    clock(start).len() + 2 + text_cost(heading)
}

fn description_heading(heading: &str) -> String {
    heading.replace('<', "＜").replace('>', "＞")
}

fn write_timestamp(text: &mut impl Write, start: u64, heading: &str) -> std::io::Result<()> {
    writeln!(text, "{} {}", clock(start), heading)
}

pub(crate) fn render_review(
    mut rows: Vec<crate::review::ReviewRow>,
    mut stdout: impl Write,
) -> Result<()> {
    for row in &rows {
        crate::review::validate_row(row)?;
    }
    rows.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut cost = 0;
    for row in rows {
        let start = row.start as u64;
        cost += timestamp_cost(start, &row.heading);
        anyhow::ensure!(
            cost <= LIMIT,
            "概要欄の上限（半角換算 {LIMIT} 文字）を超えています。ラベルを短くするか、掲載する行を減らしてください"
        );
        write_timestamp(&mut stdout, start, &description_heading(&row.heading))?;
    }
    Ok(())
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
        write_timestamp(&mut text, event.start, &event.heading)?;
        serde_json::to_writer(&mut evidence, event)?;
        writeln!(evidence)?;
    }
    text.flush()?;
    evidence.flush()?;
    Ok(())
}

// A return objective can be visible during travel or while talking to another
// character. Give the chapter to the ensuing exchange with the named recipient.
pub(crate) fn report_recipient(word: &str) -> Option<&str> {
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

pub(crate) fn witnessed_reply(event: &Event, recipient: &str) -> Option<u64> {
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

// An information chapter needs an actual statement about the named subject.
// A label can appear just before the subtitle, then disappear as it is read.
fn witnessed_information(event: &Event) -> bool {
    let Some(head) = [
        "の情報を得る",
        "の情報を得た",
        "の情報が得られる",
        "の情報が得られた",
    ]
    .iter()
    .find_map(|end| event.heading.strip_suffix(end)) else {
        return false;
    };
    let (speakers, topic) = if let Some((source, topic)) = head.split_once("から") {
        (source.rsplit(['が', 'は']).next().unwrap_or(source), topic)
    } else if let Some((pair, topic)) = head
        .split_once("の会話で")
        .or_else(|| head.split_once("の対話で"))
    {
        (pair.trim_end_matches('と'), topic)
    } else {
        return false;
    };
    if topic.chars().count() < 2 || !topic.chars().all(char::is_alphabetic) {
        return false;
    }
    let mut clauses = event.basis.split(['「', '」', '『', '』']);
    while let (Some(lead), Some(quote)) = (clauses.next(), clauses.next()) {
        let lead = lead
            .trim_end_matches(['、', ' '])
            .rsplit(['、', '。', '\n'])
            .next()
            .unwrap_or("");
        let text = quote.trim_end_matches(['。', '！', '!']);
        let predicate = text.split_once(topic).and_then(|(_, after)| {
            ["", "さん", "様", "さま", "君", "くん", "ちゃん"]
                .iter()
                .find_map(|title| after.strip_prefix(title)?.strip_prefix(['は', 'が']))
        });
        if !predicate.is_some_and(states_information) {
            continue;
        }
        let quoted = letters(text);
        if quoted.chars().count() < topic.chars().count() + 5 {
            continue;
        }
        for speaker in speakers.split('と').filter(|s| !s.is_empty()) {
            let Some((_, relation)) = lead.rsplit_once(speaker) else {
                continue;
            };
            if matches!(
                relation,
                "が" | "は" | "の台詞" | "の発言" | "と会話し" | "と対話し" | "との会話で"
            ) && sustained_quote(event, speaker, &quoted)
            {
                return true;
            }
        }
    }
    false
}

fn states_information(text: &str) -> bool {
    // A witnessed location or an affirmative report supplies a fact.
    // A polite sentence ending can equally well ask for the information.
    static FACT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?:に(?:い(?:る|た|ます|ました)|あ(?:る|った|ります|りました))|",
            r"で(?:見(?:た|ました)|会(?:った|いました))|[てで](?:いる|いた|る|た))",
            r"(?:(?:そう(?:だ|です)|らしい(?:です)?)?[よね]?$|",
            r"(?:って|と)(?:言って(?:い)?(?:た|ました)|聞(?:いた|きました))",
            r"(?:[よね]?$|[こそあ]れ[もはが]))"
        ))
        .unwrap()
    });
    let clause = text.split(['。', '！', '!']).next().unwrap_or(text);
    !clause.contains(['?', '？']) && FACT.is_match(clause)
}

fn sustained_quote(event: &Event, speaker: &str, quoted: &str) -> bool {
    let mut last_named = None;
    let mut frames = BTreeSet::new();
    for (t, raw) in crate::evidence::timed_lines(event.seen, &event.ocr) {
        let line = raw.trim();
        if t < event.seen.saturating_sub(2) || t > event.seen.saturating_add(1) || line.is_empty() {
            continue;
        }
        if line == speaker {
            last_named = Some(t);
            continue;
        }
        let own = line
            .strip_prefix(speaker)
            .filter(|s| s.starts_with(|c: char| c.is_whitespace() || "「『：:".contains(c)));
        let words = own.map_or(line, |s| {
            s.trim_start_matches(|c: char| c.is_whitespace() || "「『：:".contains(c))
        });
        // Compare complete quoted words. Speech may begin with a separately
        // punctuated hesitation. An intervening speaker, line or HUD breaks the link.
        let matches = letters(words) == quoted
            || words
                .split_once(['、', '。', '…', '.'])
                .is_some_and(|(lead, rest)| {
                    !lead.contains(|c: char| c.is_whitespace() || "「『：:".contains(c))
                        && letters(rest) == quoted
                });
        if matches
            && (own.is_some()
                || last_named.is_some_and(|s| t.checked_sub(s).is_some_and(|dt| dt <= 2)))
        {
            frames.insert(t);
            last_named = Some(t);
        } else {
            last_named = None;
        }
    }
    frames.contains(&event.seen) && frames.iter().any(|t| t.abs_diff(event.seen) == 1)
}

// A named speaker alone is not a chapter. Look for the introduction and a
// spoken line, or for a turning point with a quoted line visible on screen.
fn witnessed_conversation(event: &Event) -> bool {
    if !editor::conversation(event) {
        return false;
    }
    if witnessed_information(event) {
        return true;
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

fn mission_tabs(screen: &str) -> bool {
    crate::chapters::menu_tabs(screen)
        && ["ミッション", "クエスト", "依頼一覧"]
            .iter()
            .any(|word| screen.contains(word))
}

fn quest_change(screen: &str) -> bool {
    crate::quest::is_offer_screen(screen)
        || [
            "依頼を受けました",
            "クエストを受けました",
            "任務を受けました",
            "受注しました",
            "報告しました",
        ]
        .iter()
        .any(|s| screen.contains(s))
        || screen.split_whitespace().any(|word| {
            matches!(
                word,
                "依頼受注"
                    | "クエスト受注"
                    | "依頼開始"
                    | "クエスト開始"
                    | "報告完了"
                    | "依頼達成"
                    | "クエスト完了"
            )
        })
}

fn journal_claim(event: &Event) -> bool {
    if editor::conversation(event)
        || !event.basis.contains("表示")
        || ![
            "探す",
            "調べる",
            "調査する",
            "回収する",
            "依頼された",
            "頼まれた",
        ]
        .iter()
        .any(|action| event.heading.ends_with(action))
    {
        return false;
    }
    let mut frames = BTreeMap::<u64, String>::new();
    for (second, line) in crate::evidence::timed_lines(event.seen, &event.ocr) {
        if second.abs_diff(event.seen) <= 1 {
            let screen = frames.entry(second).or_default();
            screen.push_str(line);
            screen.push('\n');
        }
    }
    let Some(proof) = frames.get(&event.seen) else {
        return false;
    };
    // The visible tracking command or retrospective belongs to a journal
    // entry. A receipt of a new quest or offer is an independent event.
    mission_tabs(proof)
        && ["追跡開始", "追跡解除", "頼まれた", "依頼された"]
            .iter()
            .any(|s| proof.contains(s))
        && !quest_change(proof)
        && frames
            .iter()
            .any(|(&t, screen)| t != event.seen && mission_tabs(screen))
}

fn select(events: &mut [Event]) -> Vec<bool> {
    let mut keep = vec![false; events.len()];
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
            let priority = if proof.is_some()
                || structure::boundary(event).is_some()
                || crate::visit::confirmed(event)
                || crate::scenario::confirmed(event)
                || crate::story::confirmed(event)
            {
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
    let journal: Vec<_> = events
        .iter()
        .zip(&priorities)
        .map(|(e, &priority)| priority < 2 && journal_claim(e))
        .collect();
    let mut distances = vec![u64::MAX; events.len()];
    let mut remaining = LIMIT;
    // Keep the ends of the recording. For entries of equal importance, fill
    // parts of the timeline that are farthest from an already selected entry.
    let mut last = events.len() - 1;
    if journal[last] {
        // A menu can be open for several observations. Keep the last separate
        // event as the ending instead of pinning a neighbouring journal entry.
        last = (0..last)
            .rfind(|&i| {
                let e = &events[i];
                let screen = crate::dictionary::Evidence::new(e.seen, &e.ocr, "").ocr;
                priorities[i] >= 2
                    || !mission_tabs(&screen)
                    || quest_change(&screen)
                    || ["を開く", "を確認", "を選択", "を閉じる"]
                        .iter()
                        .any(|view| e.heading.ends_with(view))
            })
            .unwrap_or(0);
    }
    // Each end may fit on its own while the pair is too long. Reserve room
    // for both before selecting any intermediate chapters.
    if last > 0 {
        let (earlier, ending) = events.split_at_mut(last);
        let first = &mut earlier[0];
        let last = &mut ending[0];
        let first_budget = LIMIT - line_cost(last).min(LIMIT / 2);
        if line_cost(first) > first_budget {
            first.heading = shorten(first, first_budget);
        }
        let last_budget = LIMIT - line_cost(first);
        if line_cost(last) > last_budget {
            last.heading = shorten(last, last_budget);
        }
    }
    let costs: Vec<_> = events.iter().map(line_cost).collect();
    let mut ends = [0, last].into_iter();
    loop {
        let fits = |&i: &usize| !keep[i] && costs[i] <= remaining;
        let next = ends.find(fits).or_else(|| {
            (0..=last).filter(fits).max_by_key(|&i| {
                (
                    !journal[i],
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

fn generic_opening(e: &Event) -> bool {
    e.start == 0 && e.heading == "動画開始" && e.basis == "録画の先頭"
}

pub fn write(dir: &Path, events: Vec<Event>, last_sample: Option<u64>) -> Result<()> {
    let milestones = last_sample.and_then(|end| structure::milestones(&events, end));
    let mut rows: Vec<_> = events
        .into_iter()
        .enumerate()
        .map(|(i, event)| {
            let publish = milestones.as_ref().is_none_or(|m| m[i])
                && !browsing::browsing_only(&event)
                && !crate::scenario::archive_only(&event)
                && !crate::story::archive_only(&event);
            (event, publish)
        })
        .collect();
    // A heading at zero can replace the generic opening only if it will
    // actually be published. Its later proof may have moved it away from zero.
    if rows
        .iter()
        .any(|(e, publish)| *publish && e.start == 0 && e.heading != "動画開始")
    {
        rows.retain(|(e, _)| !generic_opening(e));
    }
    let full_count = rows.len();
    let overflow = rows
        .iter()
        .filter(|(_, keep)| *keep)
        .map(|(e, _)| line_cost(e))
        .sum::<usize>()
        > LIMIT;
    if overflow
        || rows
            .iter()
            .any(|(e, keep)| !keep || e.heading.contains(['<', '>']))
    {
        write_pair(dir, "-full", rows.iter().map(|(e, _)| e))?;
    }
    let mut events: Vec<_> = rows
        .into_iter()
        .filter_map(|(e, keep)| keep.then_some(e))
        .collect();
    for event in &mut events {
        // The ASCII angle brackets are reserved in video descriptions.
        if event.heading.contains(['<', '>']) {
            event.heading = description_heading(&event.heading);
        }
        if line_cost(event) > LIMIT {
            // A backend may ignore the requested 36-character heading schema.
            event.heading = shorten(event, LIMIT);
        }
    }
    if !overflow {
        return write_pair(dir, "", &events);
    }
    let keep = select(&mut events);
    let count = keep.iter().filter(|&&item| item).count();
    eprintln!(
        "概要欄に収まる {count} 行を出力します。全 {full_count} 行は timestamps-full.txt に保存します"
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

    fn phase_card(start: u64, subject: &str) -> Event {
        let heading = format!("{subject}開始");
        let seen = start + 1;
        let mut card = event(start, &heading);
        card.seen = seen;
        card.screen_label = Some(heading);
        card.evidence_image = format!("frames/{seen:08}.jpg");
        card.ocr = format!("{start} {subject}\n{seen} {subject}\n{seen} 開始");
        card
    }

    #[test]
    fn phase_milestones_keep_only_the_confirmed_fishing_exit() -> Result<()> {
        let mut exit = event(60, "漁を終える");
        exit.seen = 66;
        exit.screen_label = Some("漁を終える".into());
        exit.basis =
            "船上のメニューで「漁を終える」を選択し、暗転後に漁を切り上げる会話が始まる。".into();
        exit.ocr = "60 ハイスコア 潜る 漁を終える\n66 今日はこのくらいにしておこう おつかれ".into();
        exit.evidence_image = "frames/00000066.jpg".into();
        let mut menu = event(30, "漁を終える");
        menu.ocr = "30 ハイスコア 潜る 漁を終える".into();
        let dir = tempdir()?;
        write(
            dir.path(),
            vec![
                event(0, "動画開始"),
                phase_card(10, "調査フェーズ"),
                menu,
                exit,
                phase_card(80, "全体議論フェーズ"),
            ],
            Some(100),
        )?;
        let text = fs::read_to_string(dir.path().join("timestamps.txt"))?;
        assert!(text.lines().any(|line| line == "1:00 漁を終える"));
        assert!(!text.lines().any(|line| line == "0:30 漁を終える"));
        Ok(())
    }

    #[test]
    fn phase_headings_follow_verified_chapters_and_stop_at_an_unidentified_load() -> Result<()> {
        let mut opening = event(0, "動画開始");
        opening.basis = "録画の先頭".into();
        let mut load = event(11, "第2章 プレイ再開");
        load.basis = "11 秒のロード確認後、操作画面に復帰".into();
        let mut menu = event(31, "第8章");
        menu.ocr = "31 第8章 セーブ選択".into();
        let mut next = event(60, "第三章「海へ」");
        next.seen = 68;
        next.ocr = "68 CHAPTER 3 海へ".into();
        let mut unknown = event(92, "プレイ再開");
        unknown.basis = "88 秒のロード画面から暗転を挟んで操作画面に復帰".into();
        let mut guessed = phase_card(99, "調査フェーズ");
        guessed.heading = "第9章 調査フェーズ開始".into();
        let mut events = vec![
            opening,
            load,
            phase_card(20, "調査フェーズ"),
            menu,
            phase_card(41, "全体議論フェーズ"),
            next,
            phase_card(63, "投票フェーズ"),
            phase_card(71, "調査フェーズ"),
            unknown,
            guessed,
        ];
        crate::chapter_opening::qualify_phases(
            &mut events,
            &[(11, "2".to_owned())],
            &Default::default(),
        );
        let dir = tempdir()?;
        write(dir.path(), events, Some(101))?;
        let text = fs::read_to_string(dir.path().join("timestamps.txt"))?;
        assert!(text.starts_with("0:00 動画開始\n0:11 第2章 プレイ再開\n"));
        for line in [
            "0:20 第2章 調査フェーズ開始",
            "0:41 第2章 全体議論フェーズ開始",
            "1:00 第三章「海へ」",
            "1:03 投票フェーズ開始",
            "1:11 第3章 調査フェーズ開始",
            "1:39 調査フェーズ開始",
        ] {
            assert!(text.lines().any(|row| row == line), "{text}");
        }
        let evidence = fs::read_to_string(dir.path().join("evidence.jsonl"))?;
        let phase: Event = serde_json::from_str(
            evidence
                .lines()
                .find(|l| l.contains("第3章 調査フェーズ開始"))
                .unwrap(),
        )?;
        assert_eq!(phase.screen_label.as_deref(), Some("調査フェーズ開始"));
        assert!(phase.basis.contains("68秒"));
        Ok(())
    }

    #[test]
    fn a_phase_at_the_chapter_boundary_uses_the_card_confirmed_at_that_second() {
        let mut early = event(0, "第3章 冬の港");
        early.ocr = early.heading.clone();
        let mut next = event(20, "第4章 北の港");
        next.ocr = next.heading.clone();
        let mut rows = vec![early, phase_card(20, "調査フェーズ"), next];
        crate::chapter_opening::qualify_phases(&mut rows, &[], &Default::default());
        assert!(rows.iter().any(|e| e.heading == "第4章 調査フェーズ開始"));
        assert_eq!(rows[1].heading, "第4章 北の港");
    }

    #[test]
    fn a_chapter_with_save_in_its_title_stays_in_the_published_description() -> Result<()> {
        let mut event = event(12, "CHAPTER 3 Save the Queen");
        event.ocr = "12 CHAPTER 3\n12 Save the Queen".into();
        let dir = tempdir()?;
        write(
            dir.path(),
            vec![
                phase_card(1, "調査フェーズ"),
                event,
                phase_card(60, "投票フェーズ"),
            ],
            Some(64),
        )?;
        let text = fs::read_to_string(dir.path().join("timestamps.txt"))?;
        assert!(
            text.lines()
                .any(|line| line == "0:12 CHAPTER 3 Save the Queen")
        );
        Ok(())
    }

    #[test]
    fn phase_recording_keeps_the_first_loaded_play_and_independent_progress() -> Result<()> {
        let dir = tempdir()?;
        let mut opening = event(0, "動画開始");
        opening.basis = "録画の先頭".into();
        let mut load = event(12, "プレイ再開");
        load.basis = "8 秒のロード画面から暗転を挟んで操作画面に復帰".into();
        let mut reload = event(20, "プレイ再開");
        reload.basis = "17 秒のロード画面から暗転を挟んで操作画面に復帰".into();
        let mut choice = event(29, "交渉フェーズ開始");
        choice.ocr = "29 次の交渉フェーズへ進みますか？".into();
        let mut item = event(122, "「青い貝殻」を入手");
        item.screen_label = Some("青い貝殻".into());
        item.ocr = "121 青い貝殻を手に入れた\n122 青い貝殻を手に入れた".into();
        let mut quest = event(150, "クエスト「岬の灯」完了");
        quest.ocr = "149 岬の灯\n150 クエスト完了\n150 岬の灯".into();
        let rows = vec![
            opening,
            event(0, "古い写真が映る"),
            event(4, "ゲームを再開しますか"),
            load,
            reload,
            phase_card(28, "探索フェーズ"),
            choice,
            event(65, "帽子の色を尋ねる"),
            event(68, "帽子の色を尋ねる"),
            item,
            quest,
            phase_card(168, "交渉フェーズ"),
            phase_card(200, "探索フェーズ"),
            event(208, "帽子の色を尋ねる"),
        ];
        let original = rows
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()?;
        write(dir.path(), rows, Some(220))?;
        assert_eq!(
            fs::read_to_string(dir.path().join("timestamps.txt"))?,
            concat!(
                "0:00 動画開始\n0:12 プレイ再開\n0:28 探索フェーズ開始\n",
                "2:02 「青い貝殻」を入手\n2:30 クエスト「岬の灯」完了\n",
                "2:48 交渉フェーズ開始\n3:20 探索フェーズ開始\n"
            )
        );
        let archived = fs::read_to_string(dir.path().join("evidence-full.jsonl"))?;
        assert_eq!(
            archived
                .lines()
                .map(serde_json::from_str::<serde_json::Value>)
                .collect::<Result<Vec<_>, _>>()?,
            original
        );
        Ok(())
    }

    #[test]
    fn a_short_minigame_or_a_single_repeated_card_keeps_ordinary_highlights() {
        let mut rows = [
            event(0, "録画開始"),
            phase_card(110, "探索フェーズ"),
            event(116, "船乗りから行き先を聞く"),
            phase_card(123, "交渉フェーズ"),
            event(400, "岬の宿に着く"),
        ];
        assert!(structure::milestones(&rows, 401).is_none());
        rows[3] = phase_card(390, "探索フェーズ");
        assert!(structure::milestones(&rows, 401).is_none());
        rows[3] = phase_card(110, "交渉フェーズ");
        assert!(structure::milestones(&rows[..4], 120).is_none());
    }

    #[test]
    fn a_quiet_tail_or_incomplete_sweep_preserves_the_ordinary_description() -> Result<()> {
        for last_sample in [Some(1400), None] {
            let dir = tempdir()?;
            let rows = vec![
                event(0, "録画開始"),
                phase_card(45, "探索フェーズ"),
                event(270, "渡し守から橋の噂を聞く"),
                phase_card(420, "交渉フェーズ"),
            ];
            write(dir.path(), rows, last_sample)?;
            let paste = fs::read_to_string(dir.path().join("timestamps.txt"))?;
            assert!(paste.contains("4:30 渡し守から橋の噂を聞く\n"));
        }
        Ok(())
    }

    #[test]
    fn only_a_matching_chapter_title_replaces_the_generic_opening() -> Result<()> {
        let dir = tempdir()?;
        let mut opening = event(0, "動画開始");
        opening.basis = "録画の先頭".into();
        let mut first = event(0, "第三章「霧の港」");
        first.ocr = "0 CHAPTER 3\n0 霧の港".into();
        let mut held = event(1, "第０３章「霧の港」");
        held.ocr = "1 第三章 霧の港".into();
        let mut menu = event(14, "第3章");
        menu.ocr = "14 CHAPTER 3\n14 CHAPTER 4\n14 決定".into();
        let mut wrong = event(18, "第3章「渡り鳥」");
        wrong.ocr = "18 CHAPTER 3 灯台\n19 CHAPTER 3 渡り鳥".into();
        let mut next = event(80, "第百二十三章「渡り鳥」");
        next.ocr = "80 CHAPTER １２３ 渡り鳥".into();
        write(
            dir.path(),
            vec![
                opening,
                first,
                held,
                menu,
                wrong,
                next,
                event(90, "道を歩く"),
            ],
            Some(95),
        )?;
        assert_eq!(
            fs::read_to_string(dir.path().join("timestamps.txt"))?,
            "0:00 第三章「霧の港」\n1:20 第百二十三章「渡り鳥」\n"
        );
        Ok(())
    }

    #[test]
    fn the_same_chapter_in_different_numerals_does_not_hide_ordinary_scenes() -> Result<()> {
        let dir = tempdir()?;
        let mut first = event(0, "第二十章");
        first.ocr = "0 第二十章".into();
        let mut again = event(80, "第２０章");
        again.ocr = "80 第２０章".into();
        write(
            dir.path(),
            vec![first, event(45, "船に乗る"), again],
            Some(90),
        )?;
        assert!(fs::read_to_string(dir.path().join("timestamps.txt"))?.contains("0:45 船に乗る\n"));
        Ok(())
    }

    #[test]
    fn overflowing_phase_cards_keep_the_last_card_without_filling_from_the_archive() -> Result<()> {
        let dir = tempdir()?;
        let mut opening = event(0, "動画開始");
        opening.basis = "録画の先頭".into();
        let mut rows = vec![opening];
        for i in 1..=240 {
            let subject = if i % 2 == 0 {
                "探索フェーズ"
            } else {
                "交渉フェーズ"
            };
            rows.push(phase_card(i * 4, subject));
        }
        rows.push(event(970, "道を歩く"));
        write(dir.path(), rows, Some(1000))?;
        let paste = fs::read_to_string(dir.path().join("timestamps.txt"))?;
        assert!(text_cost(&paste) <= LIMIT && paste.lines().count() < 241);
        assert!(paste.starts_with("0:00 動画開始\n"));
        assert!(paste.ends_with("16:00 探索フェーズ開始\n"));
        assert!(!paste.contains("道を歩く"));
        Ok(())
    }

    #[test]
    fn a_short_recording_keeps_the_opening_and_archives_passive_pages() -> Result<()> {
        let dir = tempdir()?;
        let mut opening = event(0, "動画開始");
        opening.basis = "録画の先頭".into();
        let guide = |second| {
            let mut e = event(second, "装備の説明");
            e.basis = "手引きのページを表示".into();
            e.ocr = "装備の手引き".into();
            e
        };
        write(
            dir.path(),
            vec![
                opening,
                guide(0),
                event(5, "守衛から鍵を受け取る"),
                guide(9),
            ],
            Some(10),
        )?;
        assert_eq!(
            fs::read_to_string(dir.path().join("timestamps.txt"))?,
            "0:00 動画開始\n0:05 守衛から鍵を受け取る\n"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("timestamps-full.txt"))?
                .lines()
                .count(),
            4
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("evidence.jsonl"))?
                .lines()
                .count(),
            2
        );
        Ok(())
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
        assert_eq!(select(&mut rows), [true, true, true, true, false, true]);
        let mut without: Vec<_> = rows
            .into_iter()
            .enumerate()
            .filter_map(|(i, e)| (i != 3).then_some(e))
            .collect();
        assert!(select(&mut without)[2]);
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
        let frames =
            speech::frames::sample(crate::media::VideoSource::from_path(&video), vec![9, 10])?;
        fs::write(dir.path().join(&rows[3].evidence_image), &frames[&9].jpeg)?;
        crate::chapters::save_report_proofs(
            &mut rows,
            crate::media::VideoSource::from_path(&video),
            dir.path(),
        )?;
        assert_eq!((rows[3].start, rows[3].seen), (9, 10));
        assert_eq!(
            fs::read(dir.path().join(&rows[3].evidence_image))?,
            frames[&10].jpeg
        );
        let cost: usize = [0, 1, 2, 3, 5].iter().map(|&i| line_cost(&rows[i])).sum();
        rows[0].heading.push_str(&"a".repeat(LIMIT - cost));
        write(dir.path(), rows, Some(16))?;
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
    fn learning_about_a_subject_requires_the_named_speakers_continuing_statement() {
        let heading = "旅人と船長の会話で王女の情報が得られる";
        let words = "王女は今夜北の塔にいるそうです";
        let mut row = event(80, heading);
        row.basis = format!("船長と会話し、「{words}」という台詞を聞く");
        row.ocr = format!("78 船長\n79 \n80 えっと…{words}\n81 えっと...{words}");
        assert!(witnessed_conversation(&row));
        row.heading = "船長から王女の情報を得た".into();
        assert!(witnessed_conversation(&row));
        row.heading = "王女の情報を集めるよう依頼される".into();
        assert!(!witnessed_conversation(&row));
        row.heading = heading.into();
        for ocr in [
            format!("78 船長\n79 商人\n80 {words}\n81 {words}"),
            format!("78 船長\n80 商人 えっと…{words}\n81 商人 えっと…{words}"),
            format!("78 船長\n80 {words}\n81 鍵はどこかな"),
            format!("80 {words}\n81 {words}"),
        ] {
            row.ocr = ocr;
            assert!(!witnessed_conversation(&row));
        }
        row.ocr = format!("80 船長 {words}\n81 船長 {words}");
        row.basis = format!("船長と会話し、商人が「{words}」と説明する台詞が出る");
        assert!(!witnessed_conversation(&row));
        row.basis = "船長の台詞が出る".into();
        assert!(!witnessed_conversation(&row));
        for request in [
            "王女の情報を明日までに集めてください",
            "王女はどこにいるか教えて",
            "王女はどこにいるか教えていただきたいです",
            "王女は今どこにいるか知りたいです",
            "王女はどこにいるか知りたいそうです",
            "王女はどうしたのでしょう。私は今も北の塔にいる",
        ] {
            row.ocr = format!("80 船長 {request}\n81 船長 {request}");
            row.basis = format!("船長の台詞「{request}」が出る");
            assert!(!witnessed_conversation(&row));
        }
        for info in [
            "王女は北の塔にいます",
            "王女は古い地図を探してるって言ってましたそれも渡し守のものです",
        ] {
            row.ocr = format!("80 船長 {info}\n81 船長 {info}");
            row.basis = format!("船長の台詞「{info}」が出る");
            assert!(witnessed_conversation(&row));
        }
    }

    #[test]
    fn a_journal_entry_at_the_end_does_not_reserve_space_for_an_unseen_action() {
        let mut rows = vec![
            event(0, "録画開始"),
            event(30, "港で乗船する"),
            event(60, "船員に渡す鍵を探す"),
        ];
        let tabs = "装備 ミッション マップ スキル 設定";
        rows[2].basis = "画面に鍵の依頼が選択されていると表示".into();
        rows[2].ocr = format!("59 {tabs} 追跡開始\n60 {tabs} 港で鍵を探す 追跡開始");
        let space = line_cost(&rows[0]) + line_cost(&rows[2]);
        rows[0].heading.push_str(&"x".repeat(LIMIT - space));
        assert_eq!(select(&mut rows), [true, true, false]);
        rows[1].heading.push_str(&"長".repeat(1500));
        let keep = select(&mut rows);
        assert!(keep[0] && keep[1]);
        assert!(
            rows.iter()
                .zip(keep)
                .filter(|(_, include)| *include)
                .map(|(e, _)| line_cost(e))
                .sum::<usize>()
                <= LIMIT
        );

        rows[2].heading = "ミッション一覧を開く".into();
        assert!(!journal_claim(&rows[2]));
        rows[2].heading = "鍵の回収を依頼された".into();
        rows[2].ocr.push_str("\n60 依頼を受けました");
        assert!(!journal_claim(&rows[2]));
        rows[2].heading = "船長に回収を報告する".into();
        assert!(!journal_claim(&rows[2]));
    }

    #[test]
    fn a_confirmed_quest_receipt_is_the_last_chapter_even_with_spare_space() -> Result<()> {
        let dir = tempdir()?;
        let tabs = "装備 ミッション マップ 設定";
        for (heading, receipt) in [
            ("灯台の依頼を受注", "灯台の依頼を受けました"),
            ("灯台の調査を報告", "灯台の調査を報告しました"),
        ] {
            let mut rows = vec![
                event(0, "動画開始"),
                event(80, &"長".repeat(LIMIT)),
                event(160, heading),
                event(161, "鍵を探す"),
            ];
            rows[2].basis = format!("画面に「{receipt}」と表示");
            rows[2].ocr = format!("160 {tabs} {receipt}");
            rows[3].basis = "画面に鍵の詳細が選択されたと表示".into();
            rows[3].ocr =
                format!("160 {tabs} {receipt}\n161 {tabs} 鍵を探す 追跡開始\n162 {tabs} 追跡開始");
            write(dir.path(), rows, None)?;
            let paste = fs::read_to_string(dir.path().join("timestamps.txt"))?;
            assert!(text_cost(&paste) < LIMIT - 100);
            assert!(paste.ends_with(&format!("2:40 {heading}\n")));
            assert!(
                fs::read_to_string(dir.path().join("timestamps-full.txt"))?
                    .ends_with("2:41 鍵を探す\n")
            );
        }
        Ok(())
    }

    #[test]
    fn exact_limit_and_reserved_punctuation_keep_text_and_evidence_in_sync() -> Result<()> {
        let exact = tempdir()?;
        let heading = format!("{}<2>", "あ".repeat(2494));
        let first = event(0, &heading);
        assert_eq!(line_cost(&first), LIMIT - 1);
        let heading = format!("{heading}!");
        assert_eq!(line_cost(&event(0, &heading)), LIMIT);
        write(exact.path(), vec![event(0, &heading)], None)?;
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
            None,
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
        write(dir.path(), ends.into(), None)?;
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
        write(dir.path(), rows, None)?;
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
        write(dir.path(), events, None)?;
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
        assert_eq!(select(&mut events), [true, true, true, false, true]);
        events[2].start_image = None;
        assert_eq!(select(&mut events), [true, true, false, true, true]);
    }
}
