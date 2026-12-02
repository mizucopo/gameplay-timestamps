//! Check a claimed character entrance against the scene before the name or portrait appeared.
use std::{collections::BTreeMap, sync::LazyLock};

use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::Deserialize;

use crate::{
    analyze::{Analyzer, Event, japanese, save},
    media::{Frame, VideoSource},
    sheet, speech,
};

struct Claim<'a> {
    entrance: &'a str,
    other: Option<String>,
}

fn claim(heading: &str) -> Option<Claim<'_>> {
    let heading = heading.trim_end_matches('。');
    // Only an unquoted, asserted predicate is eligible. Its subject is
    // checked against the speaker separately for the broader verb 現れる.
    if let Some((other, entrance)) = heading.rsplit_once('と')
        && matches!(entrance, "新たな登場人物" | "新しい登場人物")
        && !other.is_empty()
    {
        return Some(Claim {
            entrance,
            other: Some(other.to_owned()),
        });
    }
    if let Some((person, predicate)) = heading.split_once('が')
        && !person.is_empty()
        && !heading.contains(['「', '『', '（', '“'])
        && ["姿を現す", "姿を現した", "現れる", "現れた"]
            .iter()
            .any(|end| {
                predicate
                    .strip_suffix(end)
                    .is_some_and(|place| place.is_empty() || place.ends_with(['に', 'へ', 'で']))
            })
    {
        return Some(Claim {
            entrance: heading,
            other: None,
        });
    }
    let mut quoted = 0usize;
    for (index, ch) in heading.char_indices() {
        match ch {
            '「' | '『' | '（' | '“' => quoted += 1,
            '」' | '』' | '）' | '”' => quoted = quoted.saturating_sub(1),
            '登' if quoted == 0 && heading[index..].starts_with("登場") => {
                let prefix = &heading[..index];
                let nominal = prefix.ends_with('の');
                if !nominal && !prefix.ends_with('が') {
                    continue;
                }
                let end = index + "登場".len();
                let tail = &heading[end..];
                if matches!(tail, "" | "する" | "した") {
                    return Some(Claim {
                        entrance: heading,
                        other: None,
                    });
                }
                let other = if nominal {
                    tail.strip_prefix('と')
                } else {
                    tail.strip_prefix("し、")
                        .or_else(|| tail.strip_prefix("して、"))
                };
                if let Some(other) = other.filter(|s| !s.is_empty())
                    && !["予測", "予想", "予告", "いう"]
                        .iter()
                        .any(|s| other.starts_with(s))
                {
                    // A verbal continuation shares its subject unless it introduces another.
                    let other = if !nominal && !other.contains(['が', 'は']) {
                        format!("{prefix}{other}")
                    } else {
                        other.to_owned()
                    };
                    return Some(Claim {
                        entrance: &heading[..end],
                        other: Some(other),
                    });
                }
            }
            _ => {}
        }
    }
    None
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Observation {
    in_world_entry: bool,
    before: u64,
    visible: u64,
    #[schemars(length(max = 80))]
    movement: String,
    other_visible: bool,
    title_card: bool,
    #[schemars(length(max = 96))]
    other_basis: String,
}

impl Observation {
    fn other_proof(&self, check_card: bool) -> Option<&str> {
        (self.other_visible
            && (!check_card || self.title_card)
            && affirmed(&self.other_basis)
            && affirmed(&outside_quotes(&self.other_basis)))
        .then_some(self.other_basis.as_str())
    }
}

fn affirmed(detail: &str) -> bool {
    let detail = detail.trim().trim_end_matches(['。', '.']);
    japanese(detail)
        && !matches!(detail, "なし" | "無し" | "不明" | "該当なし")
        && ![
            "確認できな",
            "確認できず",
            "確認できません",
            "判別できな",
            "判別できません",
            "判断できな",
            "判断できません",
            "見分けられな",
            "根拠がない",
            "台詞しか",
            "セリフしか",
            "立ち絵しか",
            "表示だけ",
            "台詞だけ",
            "台詞のみ",
            "確認されな",
            "確認されず",
            "確認されません",
            "示されていない",
            "読み取れない",
            "見られない",
            "登場しない",
            "証拠はない",
            "根拠はない",
            "一切",
            "示唆",
            "推測",
            "暗示",
            "かもしれ",
            "と思われ",
        ]
        .iter()
        .any(|term| detail.contains(term))
}

