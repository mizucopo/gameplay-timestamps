//! Confirm field pickups and gifts from the recording's own HUD and receipt text.
mod gift;
mod hud;
mod reread;

use std::{collections::BTreeSet, path::Path, sync::LazyLock};

use anyhow::Result;
use image::{DynamicImage, codecs::jpeg::JpegEncoder};
use regex::Regex;

use crate::{
    analyze::{Analyzer, Event},
    evidence::timed_lines,
    media::Frame,
    ocr,
    speech::frames::sample,
};

/// Lightweight nominations from the existing whole-recording screen sweep.
/// OCR and full-size proof images are obtained from the original playback seconds.
#[derive(Default)]
pub(crate) struct Drops {
    ribbons: BTreeSet<u64>,
    messages: BTreeSet<u64>,
    speakers: BTreeSet<u64>,
}

impl Drops {
    pub(crate) fn observe(&mut self, frame: &Frame, image: &DynamicImage) {
        let Some(rgb) = image.as_rgb8() else { return };
        if hud::stacked_ribbons(rgb) {
            self.ribbons.insert(frame.second);
        }
        match gift::panel(rgb) {
            Some(gift::Panel::Speech) => {
                self.speakers.insert(frame.second);
            }
            Some(gift::Panel::Message) => {
                self.messages.insert(frame.second);
            }
            None => (),
        }
    }
}

fn recognize(img: &DynamicImage, command: Option<&Path>) -> Result<String> {
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 94).encode_image(img)?;
    ocr::read(&bytes, command)
}

fn valid_name(name: &str) -> bool {
    (2..=30).contains(&name.chars().count())
        && crate::analyze::japanese(name)
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, 'ー' | '・' | '々' | '＝'))
}

struct Reading {
    frame: Frame,
    name: String,
    text: String,
}

