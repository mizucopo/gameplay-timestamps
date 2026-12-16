//! Hardware decoding is confined to dense, origin-aligned analysis scans.
//! Never expose a partial scan to OCR, inference or the evidence writer.

use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

use super::{
    Frame, Probe, VideoSource, VideoTools, jpeg_output, next_jpeg, origin_filter, probe_command,
    stream_frames,
};
use crate::SCAN_STEP;

const TRIAL_FRAMES: usize = 4;
const MIN_FRAMES: usize = 60;
const YUV420: &str = "hwdownload,format=nv12,format=yuv420p,";

#[derive(Serialize)]
pub struct GpuStatus {
    pub available: bool,
    pub reason: String,
}

#[derive(Clone, Copy)]
struct Decoder {
    name: &'static str,
    accel: &'static str,
    format: &'static str,
}

fn decoders() -> &'static [Decoder] {
    if cfg!(target_os = "macos") {
        &[Decoder {
            name: "VideoToolbox",
            accel: "videotoolbox",
            format: "videotoolbox_vld",
        }]
    } else if cfg!(windows) {
        &[
            NVDEC,
            Decoder {
                name: "D3D11VA",
                accel: "d3d11va",
                format: "d3d11",
            },
        ]
    } else {
        &[
            NVDEC,
            Decoder {
                name: "VA-API",
                accel: "vaapi",
                format: "vaapi",
            },
        ]
    }
}

const NVDEC: Decoder = Decoder {
    name: "NVDEC",
    accel: "cuda",
    format: "cuda",
};

#[derive(Clone, Copy)]
struct Route {
    decoder: Decoder,
    transfer: &'static str,
}

fn command(video: VideoSource<'_>, route: Option<Route>, trial: bool) -> Command {
    let mut cmd = video.tools.ffmpeg();
    if let Some(route) = route {
        // Keep frames on the device until fps has discarded the unwanted ones.
        // hwdownload also rejects silent fallback to a software pixel format.
        cmd.args([
            "-hwaccel",
            route.decoder.accel,
            "-hwaccel_output_format",
            route.decoder.format,
        ]);
    }
    cmd.arg("-i").arg(video.path);
    if trial {
        cmd.args(["-frames:v", &TRIAL_FRAMES.to_string()]);
    }
    let filter = origin_filter(SCAN_STEP, route.map_or("", |r| r.transfer));
    jpeg_output(cmd, &filter)
}

// Drain the pipe while waiting for the driver. Trials never need a writable
// staging area and include the same pipe transfer as a full recording.
fn short_run(cmd: &mut Command) -> Result<Vec<u8>> {
    const TIMEOUT: Duration = Duration::from_secs(8);
    const LIMIT: u64 = 64 * 1024 * 1024;
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let start = Instant::now();
    let stdout = child.stdout.take().expect("piped trial output");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.take(LIMIT).read_to_end(&mut bytes).map(|_| bytes);
        let _ = sender.send(result);
    });
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "FFmpeg の試行に失敗しました");
            let bytes = receiver
                .recv_timeout(TIMEOUT.saturating_sub(start.elapsed()))
                .context("試行結果を取得できません")??;
            ensure!(
                bytes.len() < LIMIT as usize,
                "試行結果のサイズが大きすぎます"
            );
            return Ok(bytes);
        }
        if start.elapsed() >= TIMEOUT {
            let _ = child.kill();
            child.wait()?;
            bail!("FFmpeg の確認がタイムアウトしました");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

struct Trial {
    images: Vec<Vec<u8>>,
    elapsed: Duration,
}

fn trial(video: VideoSource<'_>, route: Option<Route>) -> Result<Trial> {
    let start = Instant::now();
    let bytes = short_run(&mut command(video, route, true))?;
    let mut reader = bytes.as_slice();
    let mut images = Vec::with_capacity(TRIAL_FRAMES);
    while let Some(jpeg) = next_jpeg(&mut reader)? {
        images.push(jpeg);
    }
    ensure!(
        images.len() == TRIAL_FRAMES,
        "試行で必要な画像を取得できません"
    );
    Ok(Trial {
        images,
        elapsed: start.elapsed(),
    })
}

struct Plan {
    route: Route,
    count: usize,
    sample: Vec<Vec<u8>>,
    detail: String,
}

fn compare(cpu: &Trial, gpu: &Trial, count: usize, total_trial_time: Duration) -> Result<()> {
    ensure!(cpu.images == gpu.images, "CPU と抽出画像が一致しません");
    // Include all prior attempts, even when a driver timed out.
    let saved = cpu.elapsed.saturating_sub(gpu.elapsed);
    ensure!(
        saved > cpu.elapsed / 10
            && saved.as_secs_f64() * count as f64
                > total_trial_time.as_secs_f64() * TRIAL_FRAMES as f64,
        "画像取得の短縮を確認できません"
    );
    Ok(())
}

fn measure(video: VideoSource<'_>, count: usize, transfer: &'static str) -> Result<Plan> {
    let start = Instant::now();
    let mut last_error = anyhow::anyhow!("GPU デコードを利用できません");
    let mut cpu = None;
    for &decoder in decoders() {
        let route = Route { decoder, transfer };
        let Ok(gpu) = trial(video, Some(route)) else {
            continue;
        };
        let reference = match &cpu {
            Some(reference) => reference,
            None => cpu.insert(trial(video, None).context("CPU との比較に失敗しました")?),
        };
        let detail = format!(
            "{} {} ms / CPU {} ms",
            decoder.name,
            gpu.elapsed.as_millis(),
            reference.elapsed.as_millis()
        );
        match compare(reference, &gpu, count, start.elapsed()) {
            Ok(()) => {
                return Ok(Plan {
                    route,
                    count,
                    sample: gpu.images,
                    detail,
                });
            }
            Err(error) => last_error = anyhow::anyhow!("{error}（{detail}）"),
        }
    }
    Err(last_error)
}

fn plan(video: VideoSource<'_>) -> Result<Plan> {
    let mut cmd = probe_command(
        video,
        true,
        "stream=index,codec_type,start_time,pix_fmt,duration:stream_side_data=side_data_type:format=start_time,duration",
    );
    let bytes = short_run(&mut cmd).context("映像情報を取得できません")?;
    let info: Probe = serde_json::from_slice(&bytes).context("映像情報を読み取れません")?;
    let stream = info.streams.first().context("映像トラックがありません")?;
    ensure!(
        info.starts_at_origin(stream),
        "映像と録画の開始時刻の一致を確認できません"
    );
    ensure!(
        !stream
            .side_data_list
            .iter()
            .any(|side| side.side_data_type.as_deref() == Some("Display Matrix")),
        "画面の回転・反転を維持するため"
    );
    let duration = stream
        .duration
        .as_ref()
        .or(info.format.duration.as_ref())
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .context("録画時間が不明です")?;
    let count = (duration / f64::from(SCAN_STEP)).ceil() as usize;
    ensure!(count >= MIN_FRAMES, "抽出枚数が少ないため");
    let transfer = match stream.pix_fmt.as_deref() {
        Some("yuv420p") => YUV420,
        Some("yuv420p10le") => "hwdownload,format=p010le,format=yuv420p10le,",
        _ => bail!("この映像の色形式は対象外です"),
    };
    measure(video, count, transfer)
}

impl VideoTools {
    /// With no open recording, exercise the configured FFmpeg on a local test
    /// pattern. Always measure the actual source again before analysis.
    pub fn check_gpu_assist(&self, recording: Option<&Path>) -> GpuStatus {
        let result = match recording {
            Some(path) => plan(self.source(path)).map(|p| p.detail),
            None => self
                .check_pattern()
                .map(|p| format!("テスト映像 · {}", p.detail)),
        };
        GpuStatus {
            available: result.is_ok(),
            reason: result.unwrap_or_else(|e| e.to_string()),
        }
    }

    fn check_pattern(&self) -> Result<Plan> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sample.mp4");
        let mut cmd = self.ffmpeg();
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=3840x2160:r=30:d=4",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
        ])
        .arg(&path);
        short_run(&mut cmd).context("テスト映像を作成できません。録画を開くと再判定します")?;
        measure(self.source(&path), MIN_FRAMES, YUV420)
    }
}