fn outside_quotes(detail: &str) -> String {
    let mut quoted = 0usize;
    detail
        .chars()
        .filter(|ch| match ch {
            '「' | '『' | '“' => {
                quoted += 1;
                false
            }
            '」' | '』' | '”' => {
                quoted = quoted.saturating_sub(1);
                false
            }
            _ => quoted == 0,
        })
        .collect()
}

fn physical_entry(visible: &str) -> bool {
    affirmed(visible)
        && ([
            "歩いて",
            "歩み寄",
            "駆け寄",
            "駆け込",
            "走り込",
            "走って",
            "入って",
            "に入る",
            "へ入る",
            "に入り",
            "へ入り",
            "入室",
            "飛び込",
            "飛び出",
            "飛び降",
            "降り立",
            "舞い降",
            "せり上が",
            "実体化",
        ]
        .iter()
        .any(|verb| visible.contains(verb))
            || visible.contains("から")
                && ["姿を現", "現れ", "出て", "入る", "入り", "降り", "飛来"]
                    .iter()
                    .any(|verb| visible.contains(verb)))
}

fn witnessed(observation: &Observation, frames: &BTreeMap<u64, Frame>, seen: u64) -> bool {
    let (Some(before), Some(after)) = (
        frames.get(&observation.before),
        frames.get(&observation.visible),
    ) else {
        return false;
    };
    observation.in_world_entry
        && before.second < after.second
        && after.second - before.second <= 4
        && after.second <= seen
        && before.jpeg != after.jpeg
        && physical_entry(&outside_quotes(&observation.movement))
}

enum Edit {
    Keep,
    Remove,
    Rename(String, String),
    Replace(Event),
}

fn self_introduction(event: &Event, claim: &Claim<'_>) -> Option<Edit> {
    static SPEECH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:私|わたし|僕|ぼく|俺|おれ)(?:の(?:名前|名|なまえ)は|は)\s*[「『]([^「」『』]{2,24})[」』]\s*(?:と(?:言います|いいます|申します)|です|だ)(?:[！!。\s]|$)"
    ).unwrap()
    });
    let person = claim
        .entrance
        .split_once('が')
        .map(|(name, _)| name)
        .or_else(|| claim.entrance.strip_suffix("の登場"))?;
    let proof = crate::dictionary::Evidence::new(event.seen, &event.ocr, "");
    for line in proof.ocr.lines() {
        let speech = line
            .trim()
            .strip_prefix(person)
            .unwrap_or(line)
            .trim_start();
        if let Some(m) = SPEECH.captures(speech)
            && person.ends_with(&m[1])
        {
            return Some(Edit::Rename(
                format!("{person}が名乗る"),
                format!(
                    "{}秒の画面で本人の名乗り「{}」を確認",
                    event.seen,
                    m[0].trim()
                ),
            ));
        }
    }
    None
}

fn boss_title(event: &Event) -> Option<String> {
    // The opponent verifier has already independently read this opponent's
    // name. Its HUD classification alone does not distinguish the opening card.
    if !event.basis.contains("ボスの戦闘表示を確認") {
        return None;
    }
    let (_, rest) = event.basis.split_once("照合した相手の表記「")?;
    let (name, _) = rest.split_once('」')?;
    let proof = crate::dictionary::Evidence::new(event.seen, &event.ocr, "");
    (event.heading.contains(name)
        && !name.is_empty()
        && proof.ocr.lines().any(|line| line.trim() == name))
    .then(|| format!("{name}の紹介"))
}

