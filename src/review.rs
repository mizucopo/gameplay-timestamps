//! Shared entry points for the desktop review editor.
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Result, ensure};
use clap::Parser;
use serde::{Deserialize, Serialize};

use crate::{Args, description, generate};

#[derive(Deserialize, Serialize)]
pub struct Detection {
    pub start: u64,
    pub seen: u64,
    pub heading: String,
}

#[derive(Deserialize)]
pub struct ReviewRow {
    pub start: f64,
    pub heading: String,
}

pub fn analyze(game: &str, video: &Path, output: &Path) -> Result<Vec<Detection>> {
    let args = Args::try_parse_from([
        OsStr::new("gameplay-timestamps"),
        OsStr::new("--output"),
        output.as_os_str(),
        OsStr::new("--"),
        OsStr::new(game),
        video.as_os_str(),
    ])?;
    let result = generate(args)?;
    BufReader::new(File::open(result.join("evidence.jsonl"))?)
        .lines()
        .map(|line| Ok(serde_json::from_str(&line?)?))
        .collect()
}

pub(crate) fn validate_row(row: &ReviewRow) -> Result<()> {
    ensure!(
        row.start.is_finite() && row.start >= 0.0 && row.start < u64::MAX as f64,
        "無効なタイムスタンプです"
    );
    ensure!(
        !row.heading.trim().is_empty()
            && !row
                .heading
                .contains(['\r', '\n', '\u{0085}', '\u{2028}', '\u{2029}']),
        "空のラベルや改行を含むラベルは出力できません"
    );
    Ok(())
}

pub fn render(rows: Vec<ReviewRow>) -> Result<String> {
    let mut result = Vec::new();
    description::render_review(rows, &mut result)?;
    Ok(String::from_utf8(result)?)
}

pub mod game;
pub mod video;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_chapters_use_the_cli_format_and_keep_the_edited_rows() -> Result<()> {
        let rows = serde_json::from_value(serde_json::json!([
            {"start": 3600.125, "heading": "手動<追加>"},
            {"start": 2.750, "heading": "編集済み"},
            {"start": 2.751, "heading": "同じ秒の別項目"}
        ]))?;
        assert_eq!(
            render(rows)?,
            "0:02 編集済み\n0:02 同じ秒の別項目\n1:00:00 手動＜追加＞\n"
        );
        let rows = vec![ReviewRow {
            start: 0.0,
            heading: "日".repeat(2500),
        }];
        assert!(render(rows).is_err());
        Ok(())
    }
}
