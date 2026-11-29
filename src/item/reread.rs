//! Re-read a localized name on the existing local model after a visual
//! transfer is established. No candidate spellings are sent to the model.
use anyhow::Result;
use image::{DynamicImage, GrayImage, codecs::jpeg::JpegEncoder, imageops::FilterType};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::model::Model;

#[derive(Deserialize, JsonSchema)]
struct Name {
    #[schemars(length(max = 30))]
    name: String,
}

#[derive(Default)]
pub(super) struct Reader {
    previous: Option<(u64, String, GrayImage)>,
    attempts: u8,
    name: Option<String>,
    warned: bool,
}

impl Reader {
    pub(super) fn read(
        &mut self,
        t: u64,
        ocr: &str,
        mask: &GrayImage,
        picture: &DynamicImage,
        prompt: &str,
        model: &Model,
    ) -> Option<String> {
        self.lookup(t, ocr, mask, || {
            let mut jpeg = Vec::new();
            let zoom = picture.resize_exact(
                picture.width() * 2,
                picture.height() * 2,
                FilterType::Lanczos3,
            );
            JpegEncoder::new_with_quality(&mut jpeg, 94).encode_image(&zoom)?;
            let read: Name = model.infer(prompt, &jpeg)?;
            let name = read.name.trim();
            Ok(super::valid_name(name).then(|| name.to_owned()))
        })
    }

    fn lookup(
        &mut self,
        t: u64,
        ocr: &str,
        mask: &GrayImage,
        fetch: impl FnOnce() -> Result<Option<String>>,
    ) -> Option<String> {
        // One dakuten can be the only difference between two successive items.
        // Reuse answers only while every native text-mask pixel is unchanged.
        if let Some((last, word, previous)) = self.previous.as_mut()
            && last.checked_add(1) == Some(t)
            && word == ocr
            && previous == mask
        {
            *last = t;
        } else {
            self.previous = Some((t, ocr.to_owned(), mask.clone()));
            self.attempts = 0;
            self.name = None;
        }
        if self.attempts < 2 {
            let name = match fetch() {
                Ok(name) => name,
                Err(err) => {
                    if !self.warned {
                        eprintln!("{t}秒の取得品名を再読できません ({err})");
                        self.warned = true;
                    }
                    self.attempts = 2;
                    self.name = None;
                    return None;
                }
            };
            self.name = if self.attempts == 0 || name == self.name {
                name
            } else {
                None
            };
            self.attempts += 1;
        }
        self.name.clone()
    }
}

pub(super) fn one_glyph(a: &str, b: &str) -> bool {
    a.chars().count() == b.chars().count()
        && a.chars().zip(b.chars()).filter(|(x, y)| x != y).count() == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    #[test]
    fn identical_ocr_cannot_carry_the_old_spelling_across_a_tiny_dakuten() {
        let base = GrayImage::from_pixel(652, 57, Luma([255]));
        let mut voiced = base.clone();
        for (x, y) in [(20, 11), (21, 12), (24, 10), (25, 11)] {
            voiced.put_pixel(x, y, Luma([0]));
        }
        let mut reader = Reader::default();
        let mut calls = 0;
        let mut read = |t, mask, model_name: &str| {
            reader.lookup(t, "きんのカギ", mask, || {
                calls += 1;
                Ok(Some(model_name.to_owned()))
            })
        };
        for t in 0..5 {
            assert_eq!(read(t, &base, "きんのカギ").as_deref(), Some("きんのカギ"));
        }
        for t in 5..10 {
            assert_eq!(
                read(t, &voiced, "ぎんのカギ").as_deref(),
                Some("ぎんのカギ")
            );
        }
        assert_eq!(calls, 4);
    }

    #[test]
    fn a_failed_or_conflicting_reread_cannot_confirm_a_held_display() {
        let mask = GrayImage::from_pixel(32, 8, Luma([255]));
        let mut reader = Reader::default();
        assert_eq!(
            reader.lookup(1, "パネ", &mask, || anyhow::bail!("offline")),
            None
        );
        assert_eq!(
            reader.lookup(2, "パネ", &mask, || panic!("held display")),
            None
        );
        assert!(
            reader
                .lookup(10, "パネ", &mask, || Ok(Some("バネ".into())))
                .is_some()
        );
        assert_eq!(
            reader.lookup(11, "パネ", &mask, || Ok(Some("パネ".into()))),
            None
        );
        assert_eq!(
            reader.lookup(12, "パネ", &mask, || panic!("held display")),
            None
        );
    }
}
