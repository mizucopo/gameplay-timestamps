use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, ensure};
use gameplay_timestamps::review::{
    self, Detection, ReviewRow,
    video::{self, GpuStatus, VideoTools},
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder};

use crate::{
    analysis::{self, Artifacts},
    autosave::{Autosave, Deletion, VideoKey},
    settings::Settings,
    thumbnail::{self, Thumbnails},
};

const VIDEO_EXTENSIONS: &[&str] = &["mp4", "m4v", "mov", "webm", "mkv"];

#[derive(Default)]
pub struct Editor(Mutex<Selection>);

#[derive(Default)]
struct Selection {
    id: u32,
    recording: Option<Arc<Recording>>,
    autosave: Option<ActiveAutosave>,
}

struct ActiveAutosave {
    key: VideoKey,
    revision: Option<String>,
}

struct Recording {
    path: PathBuf,
    origin: f64,
    duration: f64,
    frames: Mutex<FrameTimes>,
    thumbnails: Mutex<Thumbnails>,
    artifacts: Artifacts,
    gpu_checks: Mutex<GpuChecks>,
}

// The settings check is specific to one open recording and tool pair.
// An available result still requires the usual trial before extraction.
#[derive(Default)]
struct GpuChecks {
    revision: u64,
    unavailable: Option<VideoTools>,
}

impl GpuChecks {
    fn begin(&mut self) -> u64 {
        self.revision = self.revision.wrapping_add(1);
        self.revision
    }

    fn finish(&mut self, revision: u64, tools: &VideoTools, available: bool) {
        if self.revision == revision {
            self.unavailable = (!available).then(|| tools.clone());
        }
    }

    fn enabled(&self, tools: &VideoTools, preference: Option<bool>) -> bool {
        preference != Some(false) && self.unavailable.as_ref() != Some(tools)
    }
}

#[derive(Default)]
struct FrameTimes {
    ffprobe: Option<PathBuf>,
    times: Vec<f64>,
}

#[derive(Serialize)]
pub struct Video {
    id: u32,
    path: String,
    duration: f64,
    session: Option<Session>,
    autosave_error: Option<String>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    preview_url: String,
}

#[derive(Deserialize, Serialize)]
pub struct Session {
    version: u32,
    game: String,
    position: f64,
    markers: Vec<Marker>,
}

#[derive(Deserialize, Serialize)]
struct Marker {
    id: String,
    start: f64,
    seen: Option<f64>,
    heading: String,
    reviewed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutosaveDeletionPlan {
    video_id: Option<u32>,
    video_name: Option<String>,
}

#[derive(Serialize)]
pub struct Analysis {
    markers: Vec<Detection>,
    output: PathBuf,
    extraction: String,
}

impl Editor {
    pub fn check_gpu_assist(&self, tools: &VideoTools) -> Result<GpuStatus> {
        let Some(recording) = self.selected()?.recording.clone() else {
            return Ok(tools.check_gpu_assist(None));
        };
        let revision = recording.gpu_checks()?.begin();
        let status = tools.check_gpu_assist(Some(&recording.path));
        recording
            .gpu_checks()?
            .finish(revision, tools, status.available);
        Ok(status)
    }

    fn selected(&self) -> Result<MutexGuard<'_, Selection>> {
        self.0
            .lock()
            .map_err(|_| anyhow::anyhow!("動画の状態を取得できません"))
    }

    fn get(&self) -> Result<Arc<Recording>> {
        self.selected()?
            .recording
            .clone()
            .context("先に動画を開いてください")
    }

