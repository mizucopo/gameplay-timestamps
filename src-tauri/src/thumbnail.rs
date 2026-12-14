mod gemini;

use std::{collections::VecDeque, io::Cursor, path::Path};

use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use gameplay_timestamps::review::video::{ReferenceFrame, VideoTools};
use image::{DynamicImage, ImageFormat, ImageReader, Limits, imageops::FilterType};
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};

pub use gemini::Gemini;
use gemini::Scene;

pub fn client(key: Option<String>) -> Result<Gemini> {
    Gemini::new(api_key(key.as_deref().unwrap_or_default())?)
}

fn api_key(key: &str) -> Result<HeaderValue> {
    let key = key.trim();
    ensure!(
        !key.is_empty(),
        "右上の設定から Gemini API キーを入力してください"
    );
    ensure!(
        key.len() <= 512 && key.bytes().all(|byte| byte.is_ascii_graphic()),
        "Gemini API キーの形式が無効です"
    );
    let mut header =
        HeaderValue::from_str(key).map_err(|_| anyhow!("Gemini API キーの形式が無効です"))?;
    header.set_sensitive(true);
    Ok(header)
}

#[derive(Deserialize)]
pub struct Hint {
    pub time: f64,
    pub label: String,
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Source {
    Recommended,
    Manual { position: f64 },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Png,
    Jpeg,
}

impl Format {
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Png => &["png"],
            Self::Jpeg => &["jpg", "jpeg"],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
        }
    }
}

#[derive(Serialize)]
pub struct Preview {
    id: usize,
    time: f64,
    summary: String,
    image: String,
}

struct Draft {
    time: f64,
    png: Vec<u8>,
}

pub(super) struct Reference {
    frame: ReferenceFrame,
    context: String,
}

