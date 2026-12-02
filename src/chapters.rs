//! Check the final headings against their own screen evidence before fitting the description.
use std::path::Path;

use anyhow::Result;

use crate::media::VideoSource;
use crate::{analyze::Event, description, evidence::timed_lines, map, notice, speech};

fn screen_at(row: &Event, second: u64) -> String {
    timed_lines(row.seen, &row.ocr)
        .filter_map(|(stamp, text)| (stamp == second).then_some(text))
        .collect::<Vec<_>>()
        .join("\n")
}

fn adjacent_reading(row: &Event, matches: impl Fn(&str) -> bool) -> Option<u64> {
    [row.seen.checked_sub(1), row.seen.checked_add(1)]
        .into_iter()
        .flatten()
        .find(|&second| matches(&screen_at(row, second)))
}

fn shows_card(row: &Event, second: u64, place: &str) -> bool {
    // A destination in the HUD or a sentence can remain on screen across many
    // different actions. A location card is the name itself, sometimes with an
    // English title on the same line.
    let label = |text: &str| {
        let text = text.trim();
        text == place
            || text.strip_suffix(place).is_some_and(|english| {
                english.ends_with(char::is_whitespace)
                    && english.trim().chars().all(|c| {
                        c.is_ascii_alphabetic()
                            || c.is_ascii_whitespace()
                            || matches!(c, '-' | '\'')
                    })
            })
    };
    timed_lines(row.seen, &row.ocr).any(|(stamp, text)| stamp == second && label(text))
}

fn repeats_card(earlier: &Event, later: &Event) -> bool {
    if earlier.heading != later.heading
        || earlier.screen_label != later.screen_label
        || earlier.start.abs_diff(later.start) > 3
        || !(earlier.seen..=earlier.seen.saturating_add(3)).contains(&later.seen)
    {
        return false;
    }
    if later.seen - earlier.seen <= 1
        && let Some(phase) = notice::confirmed_notice(earlier)
        && notice::confirmed_notice(later) == Some(phase)
    {
        return true;
    }
    let Some(place) = map::movement_destination(&earlier.heading) else {
        return false;
    };
    shows_card(earlier, earlier.seen, place)
        && shows_card(later, later.seen, place)
        && (earlier.seen..=later.seen)
            .all(|sec| shows_card(earlier, sec, place) || shows_card(later, sec, place))
}

pub(crate) fn menu_tabs(screen: &str) -> bool {
    let tabs = [
        "装備",
        "マップ",
        "バッグ",
        "スキル",
        "データバンク",
        "マニュアル",
        "設定",
    ];
    tabs.iter().filter(|tab| screen.contains(**tab)).count() >= 3
}

fn acceptance_notice(screen: &str) -> bool {
    [
        "受注しました",
        "依頼を受けました",
        "依頼受注",
        "クエスト受注",
        "依頼開始",
        "クエスト開始",
        "QUEST START",
        "QUEST ACCEPTED",
    ]
    .iter()
    .any(|word| screen.contains(word))
}

fn mission_log_action(event: &Event, screen: &str) -> bool {
    if acceptance_notice(screen) {
        return false;
    }
    // An entry under the cursor, or consecutive screens of the mission log,
    // describes the task even when the player has not accepted or performed it.
    let highlighted = [
        "項目が選択",
        "項目を選択",
        "項目にカーソル",
        "ミッションが選択",
    ]
    .iter()
    .any(|term| event.basis.contains(term));
    // During a quick scroll OCR can miss the tab bar on the proof frame.
    // Require the named selected entry there and the tab bar on both sides.
    if !menu_tabs(screen) {
        let entry = event
            .basis
            .split_once('「')
            .and_then(|(_, text)| text.split_once('」'));
        let flanked_by_menus = event
            .seen
            .checked_sub(1)
            .zip(event.seen.checked_add(1))
            .is_some_and(|(before, after)| {
                menu_tabs(&screen_at(event, before)) && menu_tabs(&screen_at(event, after))
            });
        if !highlighted
            || !entry.is_some_and(|(title, _)| !title.is_empty() && screen.contains(title))
            || !flanked_by_menus
        {
            return false;
        }
    }
    let browsing =
        adjacent_reading(event, |text| menu_tabs(text) && text.contains("ミッション")).is_some();
    (highlighted || browsing)
        && (map::movement_destination(&event.heading).is_some()
            || [
                "を捜す",
                "を探す",
                "を調査する",
                "を調査",
                "を回収する",
                "の承諾",
                "の依頼",
            ]
            .iter()
            .any(|action| event.heading.ends_with(action)))
}

