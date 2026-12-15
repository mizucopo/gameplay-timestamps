//! Engine-independent speech recognition on the recording's playback timeline.

use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, ensure};

pub use crate::media::Cue;
use crate::media::{self, VideoTools};

pub const SAMPLE_RATE: usize = 16_000;
const CHUNK: usize = 450 * SAMPLE_RATE;
const CONTEXT: usize = 2 * SAMPLE_RATE;

/// Decode the first audio track as mono PCM. The recognizer receives up to
/// 450 seconds plus two seconds of context on each side, and returns cues in
/// seconds relative to the supplied samples. Output times are playback seconds.
/// No audio track or digital silence yields no cues and no recognizer calls.
pub fn transcribe(
    tools: &VideoTools,
    path: &Path,
    recognize: impl FnMut(&[i16]) -> Result<Vec<Cue>>,
) -> Result<Vec<Cue>> {
    let video = tools.source(path);
    if !media::has_audio(video)? {
        return Ok(Vec::new());
    }
    let mut child = media::playback_input(video, None)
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
        .context("音声抽出用の ffmpeg を起動できません")?;
    let pcm = child.stdout.take().expect("piped audio samples");
    let result = transcribe_pcm(pcm, CHUNK, CONTEXT, recognize);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let cues = result?;
    ensure!(status.success(), "音声を最後まで読み取れませんでした");
    Ok(cues)
}

struct Window {
    // Sample indices from playback zero. Only the central range owns speech.
    central: Range<u64>,
    offset: u64,
    samples: Vec<i16>,
}

fn windows(
    mut pcm: impl Read,
    chunk: usize,
    context: usize,
    mut visit: impl FnMut(Window) -> Result<()>,
) -> Result<()> {
    let mut bytes = Vec::with_capacity(2 * (chunk + 2 * context));
    let mut start = 0;
    let mut left = 0;
    loop {
        let missing = 2 * (left + chunk + context) - bytes.len();
        pcm.by_ref().take(missing as u64).read_to_end(&mut bytes)?;
        ensure!(bytes.len().is_multiple_of(2), "PCM が途中で終了しました");
        let available = bytes.len() / 2 - left;
        let middle = chunk.min(available);
        let end = start + middle as u64;
        // Ignore only exact silence in the center, even if context contains speech.
        if bytes[2 * left..2 * (left + middle)].iter().any(|&b| b != 0) {
            visit(Window {
                central: start..end,
                offset: start - left as u64,
                samples: bytes
                    .as_chunks()
                    .0
                    .iter()
                    .copied()
                    .map(i16::from_le_bytes)
                    .collect(),
            })?;
        }
        if available == middle {
            return Ok(());
        }
        // Retain the tail for left context and the lookahead for the next center.
        let discard = (left + middle).saturating_sub(context);
        bytes.drain(..2 * discard);
        left = left + middle - discard;
        start = end;
    }
}

impl Window {
    fn playback_cue(&self, cue: Cue) -> Option<Cue> {
        let text = cue.text.trim();
        if text.is_empty() || !cue.start.is_finite() || !cue.end.is_finite() {
            return None;
        }
        let millis = |sample: u64| sample as f64 * 1000.0 / SAMPLE_RATE as f64;
        let left = millis(self.offset);
        let right = millis(self.offset + self.samples.len() as u64);
        let start = (left + cue.start * 1000.0).max(left).round_ties_even();
        let end = (left + cue.end * 1000.0).min(right).round_ties_even();
        // A midpoint exactly at a boundary belongs to the following window.
        let central = millis(self.central.start)..millis(self.central.end);
        (start < end && central.contains(&start.midpoint(end))).then(|| Cue {
            start: start / 1000.0,
            end: end / 1000.0,
            text: text.into(),
        })
    }
}