impl Reference {
    fn new(frame: ReferenceFrame, hints: &[Hint]) -> Self {
        let nearby = hints
            .iter()
            .filter_map(|hint| {
                let distance = (hint.time - frame.time).abs();
                (distance <= 3.0).then_some((distance, &hint.label))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let mut context = frame.caption.clone();
        if let Some((_, label)) = nearby {
            if !context.is_empty() {
                context.push('\n');
            }
            context.extend(label.chars().take(160));
        }
        Self { frame, context }
    }
}

struct Choice {
    reference: Reference,
    summary: String,
}

#[derive(Default)]
pub struct Thumbnails {
    pending: Option<VecDeque<Choice>>,
    tools: VideoTools,
    drafts: Vec<Draft>,
}

impl Thumbnails {
    pub fn recommended(
        &mut self,
        path: &Path,
        duration: f64,
        hints: &[Hint],
        tools: &VideoTools,
        gemini: &Gemini,
    ) -> Result<Option<Preview>> {
        if self.pending.is_none() || self.tools != *tools {
            let frames: Vec<_> = tools
                .reference_frames(path, &sample_positions(duration, hints))?
                .into_iter()
                .filter(|frame| !frame.dark)
                .map(|frame| Reference::new(frame, hints))
                .collect();
            let ranked = if frames.is_empty() {
                Vec::new()
            } else {
                gemini.rank(&frames)?
            };
            self.pending = Some(shortlist(frames, ranked, duration)?);
            self.tools = tools.clone();
        }
        self.next(duration, |choice| {
            gemini.generate(&choice.reference, &choice.summary)
        })
    }

    fn next(
        &mut self,
        duration: f64,
        generate: impl FnOnce(&Choice) -> Result<Option<Vec<u8>>>,
    ) -> Result<Option<Preview>> {
        let pending = self.pending.as_mut().context("場面の候補がありません")?;
        let gap = scene_gap(duration);
        while let Some(choice) = pending.front() {
            if self
                .drafts
                .iter()
                .any(|draft| (draft.time - choice.reference.frame.time).abs() <= gap)
            {
                pending.pop_front();
                continue;
            }
            let Some(bytes) = generate(choice)? else {
                pending.pop_front();
                anyhow::bail!(
                    "Gemini がこの場面の画像生成を受け付けませんでした。もう一度押すと次の候補を確認できます"
                );
            };
            let png = normalize_png(&bytes)?;
            let choice = pending
                .pop_front()
                .expect("a generated choice is still pending");
            return Ok(Some(self.add(choice, png)));
        }
        Ok(None)
    }

    pub fn manual(
        &mut self,
        path: &Path,
        time: f64,
        hints: &[Hint],
        tools: &VideoTools,
        gemini: &Gemini,
    ) -> Result<Preview> {
        let frame = tools
            .reference_frame_at(path, time)?
            .context("表示中のフレームを抽出できません。タイムラインで別の位置を選んでください")?;
        let reference = Reference::new(frame, hints);
        let bytes = gemini
            .generate(&reference, "選択された参照画像に写る場面")?
            .context(
                "Gemini がこの場面の画像生成を受け付けませんでした。別の位置を選んでください",
            )?;
        let png = normalize_png(&bytes)?;
        Ok(self.add(
            Choice {
                reference,
                summary: "タイムラインで選んだ場面".to_owned(),
            },
            png,
        ))
    }

    fn add(&mut self, choice: Choice, png: Vec<u8>) -> Preview {
        let time = choice.reference.frame.time;
        let image = format!("data:image/png;base64,{}", STANDARD.encode(&png));
        let id = self.drafts.len();
        self.drafts.push(Draft { time, png });
        Preview {
            id,
            time,
            summary: choice.summary,
            image,
        }
    }

    pub fn export(&self, id: usize, format: Format) -> Result<Vec<u8>> {
        let draft = self.drafts.get(id).context("保存する生成案がありません")?;
        match format {
            Format::Png => Ok(draft.png.clone()),
            Format::Jpeg => {
                let image = decode_image(&draft.png)?.into_rgb8();
                let mut jpeg = Vec::new();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
                    .encode_image(&image)?;
                Ok(jpeg)
            }
        }
    }
}

fn scene_gap(duration: f64) -> f64 {
    (duration / 15.0).min(5.0)
}

fn sample_positions(duration: f64, hints: &[Hint]) -> Vec<f64> {
    let count = ((duration / 2.0).ceil() as usize).clamp(3, 16);
    let mut positions: Vec<_> = (0..count)
        .map(|index| index as f64 * duration / count as f64)
        .collect();
    let mut markers: Vec<_> = hints
        .iter()
        .map(|hint| hint.time)
        .filter(|time| (0.0..duration).contains(time))
        .collect();
    markers.sort_unstable_by(f64::total_cmp);
    markers.dedup();
    // Add marker positions across the recording without losing the even coverage.
    let count = markers.len().min(8);
    for index in 0..count {
        let time = markers[index * markers.len() / count];
        if positions.iter().all(|other| (other - time).abs() > 0.5) {
            positions.push(time);
        }
    }
    positions.sort_unstable_by(f64::total_cmp);
    positions
}

fn shortlist(
    frames: Vec<Reference>,
    ranked: Vec<Scene>,
    duration: f64,
) -> Result<VecDeque<Choice>> {
    let mut frames: Vec<_> = frames.into_iter().map(Some).collect();
    let mut choices: VecDeque<Choice> = VecDeque::new();
    for scene in ranked.into_iter().take(6) {
        let summary: String = scene.summary.trim().chars().take(240).collect();
        let frame = frames
            .get_mut(scene.frame)
            .context("Gemini が存在しない場面を返しました。再試行できます")?;
        if let Some(reference) = frame.take()
            && !summary.is_empty()
            && choices.iter().all(|choice| {
                choice.summary != summary
                    && choice.reference.frame.jpeg != reference.frame.jpeg
                    && (choice.reference.frame.time - reference.frame.time).abs()
                        > scene_gap(duration)
            })
        {
            choices.push_back(Choice { reference, summary });
        }
    }
    Ok(choices)
}

fn decode_image(bytes: &[u8]) -> Result<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    ensure!(
        matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Jpeg)),
        "完成画像の形式に対応していません"
    );
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|_| anyhow!("完成画像を読み取れません"))
}

