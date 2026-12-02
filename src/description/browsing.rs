//! Discard passive reference pages from the pasteable list, keeping their evidence in full.
use std::{collections::BTreeSet, sync::LazyLock};

use regex::Regex;

use crate::{analyze::Event, dictionary::Evidence, evidence::timed_lines, item, map};

fn mentions(text: &str, terms: &[&str]) -> bool {
    terms.iter().any(|term| text.contains(term))
}

fn describes_view(title: &str) -> bool {
    let action = title.trim_end_matches("する").trim_end_matches("される");
    [
        "紹介",
        "確認",
        "案内",
        "解説",
        "説明",
        "情報",
        "概要",
        "詳細",
        "閲覧",
        "選択",
        "表示",
        "を読む",
        "を見る",
        "を調べる",
    ]
    .iter()
    .any(|word| action.ends_with(word))
        || title
            .split_once(['：', ':'])
            .is_some_and(|(label, _)| ["場所の紹介", "地点情報", "施設案内"].contains(&label))
}

fn reference_update(heading: &str) -> bool {
    static UPDATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:(?:(?P<topic>[^、。]+)の)?",
            r"(?:人物リスト|人物一覧|人物情報|人物図鑑|プロフィール|資料|用語集)",
            r"(?:「[^」]+」|『[^』]+』)?[がの]?|「[^」]+」の詳細が資料に)",
            r"更新(?:通知(?:を確認)?|され(?:ました|る|た)?)?",
            r"(?:、(?:[^、。]+の)?(?:プロフィール|内容|詳細)[がを]",
            r"(?:段階的に)?表示(?:される|された|する)?)?[。！!]?$",
        ))
        .unwrap()
    });
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:入手|獲得|取得|手に入れる|受け取[りる])(?:方法|手順|条件|履歴|先|場所)")
            .unwrap()
    });
    // A model can repeat a reference-update heading after the notice has
    // disappeared. Archive the claim even if the visible page has moved on.
    UPDATE.captures(heading).is_some_and(|parts| {
        parts.name("topic").is_none_or(|topic| {
            let topic = topic.as_str();
            !item::acquisition(&REFERENCE.replace_all(topic, ""))
                && !mentions(
                    topic,
                    &["発見し", "解放し", "開始し", "発見と", "解放と", "開始と"],
                )
        })
    })
}

// When a map's title is lost to OCR, other named sites remain visible around
// the selected site's description. A single place name is equally common in play.
fn map_index(event: &Event, proof: &str) -> bool {
    if map::cursor_control(proof)
        || (mentions(&event.basis, &["地図", "マップ"])
            && mentions(
                proof,
                &["拠点地図", "世界地図", "ワールドマップ", "エリアマップ"],
            ))
    {
        return true;
    }
    let sites: BTreeSet<_> = proof
        .split_whitespace()
        .filter(|word| {
            word.chars().count() >= 2
                && word.chars().all(char::is_alphabetic)
                && word.ends_with([
                    '村', '町', '城', '駅', '橋', '門', '関', '峠', '丘', '森', '湖', '島', '山',
                    '谷', '港', '原', '跡',
                ])
        })
        .collect();
    if sites.len() < 3 {
        return false;
    }
    let navigation = |text: &str| mentions(text, &["メニュー", "全図", "目標ピン", "地図を閉じる"]);
    navigation(proof)
        || timed_lines(event.seen, &event.ocr).any(|(t, line)| {
            t.abs_diff(event.seen) == 1
                && navigation(line)
                && line.split_whitespace().any(|word| sites.contains(word))
        })
}

fn service_question(event: &Event, proof: &str) -> bool {
    // The same invitation must be on the proof frame and in the observation.
    // A service mentioned earlier in a conversation does not establish its subject.
    static INVITATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:利用|使用|使)(?:したい(?:の|ですか|か)?|しますか|されますか|しませんか|いたい(?:の|ですか|か)?|いますか)[？?]").unwrap()
    });
    mentions(&event.heading, &["利用", "使い方", "使用", "施設"])
        && INVITATION.find_iter(proof).any(|q| {
            event
                .basis
                .contains(q.as_str().trim_end_matches(['？', '?']))
        })
}

pub(super) fn registration(proof: &str) -> bool {
    mentions(
        proof,
        &[
            "登録されました",
            "追加されました",
            "解放されました",
            "開放されました",
        ],
    )
}