fn status_only(event: &Event) -> bool {
    if event.start == 0 || event.screen_label.is_some() {
        return false;
    }
    let screen = screen_at(event, event.seen);
    if matches!(
        event.heading.as_str(),
        "セーブ" | "自動セーブ" | "オートセーブ"
    ) {
        // A HUD icon that appears between two field screens is not a chapter
        // for choosing a slot and saving. Keep the latter's separate evidence.
        return matches!(screen.trim(), "セーブ中" | "セーブ中…" | "セーブ中...")
            && !["スロット", "上書き", "セーブしますか", "保存しますか"]
                .iter()
                .any(|s| event.ocr.contains(s) || event.basis.contains(s));
    }
    (matches!(
        event.heading.as_str(),
        "ゲーム内メニューの表示" | "ゲーム内メニューを開く"
    ) && screen.contains("プレイ中")
        && screen.contains("ユーザー切替"))
        || (matches!(event.heading.as_str(), "探索の開始" | "探索開始")
            && ["地図", "マップ"]
                .iter()
                .any(|menu| event.basis.contains(menu))
            && matches!(screen.trim(), "Aしらべる" | "A しらべる" | "A 調べる"))
        || mission_log_action(event, &screen)
}

fn registered_destination(screen: &str) -> Option<&str> {
    let text = screen.trim_start().strip_prefix("ファストトラベル先")?;
    let rest = ["が追加されました", "が登録されました", "を登録しました"]
        .iter()
        .find_map(|message| text.strip_prefix(message))?
        .trim_start_matches([' ', '　', '。', '：', ':', '\n']);
    let name = if let Some(title) = rest.strip_prefix('「') {
        title.split_once('」')?.0
    } else {
        rest.strip_prefix('『')?.split_once('』')?.0
    }
    .trim();
    (!name.is_empty() && !name.contains(['\n', '「', '『'])).then_some(name)
}

fn correct_travel_notice(row: &mut Event) {
    if row.screen_label.is_some()
        || !["依頼受注", "クエスト受注", "依頼を受注", "クエストを受注"]
            .iter()
            .any(|claim| row.heading.contains(claim))
    {
        return;
    }
    let screen = screen_at(row, row.seen);
    let Some(place) = registered_destination(&screen) else {
        return;
    };
    // An acceptance and a waypoint can genuinely appear together. Correct
    // only a waypoint announcement repeated on a second, identified frame.
    if acceptance_notice(&screen)
        || crate::quest::is_offer_screen(&screen)
        || !row.basis.contains("ファストトラベル")
    {
        return;
    }
    let neighbor = adjacent_reading(row, |words| registered_destination(words) == Some(place));
    if let Some(second) = neighbor {
        row.heading = format!("ファストトラベル先「{place}」を解放");
        row.basis = format!(
            "{}秒のファストトラベル先の登録通知に「{place}」を表示。{second}秒にも同じ通知と地名を確認",
            row.seen
        );
        row.start = row.seen;
        row.start_image = Some(row.evidence_image.clone());
    }
}

pub(crate) fn consolidate(events: &mut Vec<Event>) {
    // Compare neighbouring original observations, including the middle frame
    // of a long-held card. A different action between two visits breaks the run.
    let mut keep = vec![true];
    keep.extend(events.windows(2).map(|w| !repeats_card(&w[0], &w[1])));
    let mut keep = keep.into_iter();
    events.retain_mut(|row| {
        correct_travel_notice(row);
        keep.next() == Some(true) && !status_only(row)
    });
    events.sort_by_key(|row| row.start);
}