    fn set(&self, app: &AppHandle, recording: Recording, mut media: File) -> Result<Video> {
        let path = recording
            .path
            .to_str()
            .context("動画パスを読み取れません")?
            .to_owned();
        let duration = recording.duration;
        let mut selected = self.selected()?;
        let (autosave, session, autosave_error) = match VideoKey::read(&recording.path, &mut media)
        {
            Ok(key) => {
                let (revision, session, error) = match app.state::<Autosave>().load(&key, duration)
                {
                    Ok(Some(saved)) => (Some(saved.revision), Some(saved.session), None),
                    Ok(None) => (None, None, None),
                    Err(error) => (None, None, Some(error_message(error))),
                };
                (Some(ActiveAutosave { key, revision }), session, error)
            }
            Err(error) => (None, None, Some(error_message(error))),
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let preview_url = app
            .state::<crate::preview::Preview>()
            .select(&recording.path, media)?;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        app.asset_protocol_scope().allow_file(&recording.path)?;
        selected.id = selected.id.wrapping_add(1);
        selected.recording = Some(Arc::new(recording));
        selected.autosave = autosave;
        Ok(Video {
            id: selected.id,
            path,
            duration,
            session,
            autosave_error,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            preview_url,
        })
    }

    fn save(&self, autosave: &Autosave, video_id: u32, session: &Session) -> Result<()> {
        let mut selected = self.selected()?;
        ensure!(selected.id == video_id, "開いている動画が変わりました");
        let duration = selected
            .recording
            .as_ref()
            .context("先に動画を開いてください")?
            .duration;
        let active = selected.autosave.as_mut().context("動画を識別できません")?;
        let revision = autosave.save(&active.key, duration, session, active.revision.as_deref())?;
        active.revision = Some(revision);
        Ok(())
    }

    pub fn autosave_deletion_plan(&self) -> Result<AutosaveDeletionPlan> {
        let selected = self.selected()?;
        let video_name = selected.recording.as_ref().map(|recording| {
            recording
                .path
                .file_name()
                .unwrap_or(recording.path.as_os_str())
                .to_string_lossy()
                .into_owned()
        });
        Ok(AutosaveDeletionPlan {
            video_id: video_name.as_ref().map(|_| selected.id),
            video_name,
        })
    }

    pub fn delete_autosaves(
        &self,
        autosave: &Autosave,
        expected_id: Option<u32>,
    ) -> Result<Deletion> {
        let selected = self.selected()?;
        ensure!(
            expected_id == selected.recording.as_ref().map(|_| selected.id),
            "開いている動画が変わりました。内容を確認してもう一度実行してください"
        );
        let keep = if selected.recording.is_some() {
            Some(
                selected
                    .autosave
                    .as_ref()
                    .map(|active| &active.key)
                    .context("開いている動画の作業内容を特定できません")?,
            )
        } else {
            None
        };
        autosave.delete(keep)
    }
}

impl Recording {
    fn open(path: &Path, tools: &VideoTools) -> Result<(Self, File)> {
        let path = path.canonicalize().context("元動画を開けません")?;
        ensure!(
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        VIDEO_EXTENSIONS
                            .iter()
                            .any(|allowed| ext.eq_ignore_ascii_case(allowed))
                    }),
            "対応する動画ファイルを指定してください"
        );
        let media = File::open(&path).context("元動画を開けません")?;
        let (origin, duration) = tools.range(&path)?;
        Ok((
            Self {
                path,
                origin,
                duration,
                frames: Mutex::default(),
                thumbnails: Mutex::default(),
                artifacts: Artifacts::default(),
                gpu_checks: Mutex::default(),
            },
            media,
        ))
    }

    fn gpu_checks(&self) -> Result<MutexGuard<'_, GpuChecks>> {
        self.gpu_checks
            .lock()
            .map_err(|_| anyhow::anyhow!("GPU支援の確認結果を取得できません"))
    }

    fn frame_times(&self, tools: &VideoTools) -> Result<MutexGuard<'_, FrameTimes>> {
        let mut frames = self
            .frames
            .lock()
            .map_err(|_| anyhow::anyhow!("フレーム時刻を取得できません"))?;
        if frames.times.is_empty() || frames.ffprobe != tools.ffprobe {
            *frames = FrameTimes {
                ffprobe: tools.ffprobe.clone(),
                times: tools.frame_times(&self.path, self.origin, self.duration)?,
            };
        }
        Ok(frames)
    }

    fn frame_after_step(&self, position: f64, direction: i32, tools: &VideoTools) -> Result<f64> {
        ensure!(
            position.is_finite() && matches!(direction, -1 | 1),
            "無効なコマ送り位置です"
        );
        let frames = self.frame_times(tools)?;
        Ok(video::stepped_time(
            &frames.times,
            position.clamp(0.0, self.duration),
            direction,
        ))
    }

    fn displayed_frame(&self, position: f64, tools: &VideoTools) -> Result<f64> {
        ensure!(
            (0.0..=self.duration).contains(&position),
            "動画内の位置を指定してください"
        );
        let frames = self.frame_times(tools)?;
        video::displayed_frame_time(&frames.times, position)
            .context("この位置に映像フレームがありません。動画が表示されている位置を選んでください")
    }
}

