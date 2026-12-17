//! Read local recordings on the player's timeline. Frames are streamed from a
//! single FFmpeg decoder, including when audio and subtitle tracks are absent.

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(crate) mod gpu;

pub struct Frame {
    pub second: u64,
    pub jpeg: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct VideoTools {
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
}

impl VideoTools {
    pub(crate) fn source<'a>(&'a self, path: &'a Path) -> VideoSource<'a> {
        VideoSource {
            path,
            tools: self,
            staged: None,
        }
    }

    pub(crate) fn ffprobe(&self) -> Command {
        let mut cmd = crate::video_tool::command(self.ffprobe.as_deref(), "ffprobe");
        cmd.args(["-v", "error", "-protocol_whitelist", "file,pipe"]);
        cmd
    }

    pub(crate) fn ffmpeg(&self) -> Command {
        let mut cmd = crate::video_tool::command(self.ffmpeg.as_deref(), "ffmpeg");
        cmd.args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file,pipe",
        ]);
        cmd
    }
}

#[derive(Clone, Copy)]
pub(crate) struct VideoSource<'a> {
    pub(crate) path: &'a Path,
    pub(crate) tools: &'a VideoTools,
    pub(crate) staged: Option<&'a gpu::StagedFrames>,
}

#[cfg(test)]
impl<'a> VideoSource<'a> {
    pub(crate) fn from_path(path: &'a Path) -> Self {
        static PATH_TOOLS: VideoTools = VideoTools {
            ffmpeg: None,
            ffprobe: None,
        };
        PATH_TOOLS.source(path)
    }
}

#[derive(Deserialize)]
struct Probe {
    streams: Vec<Stream>,
    format: Format,
}

#[derive(Deserialize)]
struct Stream {
    index: usize,
    codec_type: String,
    start_time: Option<String>,
    tags: Option<Tags>,
    pix_fmt: Option<String>,
    duration: Option<String>,
    #[serde(default)]
    side_data_list: Vec<SideData>,
}

#[derive(Deserialize)]
struct SideData {
    side_data_type: Option<String>,
}

impl Probe {
    fn starts_at_origin(&self, stream: &Stream) -> bool {
        stream.start_time == self.format.start_time
            && stream
                .start_time
                .as_deref()
                .is_some_and(|value| value.parse::<f64>().is_ok_and(f64::is_finite))
    }
}

#[derive(Deserialize)]
struct Format {
    start_time: Option<String>,
    duration: Option<String>,
}

#[derive(Deserialize)]
struct Tags {
    language: Option<String>,
}

fn probe_command(video: VideoSource<'_>, only_video: bool, entries: &str) -> Command {
    let mut cmd = video.tools.ffprobe();
    if only_video {
        cmd.args(["-select_streams", "V:0"]);
    }
    cmd.args(["-show_entries", entries, "-of", "json", "-i"])
        .arg(video.path);
    cmd
}

