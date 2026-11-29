//! Isolate saturated lettering on a photographic background. A line's ink can
//! use different font sizes for different characters on the same title card.
use std::ops::Range;

use image::{DynamicImage, GenericImageView, GrayImage, Luma, Pixel, RgbImage, imageops};

// The normal phase sheet emphasizes luminance. A saturated chapter heading
// on a photograph can disappear completely on that sheet. Nominate the
// original frame when two separated lines have letter-sized gaps.
pub(super) fn color_clue(image: &DynamicImage) -> bool {
    let (width, height) = image.dimensions();
    let (w, h) = (width.min(192), height.min(108));
    if w < 16 || h < 12 {
        return false;
    }
    let small = RgbImage::from_fn(w, h, |x, y| {
        image.get_pixel(x * width / w, y * height / h).to_rgb()
    });
    let Some(ink) = Ink::extract(&DynamicImage::ImageRgb8(small)) else {
        return false;
    };
    ink.lines.len() == 2
        && ink.lines.iter().all(|line| {
            let letters = ink.spans(line);
            let (Some(first), Some(last)) = (letters.first(), letters.last()) else {
                return false;
            };
            (4..=36).contains(&letters.len())
                && first.start > 0
                && last.end < w
                && last.end - first.start >= (w / 5).max(2 * (line.end - line.start))
        })
}

fn excess(rgb: &[u8; 3], channel: usize) -> u8 {
    rgb[channel].saturating_sub(rgb[(channel + 1) % 3].max(rgb[(channel + 2) % 3]))
}

fn ranges(n: u32, occupied: impl Fn(u32) -> bool) -> Vec<Range<u32>> {
    let mut spans = Vec::new();
    let mut start = None;
    for pos in 0..=n {
        if pos < n && occupied(pos) {
            start.get_or_insert(pos);
        } else if let Some(first) = start.take() {
            spans.push(first..pos);
        }
    }
    spans
}

pub(super) struct Ink {
    mask: GrayImage,
    lines: Vec<Range<u32>>,
}

impl Ink {
    pub(super) fn extract(image: &DynamicImage) -> Option<Self> {
        let rgb = image.to_rgb8();
        // Select the dominant ink colour, including blue and green titles.
        let mut histograms = [[0_u32; 256]; 3];
        for pixel in rgb.pixels().step_by(31) {
            for (i, histogram) in histograms.iter_mut().enumerate() {
                histogram[usize::from(excess(&pixel.0, i))] += 1;
            }
        }
        // Estimate the colour of the brightest 2% of ink. This also admits
        // the same lettering during a fade without making JPEG noise into type.
        let near_peak = |histogram: &[u32; 256]| {
            let limit = histogram.iter().sum::<u32>().div_ceil(50);
            let mut count = 0;
            (0..=255_u8)
                .rev()
                .find(|&v| {
                    count += histogram[usize::from(v)];
                    count >= limit
                })
                .unwrap_or(0)
        };
        let (channel, strength) = histograms
            .iter()
            .map(near_peak)
            .enumerate()
            .max_by_key(|(_, v)| *v)?;
        if strength < 42 {
            return None;
        }
        let threshold = (u16::from(strength) * 2 / 3).max(36) as u8;
        let mask = GrayImage::from_fn(rgb.width(), rgb.height(), |x, y| {
            Luma([if excess(&rgb[(x, y)].0, channel) > threshold {
                0
            } else {
                255
            }])
        });
        let lines: Vec<_> = ranges(mask.height(), |y| {
            mask.as_raw()
                .chunks_exact(mask.width() as usize)
                .nth(y as usize)
                .is_some_and(|row| row.contains(&0))
        })
        .into_iter()
        .filter(|r| r.end - r.start >= (mask.height() / 35).max(2))
        .collect();
        (matches!(lines.len(), 1 | 2) && lines.iter().all(|r| r.end - r.start < mask.height() / 2))
            .then_some(Self { mask, lines })
    }

    pub(super) fn rows(&self) -> usize {
        self.lines.len()
    }

    fn spans(&self, band: &Range<u32>) -> Vec<Range<u32>> {
        ranges(self.mask.width(), |x| {
            band.clone().any(|y| self.mask[(x, y)][0] == 0)
        })
    }

    // OCR expects characters on one baseline. Fit each separated ink span
    // into a line of type while preserving its order and relative width.
    pub(super) fn line(&self, index: usize) -> Option<DynamicImage> {
        const HEIGHT: u32 = 26;
        const SPACE: u32 = 5;
        let band = self.lines.get(index)?;
        let spans = self.spans(band);
        let mut letters = Vec::new();
        for span in spans {
            let mut ink = band
                .clone()
                .filter(|&y| span.clone().any(|x| self.mask[(x, y)][0] == 0));
            let top = ink.next()?;
            let bottom = ink.next_back().unwrap_or(top) + 1;
            let (width, height) = (span.end - span.start, bottom - top);
            if width < 2 || height < 3 {
                continue;
            }
            let glyph = imageops::crop_imm(&self.mask, span.start, top, width, height).to_image();
            let output_width = (1.5 * width as f32 / height as f32 * HEIGHT as f32)
                .round()
                .clamp(1., 1.1 * HEIGHT as f32) as u32;
            letters.push(imageops::resize(
                &glyph,
                output_width,
                HEIGHT,
                imageops::FilterType::Lanczos3,
            ));
        }
        if !(2..=48).contains(&letters.len()) {
            return None;
        }
        let width = letters.iter().map(|g| g.width() + SPACE).sum::<u32>() + 20 - SPACE;
        let mut output = GrayImage::from_pixel(width, HEIGHT + 20, Luma([255]));
        let mut left = 10;
        for glyph in letters {
            imageops::replace(&mut output, &glyph, left, 10);
            left += i64::from(glyph.width() + SPACE);
        }
        Some(DynamicImage::ImageLuma8(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn two_spaced_lines_of_coloured_type_nominate_the_source_picture() {
        let mut image = RgbImage::from_pixel(240, 136, Rgb([24, 22, 27]));
        let draw = |image: &mut RgbImage, x: u32, y: u32, count: u32, w: u32, h: u32| {
            for i in 0..count {
                for dx in 0..w {
                    for dy in 0..h {
                        image.put_pixel(x + (w + 5) * i + dx, y + dy, Rgb([36, 44, 220]));
                    }
                }
            }
        };
        draw(&mut image, 15, 21, 8, 6, 12);
        assert!(!color_clue(&DynamicImage::ImageRgb8(image.clone())));
        draw(&mut image, 25, 55, 7, 16, 27);
        assert!(color_clue(&DynamicImage::ImageRgb8(image)));
        let solid = DynamicImage::ImageRgb8(RgbImage::from_pixel(32, 18, Rgb([230, 20, 30])));
        assert!(!color_clue(&solid));
    }
}