pub(crate) struct StagedFrames {
    file: File,
    lengths: Vec<usize>,
}

impl StagedFrames {
    pub(super) fn replay(&self, mut on_frame: impl FnMut(Frame) -> Result<()>) -> Result<()> {
        let mut file = &self.file;
        file.rewind()?;
        for (index, &len) in self.lengths.iter().enumerate() {
            let mut jpeg = vec![0; len];
            file.read_exact(&mut jpeg)?;
            on_frame(Frame {
                second: index as u64 * u64::from(SCAN_STEP),
                jpeg,
            })?;
        }
        Ok(())
    }
}

#[derive(Debug)]
struct SaveError;

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("解析用フレームの一時保存に失敗しました")
    }
}

fn stage(mut decoder: Command, plan: &Plan, mut file: File) -> Result<Option<StagedFrames>> {
    let mut lengths = Vec::new();
    decoder.stderr(Stdio::null());
    let result = stream_frames(decoder, 0, SCAN_STEP, |frame| {
        ensure!(
            frame.jpeg.starts_with(&[0xff, 0xd8]) && frame.jpeg.ends_with(&[0xff, 0xd9]),
            "JPEG が不完全です"
        );
        if let Some(sample) = plan.sample.get(lengths.len()) {
            ensure!(sample == &frame.jpeg, "試行と抽出画像が一致しません");
        }
        file.write_all(&frame.jpeg).context(SaveError)?;
        lengths.push(frame.jpeg.len());
        Ok(())
    });
    match result {
        Err(error) if error.is::<SaveError>() => Err(error),
        Ok(()) if lengths.len() == plan.count => Ok(Some(StagedFrames { file, lengths })),
        _ => Ok(None),
    }
}

pub(crate) fn prepare(
    video: VideoSource<'_>,
    enabled: bool,
) -> Result<(Option<StagedFrames>, String)> {
    if !enabled {
        return Ok((None, "CPU（GPU支援オフ）".into()));
    }
    let plan = match plan(video) {
        Ok(plan) => plan,
        Err(reason) => return Ok((None, format!("CPU（{reason}）"))),
    };
    let frames = stage(
        command(video, Some(plan.route), false),
        &plan,
        tempfile::tempfile().context(SaveError)?,
    )?;
    let message = if frames.is_some() {
        format!("GPU（試行 {}）", plan.detail)
    } else {
        format!("CPU（{} のフレーム取得に失敗）", plan.route.decoder.name)
    };
    Ok((frames, message))
}

#[cfg(test)]
mod tests;
