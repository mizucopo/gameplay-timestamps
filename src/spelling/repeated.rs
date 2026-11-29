//! Finish a reread only once when an animated panel redraws on the same shot.
use super::*;
use image::{GenericImageView, RgbImage};

fn matches_heading(e: &Event, place: &str, day: &str) -> bool {
    e.heading == format!("{place}（{day}）")
        || map::movement_destination(&e.heading)
            .is_some_and(|s| compact(s.rsplit_once('が').map_or(s, |(_, p)| p)) == compact(place))
}

fn shared_card<'a>(first: &'a Event, second: &'a Event) -> Option<(&'a str, String)> {
    if first.seen.abs_diff(second.seen) > 8 {
        return None;
    }
    let place = first
        .screen_label
        .as_deref()
        .or(second.screen_label.as_deref())?;
    if second.screen_label.as_ref().is_some_and(|s| s != place) {
        return None;
    }
    let days: BTreeSet<_> = [first, second]
        .into_iter()
        .flat_map(|e| {
            timed_lines(e.seen, &e.ocr)
                .filter_map(|(t, line)| (t == e.seen).then(|| date(line)).flatten())
        })
        .collect();
    let mut days = days.into_iter();
    let day = days.next()?;
    (days.next().is_none()
        && matches_heading(first, place, &day)
        && matches_heading(second, place, &day))
    .then_some((place, day))
}

fn background(image: &DynamicImage) -> RgbImage {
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

fn same_shot(first: &RgbImage, image: &DynamicImage) -> bool {
    // The lettering and width of both panels animate. Look for the visible
    // strips even when they are partly drawn, and compare the scene between them.
    let strips = [85, 140, 846, 911].into_iter().all(|y| {
        (230..=650)
            .step_by(20)
            .filter(|x| {
                let p = image.get_pixel(image.width() * x / 1000, image.height() * y / 1000);
                p.0[..3].iter().all(|c| *c >= 205)
            })
            .count()
            >= 6
    });
    if !strips {
        return false;
    }
    let current = background(image);
    let error: u32 = first
        .as_raw()
        .iter()
        .zip(current.as_raw())
        .map(|(a, b)| u32::from(a.abs_diff(*b)))
        .sum();
    error <= 18 * first.as_raw().len() as u32
}

fn continuous(
    first: &Event,
    second: &Event,
    place: &str,
    day: &str,
    video: &Path,
    command: Option<&Path>,
) -> Result<bool> {
    if first.seen == second.seen {
        return Ok(first.evidence_image == second.evidence_image);
    }
    let begin = first.seen.min(second.seen);
    let end = first.seen.max(second.seen);
    let frames = speech::frames::sample(video, (begin..=end).collect())?;
    if frames.len() != (end - begin + 1) as usize {
        return Ok(false);
    }
    let mut anchor = None;
    for (&t, frame) in &frames {
        let image = image::load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg)?;
        if !same_shot(anchor.get_or_insert_with(|| background(&image)), &image) {
            return Ok(false);
        }
        if light_panels(&image) {
            let Ok(read) = read_card(&image, command, true) else {
                return Ok(false);
            };
            if read.dates.iter().any(|s| s != day)
                || read
                    .places
                    .iter()
                    .any(|s| !compact(place).starts_with(&compact(s)))
            {
                return Ok(false);
            }
            // An existing arrival can lack the date/label OCR added by the
            // reread. Confirm its own picture before treating it as a duplicate.
            if [first, second]
                .into_iter()
                .any(|e| e.seen == t && e.screen_label.is_none())
                && (!read.dates.contains(day)
                    || !read.places.iter().any(|s| compact(s) == compact(place)))
            {
                return Ok(false);
            }
        } else if [first, second]
            .into_iter()
            .any(|e| e.seen == t && e.screen_label.is_none())
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn consolidate(
    events: &mut Vec<Event>,
    changed: &[bool],
    video: &Path,
    command: Option<&Path>,
) -> Result<()> {
    let mut sorted: Vec<_> = events.drain(..).zip(changed.iter().copied()).collect();
    sorted.sort_by_key(|(e, _)| e.start);
    let mut keep: Vec<(Event, bool)> = Vec::with_capacity(sorted.len());
    for (event, fresh) in sorted {
        if let Some((previous, previous_fresh)) = keep.last_mut()
            && (fresh || *previous_fresh)
            && let Some((place, day)) = shared_card(previous, &event)
            && continuous(previous, &event, place, &day, video, command)?
        {
            // A reread can move another action onto an existing, correct arrival.
            if *previous_fresh && !fresh {
                *previous = event;
                *previous_fresh = false;
            }
            continue;
        }
        keep.push((event, fresh));
    }
    events.extend(keep.into_iter().map(|(e, _)| e));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    fn place_event(second: u64, place: &str, day: &str) -> Event {
        Event {
            start: second,
            seen: second,
            heading: format!("{place}（{day}）"),
            basis: String::new(),
            start_image: None,
            evidence_image: format!("frames/{second:08}.jpg"),
            screen_label: Some(place.to_owned()),
            ocr: format!("{second} {place}\n{second} {day}"),
        }
    }

    #[test]
    fn distinct_days_places_and_other_events_are_retained() {
        let a = place_event(10, "東市場", "3月21日");
        assert!(shared_card(&a, &place_event(15, "東市場", "3月21日")).is_some());
        assert!(shared_card(&a, &place_event(15, "東市場", "3月22日")).is_none());
        assert!(shared_card(&a, &place_event(15, "西市場", "3月21日")).is_none());
        let mut b = place_event(15, "東市場", "3月21日");
        b.heading = "東市場で依頼を受ける".into();
        assert!(shared_card(&a, &b).is_none());
    }

    #[test]
    fn a_reread_landing_on_the_same_proof_preserves_the_existing_arrival() -> Result<()> {
        let mut reread = place_event(15, "東市場", "3月21日");
        reread.heading = "東市場に到着".into();
        let mut existing = place_event(15, "東市場", "3月21日");
        existing.heading = "主人公が東市場に到着".into();
        existing.screen_label = None;
        existing.basis = "到着時の看板を確認".into();
        let mut rows = vec![reread, existing];
        consolidate(&mut rows, &[true, false], Path::new("unused"), None)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].basis, "到着時の看板を確認");
        Ok(())
    }

    #[test]
    fn losing_the_title_panels_or_cutting_to_another_scene_breaks_continuity() {
        let picture = |sky| {
            DynamicImage::ImageRgb8(RgbImage::from_fn(240, 160, |_, y| {
                if !(32..128).contains(&y) {
                    Rgb([250; 3])
                } else {
                    Rgb(sky)
                }
            }))
        };
        let bg = background(&picture([60, 90, 140]));
        assert!(same_shot(&bg, &picture([62, 90, 140])));
        assert!(!same_shot(&bg, &picture([20, 160, 60])));
        assert!(!same_shot(
            &bg,
            &DynamicImage::ImageRgb8(RgbImage::from_pixel(240, 160, Rgb([60, 90, 140])))
        ));
    }
}