pub(super) fn browsing_only(event: &Event) -> bool {
    if item::requirements_only(event) || item::fishing_archive_only(event) {
        return true;
    }
    if event.screen_label.is_some() {
        return false;
    }
    if map::movement_destination(&event.heading).is_some()
        && timed_lines(event.seen, &event.ocr)
            .any(|(second, line)| second == event.seen && line.contains("移動先を選んでください"))
    {
        return true;
    }
    if reference_update(&event.heading) {
        return true;
    }
    if super::progress::arrival_claim(event).is_some() {
        return true;
    }
    if !describes_view(&event.heading) {
        return false;
    }
    let proof = Evidence::new(event.seen, &event.ocr, "").ocr;
    if proof.is_empty() || super::quest_change(&proof) || registration(&proof) {
        return false;
    }
    let guide = ["手引き", "マニュアル", "操作ガイド", "操作説明", "ヘルプ"]
        .iter()
        .any(|name| proof.contains(name) && event.basis.contains(name))
        && mentions(
            &event.basis,
            &["画面", "メニュー", "ページ", "テキスト", "一覧"],
        );
    guide || map_index(event, &proof) || service_question(event, &proof)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(title: &str, observation: &str, ocr: &str) -> Event {
        Event {
            start: 9,
            seen: 10,
            heading: title.into(),
            basis: observation.into(),
            start_image: None,
            evidence_image: "frames/10.jpg".into(),
            ocr: ocr.into(),
            screen_label: None,
        }
    }

    #[test]
    fn a_reference_page_or_map_index_needs_evidence_at_the_proof() {
        let mut guide = row(
            "旅支度のヒントを見る",
            "手引きのページに旅支度の項目が表示される",
            "9 旅の手引き\n10 旅の手引き 装備を整えよう",
        );
        assert!(browsing_only(&guide));
        guide.ocr = "9 旅の手引き\n10 町の入口".into();
        assert!(!browsing_only(&guide));

        let mut map = row(
            "港の概要",
            "画面に地名と説明が表示される",
            "10 青の森 西の港 石の橋 木の実が採れる森\n11 西の港 東の丘 大陸全図",
        );
        assert!(browsing_only(&map));
        map.ocr = "9 青の森 西の港 石の橋 メニュー\n10 西の港".into();
        assert!(!browsing_only(&map));
        map.ocr = "10 青の森 青の森 青の森 メニュー".into();
        assert!(!browsing_only(&map));
    }

    #[test]
    fn the_destination_prompt_keeps_only_the_independent_arrival_in_the_overview() {
        let mut travel = row(
            "岬の港へ移動",
            "画面の地名表示",
            "10 岬の港 移動先を選んでください。",
        );
        assert!(browsing_only(&travel));
        travel.ocr = "9 岬の港 移動先を選んでください。\n10 198X年8月7日午後 《島》岬の港".into();
        assert!(!browsing_only(&travel));
    }

    #[test]
    fn passive_reference_updates_keep_their_full_evidence_without_hiding_progress()
    -> anyhow::Result<()> {
        let mut events = vec![
            row("動画開始", "録画の先頭", ""),
            row(
                "資料の更新通知",
                "更新ページを開くボタン",
                "10 《資料》が更新されました！",
            ),
            row(
                "「旅人」の人物情報が更新された",
                "港での会話に戻った",
                "10 港に着いたね！",
            ),
            row(
                "人物リストが更新され、船長のプロフィールが表示",
                "人物リストの閲覧",
                "10 人物リスト",
            ),
            row(
                "「帆船」の資料が更新され、詳細が段階的に表示される",
                "資料の閲覧",
                "10 資料",
            ),
            row(
                "「貝殻」の発見と資料更新",
                "貝殻を発見した表示",
                "10 《貝殻》を発見しました！ 更新ページを開く",
            ),
            row(
                "「航海」シナリオ開始",
                "開始カード",
                "10 「航海」 はじめる 更新ページを開く",
            ),
            row(
                "貝殻を入手して帆船の資料が更新された",
                "入手の表示",
                "10 貝殻を入手しました！",
            ),
            row(
                "クエスト「桟橋の修理」進捗更新",
                "クエストの更新通知",
                "10 クエスト更新 桟橋の修理",
            ),
        ];
        for (t, event) in events.iter_mut().enumerate() {
            event.start = t as u64;
        }
        let mut expected_archive = Vec::new();
        for event in &events {
            serde_json::to_writer(&mut expected_archive, event)?;
            expected_archive.push(b'\n');
        }
        let dir = tempfile::tempdir()?;
        super::super::write(dir.path(), events, None)?;
        let published = std::fs::read_to_string(dir.path().join("timestamps.txt"))?;
        assert_eq!(
            published.lines().collect::<Vec<_>>(),
            [
                "0:00 動画開始",
                "0:05 「貝殻」の発見と資料更新",
                "0:06 「航海」シナリオ開始",
                "0:07 貝殻を入手して帆船の資料が更新された",
                "0:08 クエスト「桟橋の修理」進捗更新",
            ]
        );
        let archived = std::fs::read(dir.path().join("evidence-full.jsonl"))?;
        assert_eq!(archived, expected_archive);
        Ok(())
    }

    #[test]
    fn actual_acquisitions_and_reference_entries_have_different_publication_rules() {
        for title in [
            "貝殻を手に入れて帆船の資料が更新された",
            "貝殻の入手に伴い帆船の資料が更新された",
            "船員から貝殻を受け取って帆船の資料が更新された",
        ] {
            assert!(!browsing_only(&row(
                title,
                "貝殻の入手を確認",
                "10 貝殻を入手しました"
            )));
        }
        for title in [
            "貝殻の入手方法の資料が更新された",
            "貝殻の受け取り方法の資料が更新された",
        ] {
            assert!(browsing_only(&row(
                title,
                "画面に更新通知が表示される",
                "10 《資料》が更新されました！"
            )));
        }
    }

    #[test]
    fn an_invitation_to_use_a_service_is_distinct_from_using_it_or_receiving_a_lead() {
        let mut inn = row(
            "宿泊施設の案内",
            "宿主が「客室を利用されますか？」と尋ねる",
            "10 宿主 客室を利用されますか？",
        );
        assert!(browsing_only(&inn));
        inn.heading = "宿で休息を取る".into();
        assert!(!browsing_only(&inn));
        inn.heading = "宿泊施設の情報".into();
        inn.basis = "宿主から客の足取りを聞いた".into();
        assert!(!browsing_only(&inn));
        inn.ocr = "9 客室を利用されますか？\n10 船長は北の港にいました".into();
        assert!(!browsing_only(&inn));

        let unlock = row(
            "移動先の登録を確認",
            "地図で依頼と報酬を確認",
            "10 ワールドマップ 依頼を受けました",
        );
        assert!(!browsing_only(&unlock));
    }
}