impl Session {
    pub(crate) fn validate(&self, duration: f64) -> Result<()> {
        ensure!(
            self.version == 1,
            "この自動保存データの形式には対応していません"
        );
        let mut ids = HashSet::new();
        let inside = |time: f64| (0.0..=duration).contains(&time);
        ensure!(
            inside(self.position)
                && self.markers.iter().all(|marker| {
                    !marker.id.is_empty()
                        && ids.insert(&marker.id)
                        && inside(marker.start)
                        && marker.seen.is_none_or(inside)
                        && !marker.heading.trim().is_empty()
                        && !marker
                            .heading
                            .contains(['\r', '\n', '\u{0085}', '\u{2028}', '\u{2029}'])
                }),
            "自動保存データのマーカーや時刻に無効な値があります"
        );
        Ok(())
    }
}

pub type Response<T> = Result<T, String>;

fn error_message(error: anyhow::Error) -> String {
    format!("{error:#}")
}

pub async fn background<M, T>(
    manager: M,
    operation: impl FnOnce(M) -> Result<T> + Send + 'static,
) -> Response<T>
where
    M: Manager<tauri::Wry> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || operation(manager))
        .await
        .map_err(|error| error.to_string())?
        .map_err(error_message)
}

#[tauri::command]
pub async fn choose_video(app: AppHandle) -> Response<Option<Video>> {
    background(app, move |app| {
        let selection = app
            .dialog()
            .file()
            .add_filter("動画", VIDEO_EXTENSIONS)
            .blocking_pick_file();
        let Some(selection) = selection else {
            return Ok(None);
        };
        let tools = app.state::<Settings>().video_tools()?;
        let (recording, media) = Recording::open(&selection.into_path()?, &tools)?;
        Ok(Some(app.state::<Editor>().set(&app, recording, media)?))
    })
    .await
}

#[tauri::command]
pub async fn save_autosave(app: AppHandle, video_id: u32, session: Session) -> Response<()> {
    background(app, move |app| {
        app.state::<Editor>()
            .save(&app.state::<Autosave>(), video_id, &session)
    })
    .await
}

