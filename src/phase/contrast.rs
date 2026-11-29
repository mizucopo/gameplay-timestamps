//! Present contrast against a textured background as dark text for Tesseract.
use image::{DynamicImage, GenericImageView, GrayImage, Luma, imageops};

fn lettering(
    image: &DynamicImage,
    bounds: (u32, u32, u32, u32),
    horizontal: f32,
    vertical: f32,
) -> DynamicImage {
    let (w, h) = image.dimensions();
    let (x, y, width, height) = bounds;
    let mut crop = image.crop_imm(
        w * x / 100,
        h * y / 100,
        (w * width / 100).max(1),
        (h * height / 100).max(1),
    );
    let source_width = crop.width();
    if crop.width() > 840 || crop.height() > 480 {
        crop = crop.thumbnail(840, 480);
    }
    // The native green channel retains luminance detail even where a
    // saturated decoration crosses the lettering. Subtract the local backdrop.
    let green = GrayImage::from_fn(crop.width(), crop.height(), |x, y| {
        Luma([crop.get_pixel(x, y)[1]])
    });
    let sigma = (w as f32 * crop.width() as f32 / source_width as f32 / 210.).clamp(1., 8.);
    let background = imageops::fast_blur(&green, sigma);
    let light_background = green.as_raw().iter().map(|&v| u64::from(v)).sum::<u64>()
        > 128 * u64::from(green.width()) * u64::from(green.height());
    let mask = GrayImage::from_fn(green.width(), green.height(), |x, y| {
        let (pixel, local) = (green[(x, y)][0], background[(x, y)][0]);
        let difference = if light_background {
            local.saturating_sub(pixel)
        } else {
            pixel.saturating_sub(local)
        };
        let ink = difference > 25;
        Luma([if ink { 0 } else { 255 }])
    });
    DynamicImage::ImageLuma8(imageops::resize(
        &mask,
        ((mask.width() as f32 * horizontal) as u32).max(1),
        ((mask.height() as f32 * vertical) as u32).max(1),
        imageops::FilterType::Lanczos3,
    ))
}

pub(super) fn title(image: &DynamicImage) -> DynamicImage {
    lettering(image, (18, 28, 64, 44), 0.725, 0.5)
}

pub(super) fn state(image: &DynamicImage) -> DynamicImage {
    lettering(image, (39, 48, 22, 20), 1.35, 1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_letters_on_light_and_dark_cards_and_accepts_small_frames() {
        let mask = |ink: u8, backdrop: u8| {
            let image = GrayImage::from_fn(80, 45, |x, y| {
                Luma([if x == 40 && (10..32).contains(&y) {
                    ink
                } else {
                    backdrop
                }])
            });
            lettering(&DynamicImage::ImageLuma8(image), (0, 0, 100, 100), 1., 1.).to_luma8()
        };
        let dark_type = mask(10, 245);
        assert_eq!(dark_type[(40, 20)][0], 0);
        assert_eq!(dark_type[(16, 20)][0], 255);
        assert_eq!(dark_type, mask(245, 10));
        assert_eq!(state(&DynamicImage::new_rgb8(1, 1)).dimensions(), (1, 1));
    }
}
