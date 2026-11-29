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

fn same_glyphs(a: &GrayImage, b: &GrayImage) -> bool {
    // Small compression changes are expected. Check each part of the name
    // separately so a different final glyph cannot hide in a long label.
    (0..8).all(|part| {
        let mut error = 0u32;
        for y in 0..24 {
            for x in part * 12..(part + 1) * 12 {
                error += u32::from(a.get_pixel(x, y)[0].abs_diff(b.get_pixel(x, y)[0]));
            }
        }
        error <= 12 * 24 * 9
    })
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
    ) -> Result<Option<String>> {
        let glyphs = image::imageops::resize(mask, 96, 24, FilterType::Triangle);
        let continuing = self.previous.as_ref().is_some_and(|(prev, word, im)| {
            *prev + 1 == t && word == ocr && same_glyphs(im, &glyphs)
        });
        self.previous = Some((t, ocr.to_owned(), glyphs));
        if !continuing {
            self.attempts = 0;
            self.name = None;
        }
        if self.attempts < 2 {
            let mut jpeg = Vec::new();
            let zoom = picture.resize_exact(
                picture.width() * 2,
                picture.height() * 2,
                FilterType::Lanczos3,
            );
            JpegEncoder::new_with_quality(&mut jpeg, 94).encode_image(&zoom)?;
            let read: Name = match model.infer(prompt, &jpeg) {
                Ok(read) => read,
                Err(err) => {
                    if !self.warned {
                        eprintln!("{t}秒の取得品名を再読できません ({err})");
                        self.warned = true;
                    }
                    self.attempts = 2;
                    self.name = None;
                    return Ok(None);
                }
            };
            let name = read.name.trim();
            let name = super::valid_name(name).then(|| name.to_owned());
            if self.attempts == 0 || name == self.name {
                self.name = name;
            } else {
                self.name = None;
            }
            self.attempts += 1;
        }
        Ok(self.name.clone())
    }
}

pub(super) fn one_glyph(a: &str, b: &str) -> bool {
    a.chars().count() == b.chars().count()
        && a.chars().zip(b.chars()).filter(|(x, y)| x != y).count() == 1
}
