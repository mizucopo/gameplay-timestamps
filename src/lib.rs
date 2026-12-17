mod analyze;
mod appearance;
pub mod audio;
mod battle;
mod captions;
mod chapter_opening;
mod chapters;
mod completion;
mod description;
mod dictionary;
mod editor;
mod evidence;
mod hash;
mod item;
mod location;
mod map;
mod media;
mod meetings;
mod model;
mod notice;
mod objective;
mod ocr;
mod onset;
mod opponent;
mod phase;
mod quest;
pub mod review;
mod scenario;
mod scene;
mod sheet;
mod speech;
mod spelling;
mod story;
mod video_tool;
mod visit;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use media::VideoTools;
use review::{SearchSettings, game::ModelOverrides};

const DEFAULT_VLM_BASE: &str = "http://127.0.0.1:8000/v1";
const SCAN_STEP: u32 = 1;

struct AnalysisSettings<'a> {
    model: ModelOverrides,
    video_tools: VideoTools,
    gpu_assist: bool,
    dictionary_cache: PathBuf,
    search: SearchSettings,
    use_ocr: bool,
    ocr_reader: ocr::Reader<'a>,
}

impl AnalysisSettings<'_> {
    fn resolve(tools: &VideoTools, model: &ModelOverrides, search: &SearchSettings) -> Self {
        Self {
            model: model.clone(),
            video_tools: tools.clone(),
            gpu_assist: false,
            dictionary_cache: default_cache(),
            search: search.clone(),
            use_ocr: true,
            ocr_reader: None,
        }
    }
}

fn clock(sec: u64) -> String {
    let (hours, minutes, seconds) = (sec / 3600, (sec / 60) % 60, sec % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn default_cache() -> PathBuf {
    let root = std::env::var_os("XDG_CACHE_HOME")
        .or_else(|| std::env::var_os("LOCALAPPDATA"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| Path::new(&p).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    root.join("gameplay-timestamps").join("dictionaries")
}

fn generate(
    game: &str,
    video: &Path,
    output: &Path,
    settings: AnalysisSettings<'_>,
    scan: impl FnOnce(&analyze::Analyzer<'_>, media::VideoSource<'_>) -> Result<analyze::Scan>,
) -> Result<String> {
    ensure!(!game.trim().is_empty(), "ゲームタイトルが空です");
    let video = video.canonicalize().context("動画ファイルを開けません")?;
    ensure!(video.is_file(), "動画ファイルを指定してください");
    let video = settings.video_tools.source(&video);
    ensure!(
        !output.try_exists()?,
        "出力先 {} は既に存在します",
        output.display()
    );
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let work = tempfile::Builder::new()
        .prefix(".gameplay-timestamps-")
        .tempdir_in(parent)?;
    // Identical frames and prompts can recur within a recording. Never share
    // responses between analyses, even for the same recording and model name.
    let responses = tempfile::tempdir()?;
    let model = settings
        .model
        .connect(Some(responses.path()), Duration::from_secs(600))?;
    // The desktop editor accepts one game title, without a separate edition field.
    let edition = "";
    let dictionary = dictionary::load(game, edition, &settings.dictionary_cache, &settings.search);
    let subtitles = media::cues(video);
    let analyzer = analyze::Analyzer {
        game,
        edition,
        model: &model,
        dir: work.path(),
        use_ocr: settings.use_ocr,
        ocr_reader: settings.ocr_reader,
    };
    let (frames, extraction) = media::gpu::prepare(video, settings.gpu_assist)?;
    let scan_video = media::VideoSource {
        staged: frames.as_ref(),
        ..video
    };
    let mut scan = scan(&analyzer, scan_video)?;
    let mut drops = item::Drops::default();
    let mut visits = visit::Tracker::default();
    let mut story = story::Tracker::default();
    let (mut phases, last_sample) = notice::supplement(
        &analyzer,
        scan_video,
        SCAN_STEP,
        &mut scan,
        &mut drops,
        &mut visits,
        &mut story,
    )?;
    drop(frames);
    speech::supplement(&analyzer, video, &subtitles, &mut scan)?;
    let mut events = scan.events;
    meetings::qualify(&mut events, &analyzer, video)?;
    editor::refine(&mut events, &model, game);
    let opponent_claims: Vec<_> = events.iter().map(opponent::needs_check).collect();
    captions::enrich(&mut events, &subtitles, &dictionary, &model, game)?;
    opponent::verify(
        &mut events,
        &subtitles,
        &dictionary,
        &analyzer,
        video,
        &opponent_claims,
    );
    onset::refine(&mut events, &analyzer, video, &subtitles);
    appearance::verify(&mut events, &analyzer, video)?;
    chapters::consolidate(&mut events);
    chapters::save_report_proofs(&mut events, video, work.path())?;
    spelling::refine(&mut events, &dictionary, &analyzer, video)?;
    description::confirm_progress(&mut events, &analyzer, video)?;
    item::supplement(&mut events, &analyzer, video, drops)?;
    completion::reconcile(&mut events, &analyzer, video)?;
    let chapter_candidates = std::mem::take(&mut phases.chapters);
    let phases_complete = phase::supplement(&mut events, &analyzer, video, SCAN_STEP, phases)?;
    let chapters_complete = chapter_opening::supplement(
        &mut events,
        &analyzer,
        video,
        SCAN_STEP,
        &chapter_candidates,
        &dictionary,
    )?;
    let coverage = last_sample.filter(|_| scan.complete && phases_complete && chapters_complete);
    visit::merge(visits, &mut events, &analyzer, video);
    scenario::supplement(&mut events, &analyzer, video)?;
    story::supplement(story, &mut events, &analyzer, video)?;
    description::write(work.path(), events, coverage)?;
    fs::rename(work.path(), output).context("結果の出力先を確定できません")?;
    Ok(extraction)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_clock_preserves_close_events_and_long_recordings() {
        assert_eq!(
            [0, 69, 73, 3599, 3600, 37_201].map(clock),
            ["0:00", "1:09", "1:13", "59:59", "1:00:00", "10:20:01"]
        );
    }
}