fn transcribe_pcm(
    pcm: impl Read,
    chunk: usize,
    context: usize,
    mut recognize: impl FnMut(&[i16]) -> Result<Vec<Cue>>,
) -> Result<Vec<Cue>> {
    let mut cues = Vec::new();
    windows(pcm, chunk, context, |window| {
        let items = recognize(&window.samples)?;
        cues.extend(items.into_iter().filter_map(|cue| window.playback_cue(cue)));
        Ok(())
    })?;
    // Group by text first so another speaker cannot split duplicate matches.
    cues.sort_by(|a, b| a.text.cmp(&b.text).then(a.start.total_cmp(&b.start)));
    cues.dedup_by(|later, earlier| {
        if later.text == earlier.text && later.start < earlier.end {
            earlier.end = earlier.end.max(later.end);
            true
        } else {
            false
        }
    });
    media::sort_cues(&mut cues);
    Ok(cues)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(start: f64, end: f64, text: &str) -> Cue {
        Cue {
            start,
            end,
            text: text.into(),
        }
    }

    #[test]
    fn digital_silence_has_no_windows_to_transcribe() -> Result<()> {
        let cues = transcribe_pcm(&[0; 22][..], 4, 2, |_| panic!("silent window"))?;
        assert!(cues.is_empty());
        Ok(())
    }

    #[test]
    fn quiet_samples_keep_source_times_and_speech_context_across_silent_windows() -> Result<()> {
        let samples = [0_i16, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, -1];
        let pcm: Vec<_> = samples.into_iter().flat_map(i16::to_le_bytes).collect();
        let mut seen = Vec::new();
        windows(&pcm[..], 4, 2, |window| {
            seen.push((window.central, window.offset, window.samples));
            Ok(())
        })?;
        assert_eq!(
            seen,
            [
                (4..8, 2, samples[2..10].to_vec()),
                (12..14, 10, samples[10..].to_vec())
            ]
        );
        Ok(())
    }

    #[test]
    fn playback_cues_keep_the_gap_and_merge_only_overlapping_repetitions() -> Result<()> {
        // The first four seconds are silent. With one second of context,
        // the two non-silent windows start at playback seconds 3 and 7.
        let mut pcm = vec![0; 2 * 10 * SAMPLE_RATE];
        pcm[2 * 5 * SAMPLE_RATE] = 1;
        pcm[2 * 9 * SAMPLE_RATE] = 1;
        let mut answers = [
            vec![
                cue(5.1, 5.9, "右の余白"),
                cue(4.5, 5.5, "境界は次の区間"),
                cue(4.3, 5.1, " ここだ "),
                cue(4.4, 4.5, "別の声"),
                cue(1.1, 1.2, "静かな声"),
            ],
            vec![
                cue(-1.0, 0.9, "左の余白"),
                cue(2.5, 4.0, "最後"),
                cue(1.6, 1.9, "ここだ"),
                cue(0.6, 1.6, "ここだ"),
                cue(0.5, 1.5, "境界"),
                cue(1.0, 1.0, "長さゼロ"),
                cue(f64::NAN, 3.0, "不明"),
                cue(1.0, 2.0, "　"),
            ],
        ]
        .into_iter();
        let cues = transcribe_pcm(&pcm[..], 4 * SAMPLE_RATE, SAMPLE_RATE, |_| {
            Ok(answers.next().unwrap())
        })?;
        assert_eq!(
            cues,
            [
                cue(4.1, 4.2, "静かな声"),
                cue(7.3, 8.6, "ここだ"),
                cue(7.4, 7.5, "別の声"),
                cue(7.5, 8.5, "境界"),
                cue(8.6, 8.9, "ここだ"),
                cue(9.5, 10.0, "最後"),
            ]
        );
        Ok(())
    }

    #[test]
    fn truncated_pcm_does_not_publish_partial_results() {
        let result = transcribe_pcm(&[1; 193][..], 64, 32, |_| Ok(vec![cue(0.0, 0.002, "発話")]));
        assert!(result.is_err());
    }

    #[test]
    fn delayed_quiet_audio_uses_playback_zero_even_with_a_container_offset() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("delayed.mkv");
        let tools = VideoTools::default();
        let status = tools
            .ffmpeg()
            .args([
                "-f",
                "lavfi",
                "-i",
                "color=s=32x32:r=1:d=901",
                "-itsoffset",
                "900.125",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=1/32768:s=16000:d=0.25",
                "-c:v",
                "mpeg4",
                "-c:a",
                "pcm_s16le",
                "-output_ts_offset",
                "7",
            ])
            .arg(&path)
            .status()?;
        assert!(status.success());
        let cues = transcribe(&tools, &path, |samples| {
            let first = samples.iter().position(|&s| s != 0).unwrap();
            // Two silent 450-second windows were skipped. The recognizer
            // sees two seconds of context and 125 ms of leading silence.
            assert_eq!(first, 34_000);
            assert!(samples[first..].iter().all(|&s| s == 1));
            Ok(vec![cue(
                first as f64 / SAMPLE_RATE as f64,
                samples.len() as f64 / SAMPLE_RATE as f64,
                "声",
            )])
        })?;
        assert_eq!(cues, [cue(900.125, 900.375, "声")]);
        Ok(())
    }

    #[test]
    fn video_only_does_not_invoke_the_recognizer() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("video.mkv");
        let tools = VideoTools::default();
        let status = tools
            .ffmpeg()
            .args([
                "-f",
                "lavfi",
                "-i",
                "color=s=32x32:r=4:d=1",
                "-c:v",
                "mpeg4",
            ])
            .arg(&path)
            .status()?;
        assert!(status.success());
        assert!(transcribe(&tools, &path, |_| panic!("no audio"))?.is_empty());
        Ok(())
    }
}