fn title_between_fades(
    event: &Event,
    title: &str,
    frames: &BTreeMap<u64, Frame>,
    a: &Analyzer<'_>,
) -> Result<Option<Edit>> {
    let Some(name) = title.strip_suffix("の紹介").filter(|_| a.use_ocr) else {
        return Ok(None);
    };
    let mut fade_before = false;
    let mut fade_after = false;
    for (&time, frame) in frames.range(event.seen.saturating_sub(6)..=event.seen.saturating_add(6))
    {
        if crate::scene::Signal::measure(frame, None)?.dark {
            fade_before |= time < event.seen;
            fade_after |= time > event.seen;
        }
    }
    if !fade_before || !fade_after {
        return Ok(None);
    }
    // A central title between cuts has a different position from a health bar.
    // The second reading must use a different source image of the same card.
    let on_card = |f: &Frame| -> Result<bool> {
        let im = image::load_from_memory_with_format(&f.jpeg, image::ImageFormat::Jpeg)?;
        let (w, h) = (im.width(), im.height());
        let area = im.crop_imm(
            w * 14 / 100,
            h * 30 / 100,
            (w * 72 / 100).max(1),
            (h * 63 / 100).max(1),
        );
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 92).encode_image(&area)?;
        let text = crate::ocr::read(&jpeg, a.ocr_command).unwrap_or_default();
        Ok(text
            .lines()
            .map(str::trim)
            .filter(|line| japanese(line))
            .eq([name]))
    };
    let proof = &frames[&event.seen];
    if on_card(proof)? {
        for (_, adjacent) in
            frames.range(event.seen.saturating_sub(2)..=event.seen.saturating_add(2))
        {
            if adjacent.jpeg != proof.jpeg && on_card(adjacent)? {
                let image = save(a.dir, adjacent)?;
                return Ok(Some(Edit::Rename(
                    title.to_owned(),
                    format!(
                        "暗転に挟まれた紹介画面の中央に「{name}」。{}秒の根拠画像と{}秒の別画像（{image}）で確認",
                        event.seen, adjacent.second
                    ),
                )));
            }
        }
    }
    Ok(None)
}

// A speaker can be describing work they were called in to do. "X requests Y"
// needs an actual request by X, and the named object when the heading gives one.
fn request_clause(heading: &str) -> Option<&str> {
    heading
        .strip_suffix("を依頼")
        .or_else(|| heading.strip_suffix("を頼む"))
}

fn speaker_line<'a>(line: &'a str, speaker: &str) -> Option<&'a str> {
    let rest = line.trim_start().strip_prefix(speaker)?;
    (rest.is_empty()
        || rest.starts_with(char::is_whitespace)
        || rest.starts_with(['「', '『', '：', ':']))
    .then_some(rest)
}

fn attributed_quote<'a>(
    source: &'a str,
    speaker: &str,
    matches: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    let introduction = if speaker.is_empty() {
        "「".to_owned()
    } else {
        format!("{speaker}が「")
    };
    source
        .match_indices(&introduction)
        .filter(|(index, _)| {
            speaker.is_empty()
                || source[..*index]
                    .chars()
                    .next_back()
                    .is_none_or(|ch| ch.is_whitespace() || matches!(ch, '、' | '。' | '：' | ':'))
        })
        .filter_map(|(index, prefix)| source[index + prefix.len()..].split_once('」'))
        .map(|(quote, _)| quote)
        .find(|quote| !quote.is_empty() && matches(quote))
}

fn speaker_at(event: &Event, speaker: &str) -> bool {
    crate::dictionary::Evidence::new(event.seen, &event.ocr, "")
        .ocr
        .lines()
        .any(|line| speaker_line(line, speaker).is_some())
}

fn confirmed_statement(event: &Event, heading: &str) -> Option<Edit> {
    let speaker = heading.strip_suffix("の発言")?;
    let quote = attributed_quote(&event.basis, speaker, japanese)?;
    let proof = crate::dictionary::Evidence::new(event.seen, &event.ocr, "").ocr;
    let spoken = proof.lines().find_map(|line| speaker_line(line, speaker))?;
    let mut basis = format!(
        "{}秒の根拠画像（{}）の話者欄に「{speaker}」",
        event.seen, event.evidence_image
    );
    if spoken.contains(quote) {
        basis.push_str(&format!("、台詞に「{quote}」と表示"));
    } else {
        basis.push_str("。元の観察でも同じ話者の発言を確認");
    }
    Some(Edit::Rename(heading.to_owned(), basis))
}

