//! Group consecutive source pictures by the background and the presence of title panels.
use super::*;
use image::{GenericImageView, RgbImage};

pub(super) fn background(image: &DynamicImage) -> RgbImage {
    image
        .crop_imm(
            0,
            image.height() / 4,
            image.width(),
            (image.height() / 2).max(1),
        )
        .thumbnail_exact(32, 16)
        .into_rgb8()
}

fn strips(image: &DynamicImage) -> bool {
    // The lettering and width of both panels animate. Look for the visible
    // strips even when they are partly drawn, and compare the scene between them.
    [85, 140, 846, 911].into_iter().all(|y| {
        (230..=650)
            .step_by(20)
            .filter(|x| {
                let p = image.get_pixel(image.width() * x / 1000, image.height() * y / 1000);
                p.0[..3].iter().all(|c| *c >= 205)
            })
            .count()
            >= 6
    })
}

fn similar(first: &RgbImage, current: &RgbImage) -> bool {
    let error: u32 = first
        .as_raw()
        .iter()
        .zip(current.as_raw())
        .map(|(a, b)| u32::from(a.abs_diff(*b)))
        .sum();
    error <= 18 * first.as_raw().len() as u32
}

pub(super) fn same_shot(first: &RgbImage, image: &DynamicImage) -> bool {
    strips(image) && similar(first, &background(image))
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct View {
    pub start: u64,
    pub panel: bool,
}

#[derive(Default)]
pub(super) struct Shots {
    current: Option<(View, u64, RgbImage)>,
}

impl Shots {
    pub fn observe(&mut self, second: u64, image: &DynamicImage) -> (View, u8) {
        let panel = strips(image) || light_panels(image);
        let picture = background(image);
        let brightness = (picture.as_raw().iter().map(|c| u32::from(*c)).sum::<u32>()
            / picture.as_raw().len() as u32) as u8;
        if let Some((view, last, anchor)) = self.current.as_mut()
            && last.checked_add(1) == Some(second)
            && view.panel == panel
            && similar(anchor, &picture)
        {
            *last = second;
            return (*view, brightness);
        }
        let view = View {
            start: second,
            panel,
        };
        self.current = Some((view, second, picture));
        (view, brightness)
    }
}
