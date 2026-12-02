//! Link a confirmed completion card to the conversation fulfilling the named request.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use crate::{
    analyze::{Analyzer, Event, save},
    description::{report_recipient, witnessed_reply},
    dictionary::Evidence,
    editor,
    evidence::timed_lines,
    media::{Frame, VideoSource},
    meetings::subtitle,
    notice, ocr,
    scene::Signal,
    speech::frames::sample,
};

// Bound native rereads of a long conversation. Time alone never joins two chapters.
const MAX_SCENE: u64 = 12 * 60;
const SAMPLE_STEP: usize = 8;

struct Request<'a> {
    client: &'a str,
    targets: BTreeSet<&'a str>,
}

fn name(word: &str) -> bool {
    (1..=32).contains(&word.chars().count())
        && word.chars().all(|c| c.is_alphanumeric() || c == '・')
}

// Read the requester and, for a search or visit, its named target from the
// same form as the title. A quest journal can establish those roles but can
// never establish the time at which the player actually met either person.
fn request<'a>(title: &str, screens: impl Iterator<Item = &'a str>) -> Option<Request<'a>> {
    let mut clients = BTreeSet::new();
    let mut targets = BTreeSet::new();
    for screen in screens {
        let Some((prefix, fields)) = screen.split_once(title) else {
            continue;
        };
        if !prefix.is_empty() && !prefix.ends_with(char::is_whitespace) {
            continue;
        }
        let Some(client) = ["依頼人", "依頼主", "依頼者", "発注者"]
            .iter()
            .find_map(|label| fields.trim_start().strip_prefix(label))
            .and_then(|text| {
                text.trim_start_matches([' ', '　', '：', ':', '\n'])
                    .split_whitespace()
                    .next()
            })
            .filter(|s| name(s))
        else {
            continue;
        };
        let goal = ["達成条件", "クリア条件", "成功条件", "目標"]
            .iter()
            .find_map(|label| fields.split_once(label))
            .and_then(|(_, text)| {
                text.trim_start_matches([' ', '　', '：', ':', '\n'])
                    .split_whitespace()
                    .next()
            });
        if goal.is_none() && !fields.contains("報酬") {
            continue;
        }
        clients.insert(client);
        if let Some(target) = goal.and_then(|objective| {
            [
                "を捜す",
                "を探す",
                "を訪ねる",
                "と話す",
                "に会う",
                "に報告する",
            ]
            .iter()
            .find_map(|action| objective.strip_suffix(action))
        }) && name(target)
            && target != client
        {
            targets.insert(target);
        }
    }
    (clients.len() == 1).then(|| Request {
        client: clients.pop_first().unwrap(),
        targets,
    })
}

impl<'a> Request<'a> {
    fn people(&self) -> impl Iterator<Item = &'a str> {
        std::iter::once(self.client).chain(self.targets.iter().copied())
    }

    fn speaker<'s>(&self, screen: &'s str) -> Option<(&'a str, &'s str)> {
        self.people()
            .find_map(|person| subtitle(screen.lines(), person).map(|words| (person, words)))
    }
}

fn dialogue(screen: &str) -> bool {
    screen.contains("スキップ")
        || screen.lines().any(|line| {
            line.contains(['。', '！', '？', '!', '?', '、'])
                && line.chars().filter(|c| ('ぁ'..='ん').contains(c)).count() >= 2
        })
}

fn field_or_menu(screen: &str) -> bool {
    screen.lines().any(|s| {
        matches!(
            s.trim(),
            "マップ"
                | "地図"
                | "現在地"
                | "クエスト一覧"
                | "依頼一覧"
                | "装備変更"
                | "ファストトラベル"
        )
    }) || crate::chapters::menu_tabs(screen)
}

struct Exchange<'a> {
    floor: u64,
    first_speaker: u64,
    speakers: BTreeSet<&'a str>,
}

fn exchange<'a>(
    request: &Request<'a>,
    words: &BTreeMap<u64, String>,
    notice: u64,
) -> Option<Exchange<'a>> {
    let mut first_speaker = None;
    let mut speakers = BTreeSet::new();
    let mut last = notice;
    let mut floor = 0;
    for (&second, screen) in words.range(..notice).rev() {
        // Brief silent cuts, narration and reward screens can separate speech
        // from the card. Returning to play or losing the dialogue trail ends it.
        if last - second > 40 || (field_or_menu(screen) && notice - second > SAMPLE_STEP as u64) {
            floor = second.saturating_add(1);
            break;
        }
        if let Some((speaker, _)) = request.speaker(screen) {
            first_speaker = Some(second);
            speakers.insert(speaker);
            last = second;
        } else if dialogue(screen)
            || request
                .people()
                .any(|name| screen.lines().any(|line| line.trim() == name))
        {
            last = second;
        }
    }
    speakers.contains(request.client).then_some(Exchange {
        floor,
        first_speaker: first_speaker?,
        speakers,
    })
}