fn witnessed(
    first: &Reading,
    proof: &Reading,
    start: &Frame,
    basis: String,
    dir: &Path,
) -> Result<Event> {
    let ocr = [first, proof]
        .into_iter()
        .flat_map(|r| {
            r.text
                .lines()
                .map(|line| format!("{} {line}", r.frame.second))
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Event {
        start: start.second,
        seen: proof.frame.second,
        heading: format!("「{}」を入手", first.name),
        basis,
        start_image: Some(crate::analyze::save(dir, start)?),
        evidence_image: crate::analyze::save(dir, &proof.frame)?,
        screen_label: (first.frame.jpeg != proof.frame.jpeg).then(|| first.name.clone()),
        ocr,
    })
}

/// Hold only the first sighting and one corroborating image of the same
/// continuous display, even if play is paused for a long time.
fn repeated(
    video: &Path,
    seeds: impl IntoIterator<Item = u64>,
    kind: &str,
    mut read: impl FnMut(&Frame) -> Result<Option<(String, String)>>,
    event: impl Fn(&Reading, &Reading) -> Result<Event>,
) -> Result<Vec<Event>> {
    let seconds: Vec<_> = seeds
        .into_iter()
        .flat_map(|t| t.saturating_sub(1)..=t + 1)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut result = Vec::new();
    let (mut first, mut proof): (Option<Reading>, Option<Reading>) = (None, None);
    let mut last = None;
    let mut warned = false;
    for chunk in seconds.chunks(48) {
        for frame in sample(video, chunk.to_vec())?.into_values() {
            let t = frame.second;
            let words = match read(&frame) {
                Ok(v) => v,
                Err(e) => {
                    if !warned {
                        eprintln!("{t}秒の{kind}を再読できません ({e})");
                        warned = true;
                    }
                    None
                }
            };
            let current = words.map(|(name, text)| Reading { frame, name, text });
            if let Some((start, next)) = first.as_ref().zip(current.as_ref())
                && last == t.checked_sub(1)
                && start.name == next.name
            {
                if proof.is_none() || next.frame.jpeg != start.frame.jpeg {
                    proof = current;
                }
            } else {
                if let Some((start, end)) = first.as_ref().zip(proof.take()) {
                    result.push(event(start, &end)?);
                }
                first = current;
            }
            last = Some(t);
        }
    }
    if let Some((start, end)) = first.as_ref().zip(proof) {
        result.push(event(start, &end)?);
    }
    Ok(result)
}

fn acquisition(heading: &str) -> bool {
    ["入手", "獲得", "取得", "手に入れ", "受け取"]
        .iter()
        .any(|term| heading.contains(term))
}

fn same_receipt(heading: &str, item: &str) -> bool {
    let title = heading.trim_end_matches(['。', '！', '!']);
    let Some(label) = [
        "を手に入れた",
        "を手に入れる",
        "を受け取った",
        "を受け取る",
        "を入手する",
        "を獲得する",
        "を取得する",
        "を入手",
        "を獲得",
        "を取得",
        "の入手",
        "の獲得",
        "の取得",
    ]
    .iter()
    .find_map(|suffix| title.strip_suffix(suffix)) else {
        return false;
    };
    label == item
        || label
            .strip_suffix('」')
            .and_then(|s| s.rsplit_once('「'))
            .is_some_and(|(_, name)| name == item)
        || label
            .strip_suffix('』')
            .and_then(|s| s.rsplit_once('『'))
            .is_some_and(|(_, name)| name == item)
}

/// A recipe cursor shows owned/required quantities even for unavailable
/// recipes. Keep the original observation in the full list.
pub(crate) fn requirements_only(e: &Event) -> bool {
    let craft = ["開発", "製作", "作成", "合成", "制作"];
    let craft_claim = acquisition(&e.heading) || craft.iter().any(|w| e.heading.contains(w));
    // An equipment catalog can put an unlock objective under the cursor.
    // Require the observation to identify the displayed heading as a condition.
    let condition = e.screen_label.is_none()
        && (["入手条件", "解放条件", "達成条件"]
            .iter()
            .any(|word| e.basis.contains(word))
            || e.basis.contains("選択可能") && e.heading.ends_with("する"))
        && e.basis.contains(&format!("「{}」", e.heading));
    if !craft_claim && !condition {
        return false;
    }
    let screen = crate::dictionary::Evidence::new(e.seen, &e.ocr, "").ocr;
    let compact = screen.split_whitespace().collect::<String>();
    if [
        "を手に入れた",
        "を入手した",
        "を入手しました",
        "を獲得した",
        "開発を開始した",
        "開発を開始しました",
        "を開発した",
        "を開発しました",
        "開発完了",
        "製作完了",
        "作成しました",
    ]
    .iter()
    .any(|s| compact.contains(s))
    {
        return false;
    }
    if condition && screen.contains(&e.heading) {
        let equipment_tabs = [
            "ウェア",
            "スタイル",
            "装備",
            "武器",
            "防具",
            "アクセサリー",
            "ガジェット",
        ];
        let tabs = equipment_tabs
            .iter()
            .filter(|&&tab| screen.split_whitespace().any(|word| word == tab))
            .count();
        if screen.contains("入手条件") || tabs >= 2 {
            return true;
        }
    }
    if !craft_claim {
        return false;
    }
    static COST: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[0-9０-９]+\s*[/／]\s*[0-9０-９]+").unwrap());
    let costs = COST.find_iter(&screen).count();
    let picker = |line: &str| {
        let s = line.split_whitespace().collect::<String>();
        (s.contains("必要な数") && (s.contains("持っている数") || s.contains("所持数")))
            || s.contains("レシピを選択")
            || (craft.iter().any(|w| s.contains(w))
                && s.contains("どの")
                && s.contains(['？', '?']))
    };
    (costs > 0 && picker(&screen))
        || (costs > 1
            && timed_lines(e.seen, &e.ocr).any(|(t, line)| t.abs_diff(e.seen) <= 2 && picker(line)))
}

pub(crate) fn supplement(
    events: &mut Vec<Event>,
    a: &Analyzer<'_>,
    video: &Path,
    drops: Drops,
) -> Result<()> {
    if !a.use_ocr {
        return Ok(());
    }
    let mut found = hud::confirm(drops.ribbons, events, a, video)?;
    found.extend(gift::confirm(&drops.messages, &drops.speakers, a, video)?);
    for event in found {
        if let Some(item) = event
            .heading
            .strip_prefix('「')
            .and_then(|s| s.strip_suffix("」を入手"))
        {
            events.retain(|old| {
                !(old.seen.abs_diff(event.seen) <= 3 && same_receipt(&old.heading, item))
            });
        }
        events.push(event);
    }
    events.sort_by_key(|e| e.start);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(heading: &str, screen: &str) -> Event {
        Event {
            start: 20,
            seen: 20,
            heading: heading.into(),
            basis: "表示".into(),
            start_image: None,
            evidence_image: String::new(),
            screen_label: None,
            ocr: screen.into(),
        }
    }

    #[test]
    fn claimed_crafting_needs_more_than_a_selection_and_ingredient_counts() {
        let title = "銀のつるぎの開発開始";
        assert!(requirements_only(&claim(
            title,
            "20 どの武器を開発する？ 鉱石 10/ 4 600/ 2000"
        )));
        assert!(requirements_only(&claim(
            "鉱石を入手",
            "19 装備のレシピを選択\n20 鉱石 10/ 4 7/ 2"
        )));
        assert!(!requirements_only(&claim(
            title,
            "19 どの武器を開発する？\n20 開発を開始しました 10/4 7/2"
        )));
        assert!(!requirements_only(&claim(
            title,
            "14 どの武器を開発する？\n20 10/4 7/2"
        )));
        assert!(!requirements_only(&claim(
            "銀のつるぎを装備",
            "20 どの武器を開発する？ 10/4"
        )));
    }

    #[test]
    fn a_quoted_unlock_condition_belongs_to_the_equipment_catalog() {
        let title = "遺跡を3回クリアする";
        let mut event = claim(title, "20 武器 防具 遺跡を3回クリアする");
        event.basis = format!("「{title}」の達成条件を表示");
        assert!(requirements_only(&event));
        event.ocr = "19 武器 防具\n20 遺跡を3回クリアする".into();
        assert!(!requirements_only(&event));
        event.ocr = "20 武器 防具 遺跡を3回クリアする 銀のかぎを入手した".into();
        assert!(!requirements_only(&event));
        event.basis = format!("「{title}」と表示され、装備が選択可能になっている");
        event.ocr = "20 遺跡を3回クリアする ウェア ガジェット".into();
        assert!(requirements_only(&event));
        event.ocr = "20 遺跡を3回クリアする".into();
        assert!(!requirements_only(&event));
    }

    #[test]
    fn coalescing_requires_the_same_named_object_and_completed_action() {
        assert!(same_receipt("宝箱から「月の石」を手に入れた！", "月の石"));
        assert!(same_receipt("月の石を獲得", "月の石"));
        for other in [
            "青い月の石を獲得",
            "素材「青い月の石」を入手",
            "月の石を入手する方法",
            "月の石をかざした",
            "月の石を入手して祭壇を開く",
        ] {
            assert!(!same_receipt(other, "月の石"));
        }
    }
}
