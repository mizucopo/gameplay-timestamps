//! Finish a reread only once when an animated panel redraws on the same shot.
use super::scene::{background, same_shot};
use super::*;
use crate::media::VideoSource;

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

fn continuous(
    first: &Event,
    second: &Event,
    place: &str,
    day: &str,
    video: VideoSource<'_>,
    ocr_reader: crate::ocr::Reader<'_>,
) -> Result<bool> {
    if first.seen == second.seen && first.evidence_image == second.evidence_image {
        return Ok(true);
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
            let Ok(read) = read_card(&image, ocr_reader, true) else {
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
    video: VideoSource<'_>,
    ocr_reader: crate::ocr::Reader<'_>,
) -> Result<()> {
    let mut sorted: Vec<_> = events.drain(..).zip(changed.iter().copied()).collect();
    sorted.sort_by_key(|(e, _)| e.start);
    let mut keep: Vec<(Event, bool)> = Vec::with_capacity(sorted.len());
    for (event, fresh) in sorted {
        if let Some((previous, previous_fresh)) = keep.last_mut()
            && (fresh || *previous_fresh)
            && let Some((place, day)) = shared_card(previous, &event)
            && continuous(previous, &event, place, &day, video, ocr_reader)?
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
    use image::{Rgb, RgbImage};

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
        consolidate(
            &mut rows,
            &[true, false],
            VideoSource::from_path(std::path::Path::new("unused")),
            None,
        )?;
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