struct Opening<'a> {
    start: u64,
    spoken: u64,
    speaker: &'a str,
    quote: String,
}

// Require the transition into a cutscene and two nearby pictures of the
// quest participant speaking. Mid-conversation cuts cannot supply an onset.
fn opening<'a>(
    request: &Request<'a>,
    words: &BTreeMap<u64, String>,
    light: &BTreeMap<u64, u32>,
) -> Option<Opening<'a>> {
    let (first, (speaker, first_words)) = words
        .iter()
        .find_map(|(&t, text)| request.speaker(text).map(|s| (t, s)))?;
    let (second, next_words) = words
        .range(first + 1..=first + 3)
        .find_map(|(&t, text)| subtitle(text.lines(), speaker).map(|s| (t, s)))?;
    let (spoken, quote) =
        if next_words.starts_with(first_words) && next_words.len() > first_words.len() {
            (second, next_words)
        } else {
            (first, first_words)
        };
    for (&start, &level) in light.range(first.saturating_sub(8)..first) {
        if level > 8 || start == 0 {
            continue;
        }
        if light.get(&(start - 1)).is_none_or(|l| *l <= level + 8)
            || light.get(&first).is_none_or(|l| *l <= level + 8)
        {
            continue;
        }
        let introduced = words
            .range(start..=first)
            .any(|(_, text)| text.contains("スキップ"));
        if introduced && !words.range(start..first).any(|(_, s)| field_or_menu(s)) {
            return Some(Opening {
                start,
                spoken,
                speaker,
                quote: quote.to_owned(),
            });
        }
    }
    None
}

// A dialogue heading can name the very outcome summarized alongside the
// completion card (e.g. the two participants making up). Require its action
// in a sentence on that card; the quest name and persistent HUD are insufficient.
fn shared_outcome(row: &Event, request: &Request<'_>, card: &str) -> bool {
    let Some((subject, verb)) = row.heading.split_once('が') else {
        return false;
    };
    let Some((a, b)) = subject.split_once('と') else {
        return false;
    };
    let Some(action) = verb.strip_suffix("する").filter(|s| s.chars().count() >= 2) else {
        return false;
    };
    ((a == request.client && request.targets.contains(b))
        || (b == request.client && request.targets.contains(a)))
        && card
            .lines()
            .any(|line| line.contains(action) && dialogue(line))
        && [
            row.seen,
            row.seen.saturating_sub(1),
            row.seen.saturating_add(1),
        ]
        .into_iter()
        .any(|t| {
            [a, b].into_iter().any(|person| {
                subtitle(
                    timed_lines(row.seen, &row.ocr)
                        .filter_map(|(time, line)| (time == t).then_some(line)),
                    person,
                )
                .is_some()
            })
        })
}

// A quoted screen can end mid-sentence at the observation's length limit.
// A separately described movement, a changed location, or a second source
// of evidence makes the observation more than a transcription of the HUD.
fn only_screen_quote(basis: &str, screen: &str, goal: &str) -> bool {
    let Some((location, quoted)) = basis.split_once(['「', '『']) else {
        return false;
    };
    if !location.starts_with("画面") || !location.ends_with(['に', 'は']) {
        return false;
    }
    let quote = match quoted.split_once(['」', '』']) {
        Some((quote, rest))
            if matches!(
                rest.trim_end_matches('。'),
                "と表示" | "と表示される" | "と表示されている" | "と書かれている"
            ) =>
        {
            quote
        }
        None => quoted,
        _ => return false,
    };
    quote.contains(goal)
        && screen
            .split_whitespace()
            .collect::<String>()
            .contains(&quote.split_whitespace().collect::<String>())
}

