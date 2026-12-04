mod analyze;
mod appearance;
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
mod observations;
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

use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, fs};

use anyhow::{Context, Result, ensure};
use media::VideoTools;
use review::game::ModelOverrides;

const DEFAULT_VLM_BASE: &str = "http://127.0.0.1:8000/v1";
const VLM_BASE_ENV: &str = "GAMEPLAY_VLM_BASE";
const VLM_MODEL_ENV: &str = "GAMEPLAY_VLM_MODEL";
const VLM_KEY_ENV: &str = "GAMEPLAY_VLM_API_KEY";
const SCAN_STEP: u32 = 1;

struct AnalysisSettings {
    api_base: String,
    model: Option<String>,
    api_key: Option<String>,
    video_tools: VideoTools,
    dictionary_cache: PathBuf,
    search_online: bool,
    transcriber: Option<PathBuf>,
    use_ocr: bool,
    ocr_command: Option<PathBuf>,
    inference_cache: Option<PathBuf>,
}

impl AnalysisSettings {
    fn resolve(tools: &VideoTools, overrides: &ModelOverrides) -> Result<Self> {
        let path = |name: &str| match env::var_os(name) {
            Some(value) if value.is_empty() => {
                anyhow::bail!("環境変数 {name} にパスを指定してください")
            }
            value => Ok(value.map(PathBuf::from)),
        };
        let text = |name: &str| match env::var(name) {
            Ok(value) => Ok(Some(value)),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(env::VarError::NotUnicode(_)) => {
                anyhow::bail!("環境変数 {name} をテキストとして読み取れません")
            }
        };
        Ok(Self {
            api_base: match &overrides.api_base {
                Some(base) => base.clone(),
                None => text(VLM_BASE_ENV)?.unwrap_or_else(|| DEFAULT_VLM_BASE.into()),
            },
            model: match &overrides.model {
                Some(model) => Some(model.clone()),
                None => text(VLM_MODEL_ENV)?,
            },
            api_key: overrides
                .api_key
                .clone()
                .or_else(|| env::var(VLM_KEY_ENV).ok()),
            video_tools: tools.clone(),
            dictionary_cache: path("GAMEPLAY_DICTIONARIES")?.unwrap_or_else(default_cache),
            search_online: true,
            transcriber: path("GAMEPLAY_TRANSCRIBER")?,
            use_ocr: true,
            ocr_command: path("GAMEPLAY_OCR_COMMAND")?,
            inference_cache: path("GAMEPLAY_INFERENCE_CACHE")?,
        })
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

fn generate(game: &str, video: &Path, output: &Path, settings: AnalysisSettings) -> Result<()> {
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
    // Repeated native frames and prompts can occur in several passes of the
    // same recording. Keep those answers for this run even without a shared cache.
    let temporary_responses = settings
        .inference_cache
        .is_none()
        .then(tempfile::tempdir)
        .transpose()?;
    let response_cache = settings
        .inference_cache
        .as_deref()
        .or_else(|| temporary_responses.as_ref().map(|dir| dir.path()));
    let model = model::Model::connect_configured(
        &settings.api_base,
        settings.model,
        settings.api_key,
        response_cache,
        Duration::from_secs(600),
    )?;
    // The desktop editor accepts one game title, without a separate edition field.
    let edition = "";
    let dictionary = dictionary::load(
        game,
        edition,
        &settings.dictionary_cache,
        settings.search_online,
    );
    let subtitles = media::cues(video, true, settings.transcriber.as_deref());
    let analyzer = analyze::Analyzer {
        game,
        edition,
        model: &model,
        dir: work.path(),
        use_ocr: settings.use_ocr,
        ocr_command: settings.ocr_command.as_deref(),
    };
    let mut scan = observations::read_or_scan(
        &analyzer,
        video,
        SCAN_STEP,
        settings.inference_cache.as_deref(),
    )?;
    let mut drops = item::Drops::default();
    let mut visits = visit::Tracker::default();
    let mut story = story::Tracker::default();
    let (mut phases, last_sample) = notice::supplement(
        &analyzer,
        video,
        SCAN_STEP,
        &mut scan,
        &mut drops,
        &mut visits,
        &mut story,
    )?;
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
    fs::rename(work.path(), output).context("結果の出力先を確定できません")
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