pub(crate) fn save_report_proofs(
    events: &mut [Event],
    video: VideoSource<'_>,
    dir: &Path,
) -> Result<()> {
    let updates = description::report_proof_updates(events);
    if updates.is_empty() {
        return Ok(());
    }
    let frames = speech::frames::sample(video, updates.iter().map(|&(_, sec)| sec).collect())?;
    for (index, second) in updates {
        let Some(frame) = frames.get(&second) else {
            continue;
        };
        let row = &mut events[index];
        row.evidence_image = speech::save_replacement(dir, row, frame)?;
        // Untimed first lines refer to the old proof even after the pointer moves.
        row.ocr = timed_lines(row.seen, &row.ocr)
            .map(|(stamp, words)| format!("{stamp} {words}"))
            .collect::<Vec<_>>()
            .join("\n");
        row.seen = second;
        row.basis = format!(
            "{}。{second}秒に報告相手の台詞を確認",
            row.basis.trim_end_matches('。')
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(t: u64, heading: &str, text: &str) -> Event {
        Event {
            start: t,
            seen: t,
            heading: heading.into(),
            basis: String::new(),
            ocr: format!("{t} {text}"),
            start_image: Some(format!("frames/{t:08}.jpg")),
            evidence_image: format!("frames/{t:08}.jpg"),
            screen_label: None,
        }
    }

    #[test]
    fn a_continuous_bilingual_card_is_one_arrival_and_a_new_action_breaks_it() {
        let card = |t| event(t, "旧市街へ移動", "OLD CITY 旧市街");
        let mut rows = vec![
            card(4),
            card(5),
            card(6),
            card(7),
            event(8, "旧市街で門番と話す", "OLD CITY 旧市街"),
            card(9),
            card(15),
            event(16, "旧市街へ移動", "旧市街へ行き鍵を探す"),
        ];
        consolidate(&mut rows);
        assert_eq!(
            rows.iter().map(|e| e.start).collect::<Vec<_>>(),
            [4, 8, 9, 15, 16]
        );
        assert_eq!(rows[0].evidence_image, "frames/00000004.jpg");
    }

    #[test]
    fn a_gap_in_the_display_or_a_different_objective_is_not_a_repeated_card() {
        let row = event(4, "港町へ移動", "PORT 港町");
        let next = event(6, "港町へ移動", "PORT 港町");
        assert!(!repeats_card(&row, &next));
        assert!(!repeats_card(
            &row,
            &event(5, "港町から船に乗る", "PORT 港町")
        ));
    }

    #[test]
    fn a_held_quest_notice_keeps_a_new_phase_and_an_immediate_restart() {
        let notice = |time, phase| {
            let mut row = event(time, &format!("クエスト「北門の鍵・2」{phase}"), "");
            row.ocr = format!(
                "{time} クエスト{phase}\n{time} 北門の鍵・2\n{} 北門の鍵・2",
                time + 1
            );
            row
        };
        let mut rows = vec![
            notice(10, "開始"),
            notice(11, "開始"),
            notice(12, "完了"),
            notice(13, "開始"),
        ];
        consolidate(&mut rows);
        assert_eq!(
            rows.iter().map(|row| row.start).collect::<Vec<_>>(),
            [10, 12, 13]
        );
    }

    #[test]
    fn journal_descriptions_and_system_status_do_not_supply_gameplay_actions() {
        let mut entry = event(50, "白い塔へ到着", "装備 マップ データバンク 設定 白い塔");
        entry.basis = "白い塔の項目が選択され、到着までの経緯を説明している".into();
        assert!(status_only(&entry));
        entry.ocr = "49 装備 マップ データバンク 設定\n50 WHITE TOWER 白い塔".into();
        assert!(!status_only(&entry));
        entry.basis = "「失われた塔」の項目が選択され、場所が説明されている".into();
        entry.ocr = "49 装備 マップ 設定\n50 失われた塔を訪ねよ\n51 装備 マップ 設定".into();
        assert!(status_only(&entry));
        entry.ocr = entry
            .ocr
            .replace("50 失われた塔を訪ねよ", "50 WHITE TOWER 白い塔");
        assert!(!status_only(&entry));
        entry.heading = "古都の依頼".into();
        entry.ocr = "49 装備 ミッション マップ 設定\n50 装備 マップ 設定 依頼を受けました".into();
        assert!(!status_only(&entry));
        assert!(status_only(&event(
            314,
            "ゲーム内メニューの表示",
            "プレイ中 ユーザー切替"
        )));
        assert!(!status_only(&event(
            314,
            "ゲーム内メニューの表示",
            "装備 マップ 設定"
        )));
        let mut save = event(24, "セーブ", "セーブ中");
        assert!(status_only(&save));
        save.ocr.insert_str(0, "23 スロット2に上書きしますか\n");
        assert!(!status_only(&save));
    }

    #[test]
    fn a_registered_waypoint_is_separate_from_its_changing_objective() {
        let mut row = event(
            50,
            "依頼受注：塔を調べる",
            "ファストトラベル先が追加されました 「灯台」 塔を解放する",
        );
        row.start = 45;
        row.basis = "ファストトラベル先の通知と目標表示".into();
        row.ocr
            .push_str("\n51 ファストトラベル先が追加されました 「灯台」 塔を探索する");
        correct_travel_notice(&mut row);
        assert_eq!(row.heading, "ファストトラベル先「灯台」を解放");
        assert_eq!((row.start, row.seen), (50, 50));
        assert_eq!(row.start_image.as_ref(), Some(&row.evidence_image));

        row.heading = "依頼受注：塔を調べる".into();
        row.ocr = row.ocr.replace("塔を解放する", "クエスト開始：塔を調べる");
        correct_travel_notice(&mut row);
        assert_eq!(row.heading, "依頼受注：塔を調べる");
    }

    #[test]
    fn the_report_links_to_the_frame_showing_the_reply_and_keeps_its_intro() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("report.mp4");
        let encoded = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x48:rate=1:duration=4",
                "-c:v",
                "mpeg4",
            ])
            .arg(&video)
            .status()?;
        anyhow::ensure!(encoded.success(), "test video");
        std::fs::create_dir(dir.path().join("frames"))?;

        let mut reply = event(1, "職人が修理の結果を確認", "");
        reply.basis = "職人が「直ったか？」と尋ねる台詞".into();
        reply.ocr = "スキップ\n2 職人 直ったか？".into();
        let mut rows = [event(0, "修理完了", "職人に報告する"), reply];
        save_report_proofs(&mut rows, VideoSource::from_path(&video), dir.path())?;
        let row = &rows[1];
        assert_eq!((row.start, row.seen), (1, 2));
        assert_eq!(row.start_image.as_deref(), Some("frames/00000001.jpg"));
        assert_eq!(screen_at(row, 1), "スキップ");
        assert_eq!(screen_at(row, 2), "職人 直ったか？");
        let frames = speech::frames::sample(VideoSource::from_path(&video), vec![2])?;
        assert_eq!(
            std::fs::read(dir.path().join(&row.evidence_image))?,
            frames[&2].jpeg
        );
        assert!(description::report_proof_updates(&rows).is_empty());
        Ok(())
    }
}
