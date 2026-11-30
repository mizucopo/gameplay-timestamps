use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};

use crate::media;

const THUMBNAILS: usize = 12;
const WAVEFORM_BINS: usize = 960;
const SAMPLE_RATE: usize = 2000;

pub fn range(path: &Path) -> Result<(f64, f64)> {
    media::playback_range(path)
}

pub fn thumbnails(path: &Path, duration: f64) -> Result<Vec<Option<String>>> {
    (0..THUMBNAILS)
        .map(|index| {
            let target = (index as f64 + 0.5) * duration / THUMBNAILS as f64;
            let output = media::ffmpeg()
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
            ensure!(
                output.status.success(),
                "サムネイルを抽出できません: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok((!output.stdout.is_empty())
                .then(|| format!("data:image/jpeg;base64,{}", STANDARD.encode(&output.stdout))))
        })
        .collect()
}

pub fn waveform(path: &Path, duration: f64) -> Result<Vec<f32>> {
    let audio = media::ffprobe()
        .args([
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=index",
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
    let mut decoder = media::playback_input(path, None)
        .args([
            "-map",
            "0:a:0",
            "-af",
            &format!("aresample={SAMPLE_RATE}:async=1:first_pts=0"),
            "-ac",
            "1",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .context("音声波形用の ffmpeg を起動できません")?;
    let mut reader = BufReader::new(decoder.stdout.take().expect("piped audio samples"));
    let result = read_peaks(&mut reader, duration);
    if result.is_err() {
        let _ = decoder.kill();
    }
    let status = decoder.wait()?;
    let peaks = result?;
    ensure!(status.success(), "音声波形の抽出に失敗しました");
    Ok(peaks)
}

fn read_peaks(reader: &mut impl Read, duration: f64) -> Result<Vec<f32>> {
    let mut peaks = vec![0.0_f32; WAVEFORM_BINS];
    let bins_per_sample = WAVEFORM_BINS as f64 / (duration * SAMPLE_RATE as f64);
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
            let bin = (position as f64 * bins_per_sample) as usize;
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

pub fn frame_times(path: &Path, origin: f64, duration: f64) -> Result<Vec<f64>> {
    let mut probe = media::ffprobe()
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

#[cfg(test)]
mod tests {
    use super::*;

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
