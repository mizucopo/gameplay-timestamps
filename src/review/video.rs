use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};

use crate::media;

pub use media::VideoTools;
pub use media::gpu::GpuStatus;

const THUMBNAILS: usize = 12;
const WAVEFORM_BINS: usize = 960;
const SAMPLE_RATE: usize = 2000;

pub struct ReferenceFrame {
    pub time: f64,
    pub jpeg: Vec<u8>,
    pub caption: String,
    pub dark: bool,
}

pub fn range(path: &Path) -> Result<(f64, f64)> {
    VideoTools::default().range(path)
}

pub fn reference_frames(path: &Path, positions: &[f64]) -> Result<Vec<ReferenceFrame>> {
    VideoTools::default().reference_frames(path, positions)
}

pub fn reference_frame_at(path: &Path, time: f64) -> Result<Option<ReferenceFrame>> {
    VideoTools::default().reference_frame_at(path, time)
}

pub fn thumbnails(path: &Path, duration: f64) -> Result<Vec<Option<String>>> {
    VideoTools::default().thumbnails(path, duration)
}

pub fn waveform(path: &Path, duration: f64) -> Result<Vec<f32>> {
    VideoTools::default().waveform(path, duration)
}

pub fn frame_times(path: &Path, origin: f64, duration: f64) -> Result<Vec<f64>> {
    VideoTools::default().frame_times(path, origin, duration)
}

impl VideoTools {
    pub fn ffmpeg_version(&self) -> Result<String> {
        crate::video_tool::version(self.ffmpeg.as_deref(), "ffmpeg")
    }

    pub fn ffprobe_version(&self) -> Result<String> {
        crate::video_tool::version(self.ffprobe.as_deref(), "ffprobe")
    }

    pub fn range(&self, path: &Path) -> Result<(f64, f64)> {
        media::playback_range(self.source(path))
    }

    pub fn reference_frames(&self, path: &Path, positions: &[f64]) -> Result<Vec<ReferenceFrame>> {
        let cues = media::cues(self.source(path));
        let mut frames: Vec<ReferenceFrame> = Vec::new();
        for position in positions {
            let output = self.ffmpeg()
            .args([
                "-v",
                "info",
                "-ss",
                &position.to_string(),
                "-copyts",
                "-start_at_zero",
                "-i",
            ])
            .arg(path)
            .args([
                "-map",
                "0:V:0",
                "-vf",
                "scale=512:288:force_original_aspect_ratio=decrease:force_divisible_by=2,settb=AVTB,showinfo",
                "-frames:v",
                "1",
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "yuvj420p",
                "-c:v",
                "mjpeg",
                "-f",
                "image2pipe",
                "pipe:1",
            ])
            .output()
            .context("参照画像用の ffmpeg を起動できません")?;
            ensure!(output.status.success(), "動画の参照画像を抽出できません");
            if output.stdout.is_empty() {
                continue;
            }
            // Read the first picture's playback PTS in microseconds. Unlike
            // pts_time, the integer PTS retains precision in long recordings.
            let log = String::from_utf8_lossy(&output.stderr);
            let time = log
                .lines()
                .filter(|line| line.starts_with("[Parsed_showinfo_"))
                .filter_map(|line| line.split_once(" pts:"))
                .find_map(|(_, value)| value.split_whitespace().next()?.parse::<i64>().ok())
                .filter(|pts| *pts >= 0)
                .map(|pts| pts as f64 / 1_000_000.0)
                .context("参照画像の再生時刻を取得できません")?;
            if frames.last().is_some_and(|frame| frame.time == time) {
                continue;
            }
            let caption = cues
                .iter()
                .find(|cue| cue.start <= time && time < cue.end)
                .map(|cue| cue.text.chars().take(160).collect())
                .unwrap_or_default();
            let dark = crate::scene::Signal::measure_jpeg(&output.stdout, None)?.dark;
            frames.push(ReferenceFrame {
                time,
                jpeg: output.stdout,
                caption,
                dark,
            });
        }
        Ok(frames)
    }

    pub fn reference_frame_at(&self, path: &Path, time: f64) -> Result<Option<ReferenceFrame>> {
        // Allow for the decimal rounding of the packet timestamp at the seek.
        const MICROSECOND: f64 = 0.000_001;
        Ok(self
            .reference_frames(path, &[(time - MICROSECOND).max(0.0)])?
            .pop()
            .filter(|frame| (frame.time - time).abs() <= 2.0 * MICROSECOND))
    }