enum Request {
    AtProof(String),
    InObservation,
}

fn spoken_request(event: &Event, clause: &str) -> Option<Request> {
    let (speaker, object) = clause.split_once('が').unwrap_or(("", clause));
    let proof = crate::dictionary::Evidence::new(event.seen, &event.ocr, "").ocr;
    let (target, action) = object.rsplit_once('の').unwrap_or(("", object));
    let utterance = |words: &str| {
        [
            "てくれ",
            "でくれ",
            "てほし",
            "て欲し",
            "てください",
            "でください",
            "お願い",
            "を頼む",
            "を頼みた",
            "もらいた",
            "もらえ",
            "てもら",
            "手伝って",
            "依頼したい",
        ]
        .iter()
        .any(|request| words.contains(request))
            && ![
                "と言われ",
                "と頼まれ",
                "と依頼され",
                "って頼まれ",
                "ように言われ",
            ]
            .iter()
            .any(|past| words.contains(past))
            && words.contains(target)
            && !action.is_empty()
            && (words.contains(action)
                || action == "修理" && ["直して", "直せ", "修繕"].iter().any(|w| words.contains(w))
                || action == "解錠" && ["鍵を開け", "錠を開け"].iter().any(|w| words.contains(w)))
    };
    if let Some(line) = proof.lines().find(|line| {
        if speaker.is_empty() {
            utterance(line)
        } else {
            speaker_line(line, speaker).is_some_and(utterance)
        }
    }) {
        return Some(Request::AtProof(line.to_owned()));
    }
    // Also works with OCR disabled when the first visual observation recorded
    // the actual speaker and a literal on-screen request.
    attributed_quote(&event.basis, speaker, utterance).map(|_| Request::InObservation)
}

fn secondary_supported(event: &Event, heading: &str) -> bool {
    if let Some(clause) = request_clause(heading) {
        return spoken_request(event, clause).is_some();
    }
    if heading.ends_with("の発言") {
        return confirmed_statement(event, heading).is_some();
    }
    let action = heading
        .split_once('が')
        .map_or(heading, |(_, action)| action);
    let mut words = action
        .split(['の', 'を', 'に', 'と', 'へ', '、'])
        .filter(|s| !s.is_empty());
    let Some(topic) = words.next() else {
        return false;
    };
    let verb = words.next_back().unwrap_or(topic);
    let mut source = crate::dictionary::Evidence::new(event.seen, &event.ocr, "").ocr;
    for quote in event
        .basis
        .split('「')
        .skip(1)
        .filter_map(|s| s.split_once('」').map(|p| p.0))
    {
        source.push('\n');
        source.push_str(quote);
    }
    // An observer's interpretation of dialogue is not an independent second
    // source. Keep the literal words, or a separately described visible action.
    for clause in outside_quotes(&event.basis).split(['、', '。']) {
        if affirmed(clause)
            && ![
                "登場",
                "台詞",
                "セリフ",
                "告げ",
                "話す",
                "発言",
                "語る",
                "示唆",
                "テキスト",
                "と表示",
            ]
            .iter()
            .any(|word| clause.contains(word))
        {
            source.push('\n');
            source.push_str(clause);
        }
    }
    let supports = |word: &str| {
        source.contains(word)
            || word == "開始"
                && ["始ま", "始め", "始まる", "始まり", "スタート", "開幕"]
                    .iter()
                    .any(|term| source.contains(term))
    };
    supports(topic) && supports(verb)
}

fn confirmed_dialogue(event: &Event, claim: &Claim<'_>) -> Edit {
    claim
        .other
        .as_deref()
        .and_then(|heading| confirmed_statement(event, heading))
        .or_else(|| self_introduction(event, claim))
        .unwrap_or(Edit::Remove)
}