fn probe(video: VideoSource<'_>, only_video: bool) -> Result<Probe> {
    let output = probe_command(
        video,
        only_video,
        "stream=index,codec_type,start_time:stream_tags=language:format=start_time,duration",
    )
    .output()
    .context("ffprobe を起動できません")?;
    ensure!(
        output.status.success(),
        "ffprobe: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    serde_json::from_slice(&output.stdout).context("ffprobe の出力を読み取れません")
}

pub(crate) fn has_audio(video: VideoSource<'_>) -> Result<bool> {
    Ok(probe(video, false)?
        .streams
        .iter()
        .any(|s| s.codec_type == "audio"))
}

pub(crate) fn playback_range(video: VideoSource<'_>) -> Result<(f64, f64)> {
    let info = probe(video, true)?;
    ensure!(!info.streams.is_empty(), "映像トラックがありません");
    let duration = info
        .format
        .duration
        .as_deref()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .context("動画の長さを取得できません")?;
    let start_time = info
        .format
        .start_time
        .as_deref()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(0.0);
    Ok((start_time, duration))
}

fn ffmpeg_input(video: VideoSource<'_>) -> Command {
    let mut cmd = video.tools.ffmpeg();
    cmd.arg("-i").arg(video.path);
    cmd
}

// FFmpeg 9.1 can emit a first frame even when its rounded PTS equals EOF.
// Mark the original frames, then put an unmarked frame at EOF so it wins
// that tie. Only original frames may survive the sampling step.
pub const PLAYBACK_FPS: &str = concat!(
    "metadata=mode=add:key=source_frame:value=1,tpad=stop=1,",
    "fps=1:round=up:eof_action=pass,metadata=mode=select:key=source_frame"
);
pub const FRAME_SCALE: &str = "scale=w='min(iw,1920)':h='min(ih,1920)':force_original_aspect_ratio=decrease:force_divisible_by=2";

pub fn playback_input(video: VideoSource<'_>, seek: Option<u64>) -> Command {
    let mut cmd = video.tools.ffmpeg();
    cmd.args(["-copyts", "-start_at_zero"]);
    if let Some(second) = seek {
        cmd.args(["-noaccurate_seek", "-ss", &second.to_string()]);
    }
    cmd.arg("-i").arg(video.path);
    cmd
}

// The multipart JPEG stream has no PTS. Read the first filtered output PTS
// once, in seconds, before streaming a delayed track. Container start_time
// metadata can be absent or rounded and need not identify a displayed frame.
fn first_playback_second(video: VideoSource<'_>) -> Result<u64> {
    let output = playback_input(video, None)
        .args([
            "-map",
            "0:V:0",
            "-vf",
            &format!("{PLAYBACK_FPS},trim=start=0,scale=2:2"),
            "-frames:v",
            "1",
            "-fps_mode",
            "passthrough",
            "-enc_time_base",
            "1:1",
            "-c:v",
            "rawvideo",
            "-f",
            "framecrc",
            "pipe:1",
        ])
        .output()
        .context("映像の最初の再生秒を取得できません")?;
    ensure!(
        output.status.success(),
        "ffmpeg: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    // framecrc columns: stream, DTS, PTS, duration, size, CRC.
    let info = std::str::from_utf8(&output.stdout)?;
    let row = info
        .lines()
        .find(|s| !s.starts_with('#') && !s.trim().is_empty())
        .context("整数の再生秒に表示される映像フレームがありません")?;
    row.split(',')
        .nth(2)
        .context("映像フレームの PTS がありません")?
        .trim()
        .parse()
        .context("映像フレームの PTS を読み取れません")
}

fn origin_filter(step: u32, transfer: &str) -> String {
    format!(
        "setpts=PTS-STARTPTS,fps=1/{step}:start_time=0:round=up:eof_action=pass,{transfer}{FRAME_SCALE}"
    )
}

fn jpeg_output(mut decoder: Command, filter: &str) -> Command {
    decoder.args([
        "-map", "0:V:0", "-vf", filter, "-c:v", "mjpeg", "-q:v", "3", "-f", "mpjpeg", "pipe:1",
    ]);
    decoder
}

/// Sample the screen at the first whole playback second containing video and
/// every step seconds thereafter. A held VFR picture remains on screen until
/// the following source PTS.
pub fn scan(
    video: VideoSource<'_>,
    step: u32,
    on_frame: impl FnMut(Frame) -> Result<()>,
) -> Result<()> {
    ensure!(step > 0, "映像の走査間隔は 1 秒以上にしてください");
    if step == crate::SCAN_STEP
        && let Some(staged) = video.staged
    {
        return staged.replay(on_frame);
    }
    let info = probe(video, true)?;
    let stream = info.streams.first().context("映像トラックがありません")?;
    let (decoder, filter, first_second) = if info.starts_at_origin(stream) {
        // At the playback origin the stream-relative and absolute grids agree.
        (ffmpeg_input(video), origin_filter(step, ""), 0)
    } else {
        // Run the same integer-second filter as sparse seeks before selecting
        // the requested stride. Do not pad a missing first or last picture.
        let first = first_playback_second(video)?;
        let mut decoder = playback_input(video, None);
        decoder.args([
            "-fps_mode",
            "passthrough",
            "-enc_time_base",
            "1:1",
            "-pix_fmt",
            "yuvj420p",
        ]);
        (
            decoder,
            format!("{PLAYBACK_FPS},trim=start=0,select='not(mod(n,{step}))',{FRAME_SCALE}"),
            first,
        )
    };
    stream_frames(jpeg_output(decoder, &filter), first_second, step, on_frame)
}

fn stream_frames(
    mut decoder: Command,
    first_second: u64,
    step: u32,
    mut on_frame: impl FnMut(Frame) -> Result<()>,
) -> Result<()> {
    let mut child = decoder
        .stdout(Stdio::piped())
        .spawn()
        .context("ffmpeg を起動できません")?;
    let stdout = child.stdout.take().expect("piped ffmpeg stdout");
    let read_frames = || -> Result<()> {
        let mut source = BufReader::new(stdout);
        let mut second = first_second;
        while let Some(jpeg) = next_jpeg(&mut source)? {
            on_frame(Frame { second, jpeg })?;
            second += u64::from(step);
        }
        ensure!(
            second > first_second,
            "録画から映像フレームを取得できません"
        );
        Ok(())
    };
    let outcome = read_frames();
    if outcome.is_err() {
        let _ = child.kill();
    }
    let status = child.wait();
    outcome?;
    ensure!(status?.success(), "ffmpeg が映像の走査に失敗しました");
    Ok(())
}

// The mpjpeg muxer writes a Content-length header for each JPEG and a final
// boundary at EOF. Read exactly that many bytes, even if the payload itself
// contains bytes resembling a marker.
fn next_jpeg(source: &mut impl BufRead) -> Result<Option<Vec<u8>>> {
    let mut line = String::new();
    let mut length = None;
    loop {
        line.clear();
        if source.read_line(&mut line)? == 0 {
            ensure!(length.is_none(), "JPEG のヘッダーが途中で終了しました");
            return Ok(None);
        }
        let header = line.trim_end();
        if let Some(value) = header.strip_prefix("Content-length:") {
            length = Some(value.trim().parse::<usize>()?);
        } else if header.is_empty()
            && let Some(bytes) = length
        {
            ensure!(bytes > 0, "空の JPEG フレームです");
            let mut jpeg = vec![0; bytes];
            source
                .read_exact(&mut jpeg)
                .context("JPEG フレームが途中で終了しました")?;
            return Ok(Some(jpeg));
        }
    }
}

/// Read UTF-8 SRT/WebVTT beside the video (Japanese variants first), or one
/// embedded subtitle track, preferring Japanese.
pub fn cues(video: VideoSource<'_>) -> Vec<Cue> {
    let mut cues = ["ja.srt", "ja.vtt", "jpn.srt", "jpn.vtt", "srt", "vtt"]
        .iter()
        .filter_map(|ext| fs::read_to_string(video.path.with_extension(ext)).ok())
        .map(|text| parse_cues(&text))
        .find(|cues| !cues.is_empty())
        .unwrap_or_default();
    if cues.is_empty() {
        let streams = probe(video, false).map(|p| p.streams).unwrap_or_default();
        let mut tracks: Vec<_> = streams
            .iter()
            .filter(|s| s.codec_type == "subtitle")
            .collect();
        tracks.sort_by_key(|s| {
            let lang = s
                .tags
                .as_ref()
                .and_then(|t| t.language.as_deref())
                .unwrap_or("");
            !matches!(lang, "ja" | "jpn" | "ja-JP")
        });
        for track in tracks {
            let mut cmd = ffmpeg_input(video);
            cmd.args(["-map", &format!("0:{}", track.index), "-f", "srt", "pipe:1"]);
            if let Ok(found) = timed_output(&mut cmd)
                && !found.is_empty()
            {
                cues = found;
                break;
            }
        }
    }
    sort_cues(&mut cues);
    cues.dedup();
    cues
}

pub(crate) fn sort_cues(cues: &mut [Cue]) {
    cues.sort_by(|a, b| {
        a.start
            .total_cmp(&b.start)
            .then(a.end.total_cmp(&b.end))
            .then(a.text.cmp(&b.text))
    });
}

fn timed_output(command: &mut Command) -> Result<Vec<Cue>> {
    let output = command.stdin(Stdio::null()).output()?;
    ensure!(output.status.success(), "{}", output.status);
    Ok(parse_cues(std::str::from_utf8(&output.stdout)?))
}

fn parse_cues(input: &str) -> Vec<Cue> {
    let mut cues = Vec::new();
    let mut block = Vec::new();
    for line in input
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .chain([""])
    {
        if line.is_empty() {
            if let Some(cue) = cue_block(&block) {
                cues.push(cue);
            }
            block.clear();
        } else {
            block.push(line);
        }
    }
    cues
}

fn cue_block(lines: &[&str]) -> Option<Cue> {
    let (first, rest) = lines.split_first()?;
    if matches!(
        first.split_whitespace().next()?,
        "WEBVTT" | "NOTE" | "STYLE" | "REGION"
    ) {
        return None;
    }
    let (timing, body) = if first.contains("-->") {
        (first, rest)
    } else {
        rest.split_first()?
    };
    let (start, end) = timing.split_once("-->")?;
    let start = subtitle_time(start.trim())?;
    let end = subtitle_time(end.split_whitespace().next()?)?;
    let mut text = String::new();
    let mut in_tag = false;
    for ch in body.join(" ").chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => text.push(ch),
            _ => {}
        }
    }
    let text = text
        .trim()
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    (start < end && has_speech(&text)).then_some(Cue { start, end, text })
}