fn save_file(
    dialog: FileDialogBuilder<tauri::Wry>,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<bool> {
    let Some(selection) = dialog.blocking_save_file() else {
        return Ok(false);
    };
    write_new_file(&selection.into_path()?, write)?;
    Ok(true)
}

fn write_new_file(destination: &Path, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    let parent = destination
        .parent()
        .context("保存先のフォルダーがありません")?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    write(staged.as_file_mut())?;
    staged.as_file().sync_all()?;
    if let Err(error) = staged.persist_noclobber(destination) {
        if error.error.kind() == std::io::ErrorKind::AlreadyExists {
            anyhow::bail!("既存ファイルは上書きできません。新しい名前で保存してください");
        }
        return Err(error.into());
    }
    Ok(())
}

#[tauri::command]
pub async fn lookup_game(app: AppHandle, query: String) -> Response<review::game::Lookup> {
    background(app, move |app| {
        let model = app.state::<Settings>().lookup()?;
        review::game::lookup_with_settings(&query, &model)
    })
    .await
}

#[tauri::command]
pub async fn analyze_video(app: AppHandle, game: String) -> Response<Analysis> {
    background(app, move |app| {
        let recording = app.state::<Editor>().get()?;
        let (tools, model, search, gpu_assist) = app.state::<Settings>().analysis_with_gpu()?;
        let gpu_assist = recording.gpu_checks()?.enabled(&tools, gpu_assist);
        let data = app.path().app_local_data_dir()?;
        let ((markers, extraction), output) = recording.artifacts.run(&data, |output| {
            review::analyze_with_frame_assist(
                game.trim(),
                &recording.path,
                output,
                &tools,
                &model,
                &search,
                gpu_assist,
            )
        })?;
        analysis::schedule_cleanup(data);
        Ok(Analysis {
            markers,
            output,
            extraction,
        })
    })
    .await
}

#[tauri::command]
pub async fn timeline_thumbnails(app: AppHandle) -> Response<Vec<Option<String>>> {
    let recording = app.state::<Editor>().get().map_err(error_message)?;
    background(app, move |app| {
        let tools = app.state::<Settings>().video_tools()?;
        tools.thumbnails(&recording.path, recording.duration)
    })
    .await
}

#[tauri::command]
pub async fn timeline_waveform(app: AppHandle) -> Response<Vec<f32>> {
    let recording = app.state::<Editor>().get().map_err(error_message)?;
    background(app, move |app| {
        let tools = app.state::<Settings>().video_tools()?;
        tools.waveform(&recording.path, recording.duration)
    })
    .await
}

#[tauri::command]
pub async fn step_frame(app: AppHandle, position: f64, direction: i32) -> Response<f64> {
    let recording = app.state::<Editor>().get().map_err(error_message)?;
    background(app, move |app| {
        let tools = app.state::<Settings>().video_tools()?;
        recording.frame_after_step(position, direction, &tools)
    })
    .await
}

#[tauri::command]
pub async fn generate_thumbnail(
    app: AppHandle,
    source: thumbnail::Source,
    hints: Vec<thumbnail::Hint>,
) -> Response<Option<thumbnail::Preview>> {
    let recording = app.state::<Editor>().get().map_err(error_message)?;
    background(app, move |app| {
        let (tools, key) = app.state::<Settings>().thumbnail()?;
        let mut thumbnails = recording
            .thumbnails
            .try_lock()
            .map_err(|_| anyhow::anyhow!("生成処理が終わってから再試行してください"))?;
        let gemini = thumbnail::client(key)?;
        match source {
            thumbnail::Source::Recommended => {
                thumbnails.recommended(&recording.path, recording.duration, &hints, &tools, &gemini)
            }
            thumbnail::Source::Manual { position } => {
                let time = recording.displayed_frame(position, &tools)?;
                thumbnails
                    .manual(&recording.path, time, &hints, &tools, &gemini)
                    .map(Some)
            }
        }
    })
    .await
}

#[tauri::command]
pub async fn save_thumbnail(
    app: AppHandle,
    id: usize,
    format: thumbnail::Format,
) -> Response<bool> {
    let recording = app.state::<Editor>().get().map_err(error_message)?;
    background(app, move |app| {
        let bytes = recording
            .thumbnails
            .try_lock()
            .map_err(|_| anyhow::anyhow!("生成処理が終わってから保存してください"))?
            .export(id, format)?;
        let extensions = format.extensions();
        let dialog = app
            .dialog()
            .file()
            .add_filter(format.label(), extensions)
            .set_file_name(format!("サムネイル.{}", extensions[0]));
        let Some(selection) = dialog.blocking_save_file() else {
            return Ok(false);
        };
        let mut path = selection.into_path()?;
        if let Some(extension) = path.extension() {
            ensure!(
                extensions
                    .iter()
                    .any(|allowed| extension.eq_ignore_ascii_case(allowed)),
                "保存先には {} の拡張子を指定してください",
                format.label()
            );
        } else {
            path.set_extension(extensions[0]);
        }
        write_new_file(&path, |file| Ok(file.write_all(&bytes)?))?;
        Ok(true)
    })
    .await
}

#[tauri::command]
pub fn copy_description(app: AppHandle, rows: Vec<ReviewRow>) -> Response<()> {
    let text = review::render(rows).map_err(error_message)?;
    app.clipboard()
        .write_text(text)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn save_description(app: AppHandle, rows: Vec<ReviewRow>) -> Response<bool> {
    background(app, move |app| {
        let text = review::render(rows)?;
        let dialog = app
            .dialog()
            .file()
            .add_filter("テキスト", &["txt"])
            .set_file_name("timestamps.txt");
        save_file(dialog, |file| Ok(file.write_all(text.as_bytes())?))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn latest_gpu_check_overrides_saved_on_only_for_the_checked_tools() {
        let mut checks = GpuChecks::default();
        let tools = VideoTools::default();
        let other = VideoTools {
            ffmpeg: Some("other/ffmpeg".into()),
            ..VideoTools::default()
        };
        assert!(checks.enabled(&tools, None));
        let older = checks.begin();
        let newer = checks.begin();
        checks.finish(newer, &tools, false);
        checks.finish(older, &tools, true);
        assert!(!checks.enabled(&tools, Some(true)));
        assert!(!checks.enabled(&tools, None));
        assert!(checks.enabled(&other, Some(true)));

        let retry = checks.begin();
        checks.finish(retry, &tools, true);
        assert!(checks.enabled(&tools, Some(true)));
        assert!(checks.enabled(&tools, None));
        assert!(!checks.enabled(&tools, Some(false)));
    }

    #[test]
    fn export_is_complete_and_preserves_existing_files() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let output = directory.path().join("timestamps.txt");
        let text = review::render(vec![ReviewRow {
            start: 5.125,
            heading: "場面<追加>".into(),
        }])?;
        write_new_file(&output, |file| Ok(file.write_all(text.as_bytes())?))?;
        assert!(write_new_file(&output, |file| Ok(file.write_all(b"replacement")?)).is_err());
        assert_eq!(fs::read_to_string(&output)?, "0:05 場面＜追加＞\n");

        let failed = directory.path().join("failed.txt");
        assert!(
            write_new_file(&failed, |file| {
                file.write_all(b"partial data")?;
                anyhow::bail!("simulated interruption")
            })
            .is_err()
        );
        assert!(!failed.exists());
        Ok(())
    }
}