fn supported_without_review(event: &Event, claim: &Claim<'_>) -> Edit {
    if let Some(heading) = claim.other.as_deref()
        && let Some(Request::AtProof(quote)) =
            request_clause(heading).and_then(|clause| spoken_request(event, clause))
    {
        return Edit::Rename(
            heading.to_owned(),
            format!("{}秒の画面で依頼の台詞「{quote}」を確認", event.seen),
        );
    }
    confirmed_dialogue(event, claim)
}

fn event_claim(event: &Event) -> Option<Claim<'_>> {
    let claim = claim(&event.heading)?;
    if !claim.entrance.contains("登場")
        && let Some((person, _)) = claim.entrance.split_once('が')
        && !speaker_at(event, person)
        && attributed_quote(&event.basis, person, japanese).is_none()
    {
        // A rift on the map or an encounter announcement can also 現れる.
        return None;
    }
    Some(claim)
}

fn inspect(event: &Event, a: &Analyzer<'_>, video: VideoSource<'_>) -> Result<Edit> {
    let Some(mut claim) = event_claim(event) else {
        return Ok(Edit::Keep);
    };
    // A nameplate or a dialogue portrait can fool a second observation in the
    // same way. A standing body or two figures already facing each other do
    // not independently establish any change either.
    let original = outside_quotes(&event.basis);
    let check_entrance = physical_entry(&original);
    if !check_entrance
        && let Some(statement) = claim
            .other
            .as_deref()
            .and_then(|heading| confirmed_statement(event, heading))
    {
        return Ok(statement);
    }
    let card = claim.other.is_none().then(|| boss_title(event)).flatten();
    let check_card = card.is_some();
    claim.other = claim
        .other
        .or(card)
        .filter(|heading| check_card || secondary_supported(event, heading));
    if !check_entrance && claim.other.is_none() {
        return Ok(supported_without_review(event, &claim));
    }
    let mut times = Vec::new();
    for t in [event.start, event.seen] {
        times.extend([
            t.saturating_sub(4),
            t.saturating_sub(2),
            t.saturating_sub(1),
            t,
        ]);
    }
    times.push(event.seen.saturating_add(1));
    if check_card {
        times.extend(event.seen.saturating_sub(6)..=event.seen.saturating_add(6));
    }
    let frames = speech::frames::sample(video, times)?;
    ensure!(
        frames.contains_key(&event.seen),
        "登場候補の根拠画像がありません（{}秒）",
        event.seen
    );
    if let Some(title) = claim.other.as_deref().filter(|_| check_card)
        && let Some(card) = title_between_fades(event, title, &frames, a)?
    {
        return Ok(card);
    }
    let panels: Vec<_> = frames.values().collect();
    let prompt = format!(
        r#"元映像を時間順に並べた。各画像の左上は再生秒。確認する仮説は「{}」。名前に対応する人物自身が、同じ場所のゲーム世界に新たに入った、出現した、その動きを現物の画面で追えるか。前のコマで既にいた小さなフィールド上の人物も確かめる。台詞・名前・HPゲージ・立ち絵・顔アップ・カメラの切替・メニューの選択が出ただけでは入場の根拠にならない。実際に入場を確認した場合、in_world_entry は true、before は入場直前の画像の秒、visible は直後の画像の秒（4秒以内、{}秒以下）。movement に誰がどこからどう入ったのかを書く。見分けられなければ false、before と visible は 0、movement は空文字。
別に確認する見出しは「{}」。{}秒の画像に、その人物・対象・行動を直接示す台詞か動作がある場合だけ other_visible を true にし、それを other_basis に書く。見出しが「なし」、予測、通常の会話、示唆だけの場合は false と空文字。title_card はこの秒に名指しのボス紹介専用カットで大きな名前が新たに出る場合だけ true。戦闘中のHP表示、会話の話者欄、メニューなら false。記載は日本語で。"#,
        claim.entrance,
        event.seen,
        claim.other.as_deref().unwrap_or("なし"),
        event.seen
    );
    let image = sheet::render(&panels, 3, 512)?;
    let observation: Observation = match a.model.infer(&prompt, &image) {
        Ok(observation) => observation,
        Err(error)
            if error.downcast_ref::<std::io::Error>().is_some()
                || error.downcast_ref::<tempfile::PersistError>().is_some() =>
        {
            return Err(error);
        }
        Err(error) => {
            eprintln!(
                "{}秒の登場の追加確認に失敗しました。元画面で確認済みの事実を使います（{error}）",
                event.seen
            );
            return Ok(supported_without_review(event, &claim));
        }
    };
    let other = claim
        .other
        .as_deref()
        .zip(observation.other_proof(check_card));
    let entrance =
        (check_entrance && witnessed(&observation, &frames, event.seen)).then_some(&observation);
    if entrance.is_none() && other.is_none() {
        return Ok(confirmed_dialogue(event, &claim));
    }
    let mut basis = String::new();
    let mut seen = event.seen;
    let mut evidence_image = event.evidence_image.clone();
    if let Some(entry) = entrance {
        let before = save(a.dir, &frames[&entry.before])?;
        let after = if other.is_none() {
            crate::speech::save_replacement(a.dir, event, &frames[&entry.visible])?
        } else {
            save(a.dir, &frames[&entry.visible])?
        };
        basis = format!(
            "{}秒（{}）から{}秒（{}）の原画で入場を確認。{}",
            entry.before,
            before,
            entry.visible,
            after,
            entry.movement.trim()
        );
        if other.is_none() {
            seen = entry.visible;
            evidence_image = after;
        }
    }
    if let Some((_, detail)) = other {
        basis.push_str(&format!("{}秒の画面で確認。{}", event.seen, detail.trim()));
    }
    let heading = match (entrance, other) {
        (Some(_), Some(_)) => &event.heading,
        (Some(_), None) => claim.entrance,
        (None, Some((other, _))) => other,
        (None, None) => unreachable!(),
    };
    let start = event.start.min(seen);
    let start_image = if start < event.start {
        Some(evidence_image.clone())
    } else {
        event.start_image.clone()
    };
    // Adjacent OCR and a verified spelling from the old proof belong to that frame.
    let (screen_label, ocr) = if seen == event.seen {
        (event.screen_label.clone(), event.ocr.clone())
    } else {
        let text = if a.use_ocr {
            crate::ocr::read(&frames[&seen].jpeg, a.ocr_command).unwrap_or_default()
        } else {
            String::new()
        };
        (
            None,
            text.lines()
                .map(|line| format!("{seen} {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    };
    Ok(Edit::Replace(Event {
        start,
        seen,
        heading: heading.to_owned(),
        basis,
        start_image,
        evidence_image,
        screen_label,
        ocr,
    }))
}

pub(crate) fn verify(
    events: &mut Vec<Event>,
    analyzer: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<()> {
    let edits = events
        .iter()
        .map(|event| {
            inspect(event, analyzer, video)
                .with_context(|| format!("{}秒の登場場面を確認できません", event.seen))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut edits = edits.into_iter();
    events.retain_mut(
        |event| match edits.next().expect("one decision per observation") {
            Edit::Keep => true,
            Edit::Remove => false,
            Edit::Rename(heading, basis) => {
                event.heading = heading;
                event.basis = basis;
                true
            }
            Edit::Replace(revised) => {
                *event = revised;
                true
            }
        },
    );
    events.sort_by_key(|event| event.start);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spoken_prediction_or_quoted_quest_title_is_not_an_entrance() {
        for h in [
            "隊長が王の登場を予測",
            "王が登場するかもしれない",
            "依頼「王の登場」を受注",
            "『王が登場』と語る",
            "王が広場に姿を現すかもしれない",
            "噂「王が広場に現れる」について語る",
            "魚の図鑑登場",
        ] {
            assert!(claim(h).is_none(), "{h}");
        }
        let c = claim("隊長が登場し、灯台の修理を依頼").unwrap();
        assert_eq!(c.entrance, "隊長が登場");
        assert_eq!(c.other.as_deref(), Some("隊長が灯台の修理を依頼"));
        assert_eq!(
            claim("隊長が登場し、姫が扉を開く")
                .unwrap()
                .other
                .as_deref(),
            Some("姫が扉を開く")
        );
        assert!(claim("旅商人の登場").unwrap().other.is_none());
    }

    #[test]
    fn a_named_speaker_appearing_in_dialogue_is_distinct_from_an_encounter_or_map_notice() {
        let mut event = Event {
            start: 12,
            seen: 15,
            heading: "騎士が道具屋に現れる".into(),
            basis: "騎士が「頼んだぞ」と話す".into(),
            start_image: None,
            evidence_image: String::new(),
            screen_label: None,
            ocr: "15 騎士 頼んだぞ".into(),
        };
        assert!(event_claim(&event).is_some());
        event.heading = "騎士が広場に姿を現した".into();
        assert!(event_claim(&event).is_some());
        event.heading = "騎士の発言と新たな登場人物".into();
        let c = event_claim(&event).unwrap();
        assert!(
            matches!(confirmed_dialogue(&event, &c), Edit::Rename(h, basis)
            if h == "騎士の発言" && basis.contains("頼んだぞ"))
        );
        event.ocr = "14 騎士 頼んだぞ\n15 騎士".into();
        assert!(matches!(
            confirmed_statement(&event, "騎士の発言"),
            Some(Edit::Rename(_, basis)) if basis.contains("15秒") && !basis.contains("頼んだぞ")
        ));
        event.ocr = "15 騎士長 頼んだぞ".into();
        assert!(confirmed_statement(&event, "騎士の発言").is_none());
        for subject in ["裂け目", "魔物の群れ"] {
            event.heading = format!("{subject}が現れる");
            event.ocr = format!("15 {subject}が現れた！");
            event.basis = format!("画面に「{subject}が現れた！」と表示");
            assert!(event_claim(&event).is_none(), "{subject}");
        }
    }

    #[test]
    fn a_witness_needs_two_distinct_source_images_from_the_same_short_interval() {
        assert!(
            serde_json::from_str::<Observation>(
                r#"{"in_world_entry":true,"other_visible":false,"title_card":false}"#
            )
            .is_err()
        );
        let frames: BTreeMap<_, _> = [(0, 0), (9, 1), (10, 1), (11, 2)]
            .into_iter()
            .map(|(second, byte)| {
                (
                    second,
                    Frame {
                        second,
                        jpeg: vec![byte],
                    },
                )
            })
            .collect();
        let check = |before, visible| {
            let o = Observation {
                in_world_entry: true,
                before,
                visible,
                movement: "旅商人が扉から歩いて店に入る".into(),
                other_visible: false,
                title_card: false,
                other_basis: String::new(),
            };
            witnessed(&o, &frames, 11)
        };
        assert!(check(9, 11));
        for pair in [(0, 11), (9, 10), (10, 8), (11, 11), (11, 12)] {
            assert!(!check(pair.0, pair.1));
        }
    }

    #[test]
    fn a_speaker_label_map_or_boss_card_is_not_evidence_of_entering() {
        for basis in [
            "画面中央に名前が出て、人物が登場する",
            "話者名の横に立ち絵が現れた",
            "地図のアイコンと名前が表示される",
            "元画像のボス名と戦闘中のHPを確認",
            "扉から歩いてきたことは確認できない",
            "商人が「昨夜、扉から歩いてきた」と台詞を表示",
        ] {
            assert!(!physical_entry(&outside_quotes(basis)), "{basis}");
        }
        assert!(physical_entry("騎士が門から歩いて広場に入ってくる"));
        for basis in [
            "なし",
            "確認できない",
            "台詞しか見えない",
            "解錠の出来事は確認されない。工具は一切登場しない。",
            "台詞から冒険の開始を示唆する",
        ] {
            assert!(!affirmed(basis), "{basis}");
        }
        assert!(affirmed("隊長が「灯台を直してほしい」と頼む"));
    }

    #[test]
    fn a_secondary_action_needs_positive_evidence_and_an_intro_card_is_distinct_from_a_combat_hud()
    {
        let mut o = Observation {
            in_world_entry: false,
            before: 0,
            visible: 0,
            movement: String::new(),
            other_visible: false,
            title_card: false,
            other_basis: "商人から依頼書を受け取る".into(),
        };
        assert!(o.other_proof(false).is_none());
        o.other_visible = true;
        assert!(o.other_proof(false).is_some());
        assert!(o.other_proof(true).is_none());
        o.title_card = true;
        o.other_basis = "暗転して相手の姿と専用の称号が画面中央に出る".into();
        assert!(o.other_proof(true).is_some());
        o.other_basis = "依頼は確認されない。名前が出ただけ。".into();
        assert!(o.other_proof(false).is_none());
    }

    #[test]
    fn the_person_receiving_a_call_is_not_the_one_requesting_the_job() {
        let mut e = Event {
            start: 30,
            seen: 31,
            heading: "船長が登場し、灯台の修理を依頼".into(),
            basis: "船長が話す".into(),
            start_image: None,
            evidence_image: String::new(),
            screen_label: None,
            ocr: "30 客 誰か呼ぶように\n31 船長 修理の達人である俺が呼び出された".into(),
        };
        let heading = "船長が灯台の修理を依頼";
        assert!(!secondary_supported(&e, heading));
        e.ocr = "31 客 灯台を修理してくれ".into();
        assert!(!secondary_supported(&e, heading));
        e.ocr = "31 船長 別の船を修理してくれ".into();
        assert!(!secondary_supported(&e, heading));
        e.ocr = "31 船長 灯台で水を飲んでくれ".into();
        assert!(!secondary_supported(&e, heading));
        assert!(!secondary_supported(&e, "船長が修理を依頼"));
        e.ocr = "31 船長代理 灯台を修理してくれ".into();
        assert!(!secondary_supported(&e, heading));
        e.ocr = "31 船長 灯台を修理してくれ".into();
        assert!(secondary_supported(&e, heading));
        assert!(matches!(
            supported_without_review(&e, &claim(&e.heading).unwrap()),
            Edit::Rename(_, basis) if basis.contains("灯台を修理してくれ")
        ));
        e.ocr.clear();
        e.basis = "船長が「灯台を修理してほしい」と頼む。".into();
        assert!(secondary_supported(&e, heading));
        assert!(matches!(
            supported_without_review(&e, &claim(&e.heading).unwrap()),
            Edit::Remove
        ));
        e.basis = "副船長が「灯台を直してほしい」と頼む。".into();
        assert!(!secondary_supported(&e, heading));
        e.basis = "船長が「灯台を直してほしい」と頼む。".into();
        assert!(secondary_supported(&e, heading));
        e.basis = "船長が出発の時だと告げる".into();
        e.ocr = "31 船長 そうだな。".into();
        assert!(!secondary_supported(&e, "冒険の開始"));
        e.ocr = "31 新たな冒険の始まり".into();
        assert!(secondary_supported(&e, "冒険の開始"));
        e.basis = "人物の台詞「よし、開いた」が表示".into();
        e.ocr = "31 隊長 よし、開いた".into();
        assert!(!secondary_supported(&e, "時間の謎を解明"));
        e.ocr = "31 時間の謎を解明した".into();
        assert!(secondary_supported(&e, "時間の謎を解明"));
    }

    #[test]
    fn a_confirmed_self_introduction_survives_an_unavailable_appearance_review() {
        let mut e = Event {
            start: 12,
            seen: 14,
            heading: "村長ハルが登場".into(),
            basis: "村長が名乗る".into(),
            start_image: None,
            evidence_image: String::new(),
            screen_label: None,
            ocr: "14 私の名前は『ハル』と言います！".into(),
        };
        let c = claim(&e.heading).unwrap();
        assert!(
            matches!(supported_without_review(&e, &c), Edit::Rename(h, _) if h == "村長ハルが名乗る")
        );
        e.ocr = "14 村長の名前は『ハル』です".into();
        assert!(matches!(supported_without_review(&e, &c), Edit::Remove));
        e.ocr = "14 私の名前は『別人』です".into();
        assert!(matches!(supported_without_review(&e, &c), Edit::Remove));
        e.ocr = "13 私の名前は『ハル』です\n14 村長ハル".into();
        assert!(matches!(supported_without_review(&e, &c), Edit::Remove));
    }
}