    pub fn thumbnails(&self, path: &Path, duration: f64) -> Result<Vec<Option<String>>> {
        let mut thumbnails = Vec::with_capacity(THUMBNAILS);
        let mut failure = None;
        for index in 0..THUMBNAILS {
            let target = index as f64 * duration / THUMBNAILS as f64;
            let output = self
                .ffmpeg()
                .args(["-ss", &target.to_string(), "-i"])
                .arg(path)
                .args([
                    "-map",
                    "0:V:0",
                    "-vf",
                    "scale=192:108:force_original_aspect_ratio=decrease:force_divisible_by=2",
                    "-frames:v",
                    "1",
                    "-c:v",
                    "mjpeg",
                    "-f",
                    "image2pipe",
                    "pipe:1",
                ])
                .output()
                .context("サムネイル抽出用の ffmpeg を起動できません")?;
            if !output.status.success() {
                // A seek after the last video frame can fail when audio outlasts
                // the picture. Keep the images extracted at the other positions.
                failure.get_or_insert_with(|| String::from_utf8_lossy(&output.stderr).into_owned());
                thumbnails.push(None);
            } else if output.stdout.is_empty() {
                thumbnails.push(None);
            } else {
                let jpeg = STANDARD.encode(&output.stdout);
                thumbnails.push(Some(format!("data:image/jpeg;base64,{jpeg}")));
            }
        }
        if thumbnails.iter().all(Option::is_none) {
            anyhow::bail!(
                "サムネイルを抽出できません: {}",
                failure.as_deref().unwrap_or("映像フレームがありません")
            );
        }
        Ok(thumbnails)
    }

