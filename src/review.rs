//! Shared entry points for the desktop review editor.
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{AnalysisSettings, description, generate};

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
    analyze_with_overrides(
        game,
        video,
        output,
        &video::VideoTools::default(),
        &game::ModelOverrides::default(),
    )
}

pub fn analyze_with_overrides(
    game: &str,
    video: &Path,
    output: &Path,
    tools: &video::VideoTools,
    model: &game::ModelOverrides,
) -> Result<Vec<Detection>> {
    analyze_with_search(
        game,
        video,
        output,
        tools,
        model,
        &SearchSettings::default(),
    )
}

/// Optional providers in order of preference. Never serialize the keys.
#[derive(Clone, Default)]
pub struct SearchSettings {
    pub brave_key: Option<String>,
    pub tavily_key: Option<String>,
    pub command: Option<PathBuf>,
}

pub fn analyze_with_search(
    game: &str,
    video: &Path,
    output: &Path,
    tools: &video::VideoTools,
    model: &game::ModelOverrides,
    search: &SearchSettings,
) -> Result<Vec<Detection>> {
    Ok(analyze_with_frame_assist(game, video, output, tools, model, search, false)?.0)
}

/// Allow measured hardware decoding for the two sequential analysis passes.
/// The returned message describes the route actually used for this recording.
pub fn analyze_with_frame_assist(
    game: &str,
    video: &Path,
    output: &Path,
    tools: &video::VideoTools,
    model: &game::ModelOverrides,
    search: &SearchSettings,
    gpu_assist: bool,
) -> Result<(Vec<Detection>, String)> {
    let mut settings = AnalysisSettings::resolve(tools, model, search);
    settings.gpu_assist = gpu_assist;
    analyze_with_settings(game, video, output, settings)
}

fn analyze_with_settings(
    game: &str,
    video: &Path,
    output: &Path,
    settings: AnalysisSettings,
) -> Result<(Vec<Detection>, String)> {
    let extraction = generate(game, video, output, settings, |analyzer, video| {
        analyzer.run(video, crate::SCAN_STEP)
    })?;
    let markers = BufReader::new(File::open(output.join("evidence.jsonl"))?)
        .lines()
        .map(|line| Ok(serde_json::from_str(&line?)?))
        .collect::<Result<_>>()?;
    Ok((markers, extraction))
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
mod analysis_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_chapters_use_the_youtube_format_and_keep_the_edited_rows() -> Result<()> {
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
