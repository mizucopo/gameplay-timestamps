use std::fs::File;
use std::io::Read;

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use tauri::AppHandle;
use tauri_plugin_dialog::DialogExt;

use crate::editor::{Response, background};

// Exports count at least one of their 5,000 units per Unicode scalar or line
// ending. Leave room for up to four UTF-8 bytes per unit, BOM, and CRLF.
const MAX_TEXT_BYTES: usize = 32 * 1024;

#[derive(Serialize)]
pub struct ImportedRow {
    start: f64,
    heading: String,
}

#[tauri::command]
pub async fn choose_description(
    app: AppHandle,
    duration: f64,
) -> Response<Option<Vec<ImportedRow>>> {
    background(app, move |app| {
        let selection = app
            .dialog()
            .file()
            .add_filter("テキスト", &["txt"])
            .blocking_pick_file();
        let Some(selection) = selection else {
            return Ok(None);
        };
        let path = selection.into_path()?;
        ensure!(path.is_file(), "テキストファイルを指定してください");
        let file = File::open(path).context("テキストファイルを読み込めません")?;
        Ok(Some(read_description(file, duration)?))
    })
    .await
}

fn read_description(reader: impl Read, duration: f64) -> Result<Vec<ImportedRow>> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_TEXT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .context("テキストファイルを読み込めません")?;
    ensure!(
        bytes.len() <= MAX_TEXT_BYTES,
        "タイムスタンプのテキストファイルが大きすぎます"
    );
    let text = str::from_utf8(&bytes).context("テキストファイルを読み込めません")?;
    parse_description(text, duration)
}

fn parse_description(text: &str, duration: f64) -> Result<Vec<ImportedRow>> {
    let mut rows = Vec::new();
    for (index, line) in text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .lines()
        .enumerate()
    {
        let number = index + 1;
        let (timestamp, heading) = line
            .split_once(' ')
            .with_context(|| format!("{number}行目の形式が正しくありません"))?;
        let start = parse_timestamp(timestamp)
            .with_context(|| format!("{number}行目のタイムスタンプが正しくありません"))?
            as f64;
        ensure!(
            (0.0..=duration).contains(&start),
            "{number}行目のタイムスタンプが動画の再生範囲外です"
        );
        ensure!(
            !heading.trim().is_empty()
                && !heading.contains(['\r', '\u{0085}', '\u{2028}', '\u{2029}']),
            "{number}行目のラベルが正しくありません"
        );
        rows.push(ImportedRow {
            start,
            heading: heading.to_owned(),
        });
    }
    ensure!(!rows.is_empty(), "タイムスタンプの一覧が空です");
    Ok(rows)
}

fn parse_timestamp(timestamp: &str) -> Option<u64> {
    let (prefix, seconds) = timestamp.rsplit_once(':')?;
    let seconds = clock_part(seconds)?;
    let (hours, minutes) = match prefix.split_once(':') {
        Some((hours, minutes)) => (decimal(hours)?, clock_part(minutes)?),
        None => (0, decimal(prefix).filter(|minutes| *minutes < 60)?),
    };
    hours
        .checked_mul(3_600)?
        .checked_add(minutes * 60 + seconds)
}

fn clock_part(text: &str) -> Option<u64> {
    decimal(text).filter(|number| text.len() == 2 && *number < 60)
}

fn decimal(text: &str) -> Option<u64> {
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use gameplay_timestamps::review::{ReviewRow, render};

    use super::*;

    #[test]
    fn restores_timestamps_and_labels_from_short_and_long_exports() -> Result<()> {
        for (duration, chapters) in [
            (20.5, vec![(0.0, "開始"), (5.999, "依頼")]),
            (
                7_300.0,
                vec![
                    (0.0, "開始"),
                    (3_600.99, "場面<追加>"),
                    (3_600.99, " 港へ  "),
                ],
            ),
        ] {
            let text = render(
                chapters
                    .iter()
                    .map(|(start, heading)| ReviewRow {
                        start: *start,
                        heading: (*heading).to_owned(),
                    })
                    .collect(),
            )?;
            let imported = parse_description(&text, duration)?;
            assert_eq!(imported.len(), chapters.len());
            for (row, (start, heading)) in imported.iter().zip(chapters) {
                assert_eq!(row.start, start.floor());
                assert_eq!(row.heading, heading.replace('<', "＜").replace('>', "＞"));
            }
            let exported = render(
                imported
                    .into_iter()
                    .map(|row| ReviewRow {
                        start: row.start,
                        heading: row.heading,
                    })
                    .collect(),
            )?;
            assert_eq!(exported, text);
        }
        Ok(())
    }

    #[test]
    fn reads_bom_and_crlf() -> Result<()> {
        let rows = read_description("\u{feff}0:00 開始\r\n1:00:00 続き\r\n".as_bytes(), 3_600.0)?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].start, 3_600.0);
        assert_eq!(rows[1].heading, "続き");
        Ok(())
    }

    #[test]
    fn reads_an_export_at_the_character_limit_with_multibyte_combining_marks() -> Result<()> {
        let heading = "\u{20dd}".repeat(4_994);
        let text = render(vec![ReviewRow {
            start: 0.0,
            heading: heading.clone(),
        }])?;
        let text = format!("\u{feff}{}", text.replace('\n', "\r\n"));
        assert_eq!(read_description(text.as_bytes(), 1.0)?[0].heading, heading);
        Ok(())
    }

    #[test]
    fn rejects_oversized_text_without_returning_even_a_valid_prefix() {
        let text = "0:00 開始\n".repeat(MAX_TEXT_BYTES);
        let mut reader = Cursor::new(text);
        assert!(
            read_description(&mut reader, 1.0)
                .is_err_and(|error| error.to_string().contains("大きすぎます"))
        );
        assert_eq!(reader.position(), (MAX_TEXT_BYTES + 1) as u64);
    }

    #[test]
    fn rejects_the_entire_file_if_any_row_is_invalid() {
        assert!(parse_description("", 3_600.0).is_err());
        for invalid in [
            "0:05",
            "0:05  ",
            "0:05 港\u{2028}町",
            "0:60 不正",
            "1:60:00 不正",
            "0:5 不正",
            "0:04.5 不正",
            "+0:04 不正",
            "18446744073709551615:00:00 不正",
            "1:00:01 範囲外",
            "",
        ] {
            let text = format!("0:00 開始\n{invalid}\n");
            assert!(parse_description(&text, 3_600.0).is_err(), "{text:?}");
        }
    }
}