// A caption consisting entirely of sound descriptions, timing marks or music
// symbols cannot nominate or name a dialogue event. Retain speaker tags on
// lines that also have spoken words.
fn has_speech(text: &str) -> bool {
    let mut close = None;
    let mut letters = String::new();
    for ch in text.chars() {
        if let Some(end) = close {
            if ch == end {
                close = None;
            }
            continue;
        }
        close = match ch {
            '[' => Some(']'),
            '［' => Some('］'),
            '【' => Some('】'),
            '(' => Some(')'),
            '（' => Some('）'),
            _ => None,
        };
        if ch.is_alphabetic() && !matches!(ch, 'ー' | 'ｰ' | '々' | 'ゝ' | 'ゞ' | 'ヽ' | 'ヾ')
        {
            letters.extend(ch.to_lowercase());
        }
    }
    !matches!(
        letters.as_str(),
        "" | "music"
            | "musicplaying"
            | "backgroundmusic"
            | "bgm"
            | "sfx"
            | "silence"
            | "applause"
            | "laughter"
            | "音楽"
            | "拍手"
            | "効果音"
            | "無音"
    )
}

fn subtitle_time(value: &str) -> Option<f64> {
    let mut fields = value.rsplit(':');
    let sec: f64 = fields.next()?.replace(',', ".").parse().ok()?;
    let min: u32 = fields.next()?.parse().ok()?;
    let hours: u64 = fields.next().unwrap_or("0").parse().ok()?;
    let time = hours as f64 * 3600.0 + f64::from(min) * 60.0 + sec;
    (fields.next().is_none()
        && min < 60
        && (0.0..60.0).contains(&sec)
        && time < (i64::MAX / 1_000_000 - 10) as f64)
        .then_some(time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timed_caption_blocks_keep_playback_times_and_drop_non_cues() {
        let vtt = "\u{feff}WEBVTT\r\n\r\nNOTE memo\r\n00:00.000 --> 00:01.000\r\n余白\r\n\r\nline-A\r\n02:40:10.125 --> 02:40:12.200 align:start\r\n<v 旅人>ここは\r\nどこ？</v>\r\n\r\n00:90.000 --> 00:91.000\r\n無効\r\n";
        assert_eq!(
            parse_cues(vtt),
            vec![Cue {
                start: 9610.125,
                end: 9612.2,
                text: "ここは どこ？".to_string(),
            }]
        );
    }

    #[test]
    fn sound_annotations_and_punctuation_cannot_trigger_speech_inference() {
        let cues = [
            "……！？",
            "♪ ～ ー ♪",
            "[door slams]",
            "（歓声）【拍手】",
            "♪ Music ♪",
            "【村人】「橋を渡って」",
            "[Speaker] The gate is open.",
        ];
        let srt = cues
            .into_iter()
            .map(|line| format!("00:01.000 --> 00:03.000\n{line}\n\n"))
            .collect::<String>();
        let spoken: Vec<_> = parse_cues(&srt).into_iter().map(|cue| cue.text).collect();
        assert_eq!(
            spoken,
            ["【村人】「橋を渡って」", "[Speaker] The gate is open."]
        );
    }

    #[test]
    fn an_incomplete_jpeg_is_never_emitted_as_evidence() {
        assert!(next_jpeg(&mut &b"Content-length: 4\r\n\r\nab"[..]).is_err());
    }

    fn make_video(args: &[&str], path: &Path) -> Result<()> {
        let output = Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error"])
            .args(args)
            .arg(path)
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    #[test]
    fn silent_vfr_samples_the_screen_at_real_elapsed_seconds() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("recording.mp4");
        make_video(
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=32x32:r=4:d=1",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=32x32:r=4:d=1",
                "-filter_complex",
                "[0:v][1:v]concat=n=2:v=1:a=0,select='eq(n,0)+eq(n,4)+eq(n,5)',setpts='if(eq(N,0),0,if(eq(N,1),2.25,3.25))/TB'",
                "-c:v",
                "mpeg4",
                "-enc_time_base",
                "1:4",
                "-fps_mode",
                "vfr",
                "-output_ts_offset",
                "7",
            ],
            &video,
        )?;
        let mut frames = Vec::new();
        scan(VideoSource::from_path(&video), 1, |frame| {
            frames.push(frame);
            Ok(())
        })?;
        assert_eq!(
            frames.iter().map(|f| f.second).collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        assert_eq!(frames[0].jpeg, frames[2].jpeg);
        assert_ne!(frames[2].jpeg, frames[3].jpeg); // First blue PTS is 2.25 s.
        assert!(cues(VideoSource::from_path(&video)).is_empty());
        fs::write(
            video.with_extension("ja.vtt"),
            "WEBVTT\n\n00:01.000 --> 00:02.250\n洞窟へ\n",
        )?;
        assert_eq!(cues(VideoSource::from_path(&video))[0].text, "洞窟へ");
        Ok(())
    }

    #[test]
    fn delayed_video_and_embedded_text_share_the_audio_playback_origin() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("recording.mp4");
        let subtitles = dir.path().join("track.srt");
        fs::write(&subtitles, "1\n00:00:00,800 --> 00:00:01,300\n出発\n")?;
        make_video(
            &[
                "-itsoffset",
                "1.25",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=32x32:r=4:d=2.25",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=d=4.5",
                "-i",
                subtitles.to_str().unwrap(),
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:s",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
                "-c:s",
                "mov_text",
                "-fps_mode",
                "passthrough",
            ],
            &video,
        )?;
        let mut times = Vec::new();
        scan(VideoSource::from_path(&video), 1, |frame| {
            times.push(frame.second);
            Ok(())
        })?;
        assert_eq!(times, [2, 3]); // The first video PTS is 1.25; at 1 s only audio is playing.
        let expected = vec![Cue {
            start: 0.8,
            end: 1.3,
            text: "出発".to_string(),
        }];
        let video = VideoSource::from_path(&video);
        assert_eq!(cues(video), expected);
        fs::write(video.path.with_extension("ja.vtt"), "WEBVTT\n")?;
        fs::write(
            video.path.with_extension("srt"),
            "1\n00:00:02,000 --> 00:00:02,750\n発話です\n\n2\n00:00:01,000 --> 00:00:02,000\n準備\n",
        )?;
        let external = cues(video);
        assert_eq!(external.len(), 2);
        assert_eq!(external[0].text, "準備");
        assert_eq!(
            (
                external[1].start,
                external[1].end,
                external[1].text.as_str()
            ),
            (2.0, 2.75, "発話です")
        );
        Ok(())
    }
}