fn tracked_claim<'a>(heading: &'a str, title: &str) -> Option<(&'a str, bool)> {
    if let Some((_, route)) = heading.split_once('が')
        && (route.ends_with("へ向かう") || route.ends_with("に向かう"))
    {
        return Some((route, false));
    }
    let (goal, rest) = heading.strip_prefix('「')?.split_once('」')?;
    (goal != title
        && matches!(
            rest,
            "の依頼が更新される" | "の依頼がクリアされる" | "の依頼を達成" | "の依頼を完了"
        ))
    .then_some((goal, true))
}

fn tracked_only(
    row: &Event,
    screen: &str,
    title: &str,
    card: &str,
    before: &BTreeSet<&str>,
) -> bool {
    let Some((goal, phase)) = tracked_claim(&row.heading, title) else {
        return false;
    };
    row.start == row.seen
        && row.screen_label.is_none()
        && only_screen_quote(&row.basis, screen, goal)
        && notice::only_completion(card, title)
        && card.lines().any(|line| line.trim() == goal)
        && (!phase || before.contains(goal))
        && timed_lines(row.seen, &row.ocr).any(|(t, line)| {
            t.abs_diff(row.seen) <= 2
                && t != row.seen
                && line.split_whitespace().any(|word| word == goal)
        })
}

struct Revision {
    start: Frame,
    spoken: u64,
    speaker: String,
    quote: String,
    reason: String,
    duplicates: Vec<usize>,
}