fn normalize_png(bytes: &[u8]) -> Result<Vec<u8>> {
    let image = decode_image(bytes)?.resize_to_fill(1280, 720, FilterType::Lanczos3);
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png)?;
    Ok(png.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(time: f64, color: u8) -> Reference {
        Reference {
            frame: ReferenceFrame {
                time,
                jpeg: vec![color],
                caption: String::new(),
                dark: false,
            },
            context: String::new(),
        }
    }

    #[test]
    fn cleared_gemini_key_does_not_use_the_environment() {
        if std::env::var_os("GEMINI_API_KEY").is_some() {
            assert!(client(None).is_err());
            return;
        }
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "thumbnail::tests::cleared_gemini_key_does_not_use_the_environment",
            ])
            .env("GEMINI_API_KEY", "obsolete")
            .output()
            .unwrap();
        assert!(result.status.success());
    }

    #[test]
    fn recommendation_sampling_preserves_full_coverage_with_or_without_hints() {
        let baseline = sample_positions(120.0, &[]);
        let hints = (0..50)
            .map(|index| Hint {
                time: 2.0 * f64::from(index) + 1.0,
                label: String::new(),
            })
            .collect::<Vec<_>>();
        let enriched = sample_positions(120.0, &hints);
        assert_eq!(baseline.len(), 16);
        assert!(enriched.len() > baseline.len() && enriched.len() <= 24);
        assert!(baseline.iter().all(|time| enriched.contains(time)));
        assert!(enriched.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn failed_generation_retries_the_same_scene_and_preserves_earlier_export() -> Result<()> {
        let mut raw = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(64, 48).write_to(&mut raw, ImageFormat::Png)?;
        let raw = raw.into_inner();
        let ranked = vec![
            Scene {
                frame: 0,
                summary: "広場で待ち合わせる".into(),
            },
            Scene {
                frame: 1,
                summary: "同じ広場の別カット".into(),
            },
            Scene {
                frame: 2,
                summary: "洞窟の入口に到着する".into(),
            },
            Scene {
                frame: 3,
                summary: "城で交戦する".into(),
            },
        ];
        let candidates = shortlist(
            vec![
                reference(10.0, 1),
                reference(45.0, 1),
                reference(60.0, 2),
                reference(80.0, 3),
            ],
            ranked,
            100.0,
        )?;
        let mut thumbnails = Thumbnails {
            pending: Some(candidates),
            ..Default::default()
        };
        let first = thumbnails
            .next(100.0, |_| Ok(Some(raw.clone())))?
            .context("first image")?;
        assert_eq!(first.time, 10.0);
        // A refused scene may be bypassed, whereas a malformed response can be retried.
        assert!(thumbnails.next(100.0, |_| Ok(None)).is_err());
        assert!(thumbnails.next(100.0, |_| Ok(Some(vec![0]))).is_err());
        assert_eq!(thumbnails.drafts.len(), 1);
        let second = thumbnails
            .next(100.0, |_| Ok(Some(raw)))?
            .context("second image")?;
        assert_eq!(second.time, 80.0);
        assert!(
            thumbnails
                .next(100.0, |_| panic!("candidates exhausted"))?
                .is_none()
        );

        let png = thumbnails.export(first.id, Format::Png)?;
        let jpeg = thumbnails.export(first.id, Format::Jpeg)?;
        assert_eq!(image::guess_format(&png)?, ImageFormat::Png);
        assert_eq!(image::guess_format(&jpeg)?, ImageFormat::Jpeg);
        for bytes in [png, jpeg] {
            let image = decode_image(&bytes)?;
            assert_eq!((image.width(), image.height()), (1280, 720));
        }
        Ok(())
    }
}