    pub fn waveform(&self, path: &Path, duration: f64) -> Result<Vec<f32>> {
        let audio = self
            .ffprobe()
            .args([
                "-select_streams",
                "a:0",
                "-show_entries",
                "stream=channels",
                "-of",
                "csv=p=0",
                "-i",
            ])
            .arg(path)
            .output()
            .context("音声トラックの有無を取得できません")?;
        ensure!(audio.status.success(), "音声トラックを確認できません");
        if audio.stdout.is_empty() {
            return Ok(Vec::new());
        }
        let channels: usize = std::str::from_utf8(&audio.stdout)?
            .trim()
            .parse()
            .context("音声のチャンネル数を読み取れません")?;
        ensure!(channels > 0, "音声のチャンネル数が無効です");
        let mut decoder = media::playback_input(self.source(path), None)
            .args([
                "-map",
                "0:a:0",
                "-af",
                &format!("aresample={SAMPLE_RATE}:async=1:first_pts=0"),
                "-f",
                "s16le",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .context("音声波形用の ffmpeg を起動できません")?;
        let mut reader = BufReader::new(decoder.stdout.take().expect("piped audio samples"));
        let result = read_peaks(&mut reader, duration, channels);
        if result.is_err() {
            let _ = decoder.kill();
        }
        let status = decoder.wait()?;
        let peaks = result?;
        ensure!(status.success(), "音声波形の抽出に失敗しました");
        Ok(peaks)
    }

    pub fn frame_times(&self, path: &Path, origin: f64, duration: f64) -> Result<Vec<f64>> {
        let mut probe = self
            .ffprobe()
            .args([
                "-select_streams",
                "V:0",
                "-show_entries",
                "packet=pts_time",
                "-of",
                "csv=p=0",
                "-i",
            ])
            .arg(path)
            .stdout(Stdio::piped())
            .spawn()
            .context("フレーム時刻用の ffprobe を起動できません")?;
        let reader = BufReader::new(probe.stdout.take().expect("piped timestamps"));
        let mut times = Vec::new();
        let parsed = (|| -> Result<()> {
            for line in reader.lines() {
                let line = line?;
                if let Ok(pts) = line.split(',').next().unwrap_or_default().parse::<f64>() {
                    let time = pts - origin;
                    if time.is_finite() && time >= -0.000_001 && time < duration {
                        times.push(time.max(0.0));
                    }
                }
            }
            Ok(())
        })();
        if parsed.is_err() {
            let _ = probe.kill();
        }
        let status = probe.wait()?;
        parsed?;
        ensure!(
            status.success() && !times.is_empty(),
            "フレーム時刻を取得できません"
        );
        times.sort_unstable_by(f64::total_cmp);
        times.dedup();
        Ok(times)
    }
}

fn read_peaks(reader: &mut impl Read, duration: f64, channels: usize) -> Result<Vec<f32>> {
    let mut peaks = vec![0.0_f32; WAVEFORM_BINS];
    let bins_per_frame = WAVEFORM_BINS as f64 / (duration * SAMPLE_RATE as f64);
    let mut position = 0_usize;
    let mut bytes = [0_u8; 8192];
    let mut carry = 0;
    loop {
        let count = reader.read(&mut bytes[carry..])?;
        if count == 0 {
            break;
        }
        let data = &bytes[..count + carry];
        for &pair in data.as_chunks::<2>().0 {
            let bin = ((position / channels) as f64 * bins_per_frame) as usize;
            if let Some(peak) = peaks.get_mut(bin) {
                let sample = i16::from_le_bytes(pair);
                *peak = peak.max(f32::from(sample.unsigned_abs()) / 32_768.0);
            }
            position += 1;
        }
        carry = data.len() % 2;
        if carry != 0 {
            bytes[0] = data[data.len() - 1];
        }
    }
    ensure!(carry == 0, "音声波形のサンプルが途中で終わりました");
    Ok(peaks)
}

pub fn stepped_time(times: &[f64], position: f64, direction: i32) -> f64 {
    // Within a held frame, go one picture back from that frame or forward to
    // the start of the next one. Stay at the edges when no next image exists.
    let next = times.partition_point(|&time| time <= position + 0.000_001);
    let frame = match direction {
        1 => times.get(next),
        -1 => next.checked_sub(2).and_then(|index| times.get(index)),
        _ => None,
    };
    frame.copied().unwrap_or(position)
}

pub fn displayed_frame_time(times: &[f64], position: f64) -> Option<f64> {
    let next = times.partition_point(|&time| time <= position);
    times.get(next.checked_sub(1)?).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_use_picture_time_and_read_only_the_matching_caption() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("delayed.mp4");
        let status = VideoTools::default()
            .ffmpeg()
            .args([
                "-itsoffset",
                "1",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=64x48:r=4:d=2",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=4",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
            ])
            .arg(&path)
            .status()?;
        assert!(status.success());
        std::fs::write(
            path.with_extension("ja.vtt"),
            "WEBVTT\n\n00:00:01.200 --> 00:00:01.400\n村に到着\n\n00:00:02.000 --> 00:00:02.800\n別の場面\n",
        )?;
        let frames = reference_frames(&path, &[0.0, 1.1, 1.2, 3.5])?;
        assert_eq!(
            frames.iter().map(|frame| frame.time).collect::<Vec<_>>(),
            [1.0, 1.25]
        );
        assert!(frames[0].caption.is_empty());
        assert_eq!(frames[1].caption, "村に到着");
        assert!(
            frames
                .iter()
                .all(|frame| !frame.dark && !frame.jpeg.is_empty())
        );
        let (origin, duration) = range(&path)?;
        let times = frame_times(&path, origin, duration)?;
        assert_eq!(displayed_frame_time(&times, 0.5), None);
        for (position, expected) in [(1.1, 1.0), (2.9, 2.75)] {
            let time = displayed_frame_time(&times, position).context("displayed picture")?;
            let frame = reference_frame_at(&path, time)?.context("matching picture")?;
            assert_eq!(frame.time, expected);
        }
        Ok(())
    }

    #[test]
    fn waveform_preserves_peaks_in_opposite_stereo_channels() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("stereo.wav");
        let status = VideoTools::default()
            .ffmpeg()
            .args([
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=sin(2*PI*440*t)|-sin(2*PI*440*t):d=0.1:s=48000",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&path)
            .status()?;
        assert!(status.success());
        assert!(waveform(&path, 0.1)?.iter().any(|peak| *peak > 0.5));
        Ok(())
    }

    #[test]
    fn thumbnail_slots_after_the_picture_track_do_not_drop_earlier_images() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("audio-tail.mp4");
        let status = VideoTools::default()
            .ffmpeg()
            .args([
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=32x32:r=4:d=3",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=4",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
            ])
            .arg(&path)
            .status()?;
        assert!(status.success());
        let (_, duration) = range(&path)?;
        let images = thumbnails(&path, duration)?;
        assert_eq!(images.len(), THUMBNAILS);
        assert!(images[0].is_some());
        assert!(images.last().is_some_and(Option::is_none));
        Ok(())
    }

    #[test]
    fn stepping_uses_source_frames_even_when_intervals_are_uneven() {
        let times = [0.5, 0.53, 0.9, 1.1];
        assert_eq!(stepped_time(&times, 0.55, 1), 0.9);
        assert_eq!(stepped_time(&times, 0.55, -1), 0.5);
        assert_eq!(stepped_time(&times, 0.0, 1), 0.5);
        assert_eq!(stepped_time(&times, 1.1, 1), 1.1);
        assert_eq!(stepped_time(&times, 0.5, -1), 0.5);
    }
}