fn trace(
    events: &[Event],
    screens: &[String],
    card: &Event,
    title: &str,
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<Option<Revision>> {
    let Some(request) = request(
        title,
        events
            .iter()
            .zip(screens)
            .filter(|(row, _)| row.seen < card.seen)
            .map(|(_, s)| s.as_str()),
    ) else {
        return Ok(None);
    };
    let floor = events
        .iter()
        .filter(|row| {
            row.seen < card.seen
                && (notice::confirmed_notice(row).is_some()
                    || editor::resumes_play(row)
                    || (row.screen_label.as_deref() == Some(title)
                        && row.heading.starts_with("依頼「")))
        })
        .map(|row| row.seen + 1)
        .max()
        .unwrap_or(0)
        .max(card.seen.saturating_sub(MAX_SCENE));
    // Only reread video when an observed conversation contains a speaker from the form.
    let Some(witness) = events
        .iter()
        .zip(screens)
        .filter(|(row, screen)| {
            (floor..card.seen).contains(&row.seen) && request.speaker(screen).is_some()
        })
        .map(|(row, _)| row.seen)
        .min()
    else {
        return Ok(None);
    };
    let lower = floor.max(witness.saturating_sub(40));
    let seconds: Vec<_> = (lower..=card.seen).rev().step_by(SAMPLE_STEP).collect();
    let mut words = BTreeMap::new();
    for chunk in seconds.chunks(48) {
        for (t, frame) in sample(video, chunk.to_vec())? {
            words.insert(t, ocr::read(&frame.jpeg, a.ocr_command)?);
        }
    }
    let Some(scene) = exchange(&request, &words, card.seen) else {
        return Ok(None);
    };
    let end = scene.first_speaker.saturating_add(3).min(card.seen);
    let mut frames = sample(
        video,
        (floor
            .max(scene.floor)
            .max(scene.first_speaker.saturating_sub(32))..=end)
            .collect(),
    )?;
    let mut close = BTreeMap::new();
    let mut light = BTreeMap::new();
    for (&t, frame) in &frames {
        close.insert(t, ocr::read(&frame.jpeg, a.ocr_command)?);
        light.insert(t, Signal::measure(frame, None)?.mean);
    }
    let Some(intro) = opening(&request, &close, &light) else {
        return Ok(None);
    };
    if intro.start >= card.start {
        return Ok(None);
    }
    let reported = events
        .iter()
        .flat_map(|row| timed_lines(row.seen, &row.ocr))
        .filter(|(t, _)| (floor.max(intro.start.saturating_sub(180))..intro.start).contains(t))
        .filter(|(_, text)| {
            text.split_whitespace()
                .any(|word| report_recipient(word) == Some(request.client))
        })
        .map(|(t, _)| t)
        .max();
    let reason = if intro.speaker == request.client
        && let Some(t) = reported
    {
        format!("{t}秒に「{}に報告」の目標", request.client)
    } else if request.targets.contains(intro.speaker) && scene.speakers.contains(intro.speaker) {
        format!(
            "依頼の目標に「{}」、続く会話に依頼人「{}」を確認",
            intro.speaker, request.client
        )
    } else {
        return Ok(None);
    };
    let card_text = words
        .get(&card.seen)
        .map(String::as_str)
        .unwrap_or_default();
    let before: BTreeSet<_> = events
        .iter()
        .flat_map(|row| timed_lines(row.seen, &row.ocr))
        .filter(|(t, _)| (floor.max(intro.start.saturating_sub(180))..intro.start).contains(t))
        .flat_map(|(_, line)| line.split_whitespace())
        .collect();
    let shown = card.start.saturating_sub(1)..=card.seen.saturating_add(1);
    let mut duplicates = Vec::new();
    for (i, row) in events.iter().enumerate().filter(|(_, row)| {
        row.screen_label.is_none()
            && row.start >= intro.start
            && (intro.start..=card.seen.saturating_add(1)).contains(&row.seen)
    }) {
        let report = reported.is_some()
            && intro.speaker == request.client
            && row.heading.contains(request.client)
            && ["報告", "感謝", "お礼", "礼を"]
                .iter()
                .any(|word| row.heading.contains(word))
            && witnessed_reply(row, request.client).is_some()
            && (row.start.abs_diff(intro.start) <= 1
                || screens[i].contains("報告")
                || screens[i].contains("依頼の件"));
        if report
            || shared_outcome(row, &request, card_text)
            || shown.contains(&row.seen)
                && tracked_only(row, &screens[i], title, card_text, &before)
        {
            duplicates.push(i);
        }
    }
    Ok(frames.remove(&intro.start).map(|start| Revision {
        start,
        spoken: intro.spoken,
        speaker: intro.speaker.to_owned(),
        quote: intro.quote,
        reason,
        duplicates,
    }))
}

pub(crate) fn reconcile(
    events: &mut Vec<Event>,
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<()> {
    if !a.use_ocr
        || !events
            .iter()
            .any(|row| matches!(notice::confirmed_notice(row), Some((_, "完了"))))
    {
        return Ok(());
    }
    let screens: Vec<_> = events
        .iter()
        .map(|row| Evidence::new(row.seen, &row.ocr, "").ocr)
        .collect();
    let mut remove = BTreeSet::new();
    for index in 0..events.len() {
        let row = &events[index];
        let Some((title, "完了")) = notice::confirmed_notice(row) else {
            continue;
        };
        let revision = match trace(events, &screens, row, title, a, video) {
            Ok(Some(revision)) => revision,
            Ok(None) => continue,
            Err(error) => {
                eprintln!("{}秒の依頼完了の導入を照合できません ({error})", row.seen);
                continue;
            }
        };
        let row = &mut events[index];
        row.start_image = Some(save(a.dir, &revision.start)?);
        row.start = revision.start.second;
        row.basis.push_str(&format!(
            "。{}。{}秒の暗転で会話に入り、{}秒に「{}」の台詞「{}」を確認",
            revision.reason, row.start, revision.spoken, revision.speaker, revision.quote
        ));
        row.ocr.push_str(&format!(
            "\n{} {} {}",
            revision.spoken, revision.speaker, revision.quote
        ));
        remove.extend(revision.duplicates);
    }
    let mut i = 0;
    events.retain(|_| {
        let keep = !remove.contains(&i);
        i += 1;
        keep
    });
    events.sort_by_key(|row| row.start);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TITLE: &str = "灯台の届け物";
    const FORM: &str = "灯台の届け物\n依頼人：灯台守\n報酬　銀貨\n達成条件　渡し守を訪ねる";

    #[test]
    fn binds_people_to_the_same_quest_form() {
        let form = request(TITLE, [FORM].into_iter()).unwrap();
        assert_eq!(form.client, "灯台守");
        assert!(form.targets.contains("渡し守"));
        assert!(request("届け物", [FORM].into_iter()).is_none());
        let other = FORM.replace("灯台守", "細工師");
        assert!(request(TITLE, [FORM, &other].into_iter()).is_none());
        assert!(request(TITLE, ["灯台の届け物 依頼人：灯台守"].into_iter()).is_none());
    }

    #[test]
    fn follows_narration_and_silent_turns_but_stops_at_gameplay_or_a_gap() {
        let form = request(TITLE, [FORM].into_iter()).unwrap();
        let mut words = BTreeMap::from([
            (8, "渡し守\nこの荷物を見つけたよ。".into()),
            (32, "灯台守".into()),
            (64, "やっと届いたんだ。".into()),
            (96, "灯台守\n本当にありがとう。".into()),
        ]);
        assert_eq!(exchange(&form, &words, 104).unwrap().first_speaker, 8);
        words.insert(42, "マップ".into());
        let scene = exchange(&form, &words, 104).unwrap();
        assert_eq!((scene.floor, scene.first_speaker), (43, 96));
        assert!(!scene.speakers.contains("渡し守"));
        words.remove(&42);
        words.remove(&64);
        assert_eq!(exchange(&form, &words, 104).unwrap().first_speaker, 96);
        assert!(exchange(&form, &words, 156).is_none());
    }

    #[test]
    fn an_opening_needs_a_fade_cutscene_control_and_corroborated_speaker() {
        let form = request(TITLE, [FORM].into_iter()).unwrap();
        let light = BTreeMap::from([(51, 70), (52, 3), (53, 42), (54, 38), (55, 38)]);
        let mut words = BTreeMap::from([
            (51, "地図".into()),
            (53, "スキップ".into()),
            (54, "灯台守\nお届けを".into()),
            (55, "灯台守\nお届けを待っていたよ。".into()),
        ]);
        let intro = opening(&form, &words, &light).unwrap();
        assert_eq!((intro.start, intro.spoken), (52, 55));
        assert_eq!(intro.quote, "お届けを待っていたよ。");
        words.insert(55, "商人\n灯台守が待っていたよ。".into());
        assert!(opening(&form, &words, &light).is_none());
        words.insert(55, "灯台守\nお届けを待っていたよ。".into());
        words.insert(53, "地図".into());
        assert!(opening(&form, &words, &light).is_none());
    }

    #[test]
    fn merges_only_the_participants_outcome_echoed_on_the_card() {
        let form = request(TITLE, [FORM].into_iter()).unwrap();
        let mut row = Event {
            start: 240,
            seen: 240,
            heading: "灯台守と渡し守が和解する".into(),
            basis: String::new(),
            ocr: "241 灯台守 よく会いに来てくれたね。".into(),
            start_image: None,
            evidence_image: String::new(),
            screen_label: None,
        };
        let card = "依頼完了\n灯台の届け物\n二人がようやく和解できたね！";
        assert!(shared_outcome(&row, &form, card));
        assert!(!shared_outcome(&row, &form, "依頼完了\n和解を見届ける"));
        row.heading = "灯台守が渡し守に謝罪する".into();
        assert!(!shared_outcome(&row, &form, card));
        row.heading = "商人と渡し守が和解する".into();
        assert!(!shared_outcome(&row, &form, card));
        row.heading = "灯台守と渡し守が和解する".into();
        row.ocr = "241 商人 渡し守が来てくれたそうだ。".into();
        assert!(!shared_outcome(&row, &form, card));
    }

    #[test]
    fn a_tracking_goal_on_the_card_is_not_evidence_of_travel_or_another_phase() {
        let card = "QUEST CLEAR\n灯台の届け物\n港へ向かう\n渡し守を訪ねる";
        let mut event = Event {
            start: 200,
            seen: 200,
            heading: "船長が港へ向かう".into(),
            basis: "画面下部に「QUEST CLEAR 灯台の届け物 港へ向かう".into(),
            ocr: "200 QUEST CLEAR 灯台の届け物 港へ向かう 渡し守を訪ねる\n201 港へ向かう 渡し守を訪ねる".into(),
            start_image: None,
            evidence_image: String::new(),
            screen_label: None,
        };
        let before = BTreeSet::from(["渡し守を訪ねる"]);
        assert!(tracked_only(&event, card, TITLE, card, &before));
        event.basis = "画面に「港へ向かう」と表示され、船長が門を通って港へ入る。".into();
        assert!(!tracked_only(&event, card, TITLE, card, &before));
        event.heading = "「渡し守を訪ねる」の依頼が更新される".into();
        event.basis = "画面に「渡し守を訪ねる」と表示される。".into();
        assert!(tracked_only(&event, card, TITLE, card, &before));
        assert!(!tracked_only(&event, card, TITLE, card, &BTreeSet::new()));
        let second_phase = format!("{card}\nクエスト更新\n渡し守を訪ねる");
        assert!(!tracked_only(&event, card, TITLE, &second_phase, &before));
        event.ocr.truncate(event.ocr.find('\n').unwrap());
        assert!(!tracked_only(&event, card, TITLE, card, &before));
    }
}
