//! Identify a phase announcement from the title and state on the same source picture.
mod contrast;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use image::{DynamicImage, ImageFormat};

use crate::{
    analyze::{Analyzer, Event, save},
    evidence::timed_lines,
    media::{Frame, VideoSource},
    notice::{read_group, recognize},
    ocr,
    speech::frames::sample,
};

fn compact(text: &str) -> String {
    text.split_whitespace().collect()
}

fn inscription(line: &str) -> Option<(&str, &'static str)> {
    let noun = line
        .strip_suffix("開始")
        .or_else(|| line.strip_suffix("確定"))
        .unwrap_or(line);
    let state = if noun == "投票結果" {
        "確定"
    } else {
        let name = noun.strip_suffix("フェーズ")?;
        if !(1..=18).contains(&name.chars().count()) || !name.chars().all(|c| c.is_alphanumeric()) {
            return None;
        }
        "開始"
    };
    (line == noun || line.strip_prefix(noun) == Some(state)).then_some((noun, state))
}

fn clue(text: &str) -> bool {
    let text = compact(text);
    text.contains("フェーズ") || text.contains("投票結果")
}

fn operation(text: &str) -> bool {
    text.lines().any(|line| {
        let line = compact(line);
        // Buttons can share an OCR line or carry a cursor and separators.
        // Match the whole label so the same words in dialogue remain usable.
        let label: String = line.chars().filter(|c| c.is_alphanumeric()).collect();
        line.contains(['？', '?'])
            || line.ends_with("ますか")
            || line.contains("してください")
            || matches!(
                label.as_str(),
                "はい"
                    | "いいえ"
                    | "はいいいえ"
                    | "いいえはい"
                    | "キャンセル"
                    | "発表"
                    | "開票"
                    | "開票開始"
                    | "集計中"
                    | "終了"
            )
    })
}

struct Reading {
    noun: String,
    state: &'static str,
    complete: bool,
}

impl Reading {
    fn label(&self) -> String {
        format!("{}{}", self.noun, self.state)
    }

    fn evidence(&self, second: u64) -> String {
        format!("{second} {}\n{second} {}", self.noun, self.state)
    }

    fn describes(&self, heading: &str) -> bool {
        let Some(rest) = heading.strip_prefix(&self.noun) else {
            return false;
        };
        rest.strip_prefix(['の', 'が', 'を'])
            .unwrap_or(rest)
            .strip_prefix(self.state)
            .is_some_and(|suffix| matches!(suffix, "" | "する" | "した" | "される" | "された"))
    }
}

fn reading(text: &str) -> Option<Reading> {
    if operation(text) {
        return None;
    }
    let lines: Vec<_> = text
        .lines()
        .map(compact)
        .filter(|s| !s.is_empty())
        .collect();
    let mut titles = lines.iter().enumerate().filter_map(|(i, line)| {
        let (noun, state) = inscription(line)?;
        let complete = line != noun || lines.get(i + 1).is_some_and(|next| next == state);
        Some((noun, state, complete))
    });
    let (noun, state, mut complete) = titles.next()?;
    for (other, _, paired) in titles {
        if other != noun {
            return None;
        }
        complete |= paired;
    }
    Some(Reading {
        noun: noun.to_owned(),
        state,
        complete,
    })
}

/// Publication requires the complete card in the proof second itself. A
/// nearby OCR line describing the next phase cannot supply the missing state.
pub(crate) fn confirmed_label(event: &Event) -> Option<&str> {
    let label = event.screen_label.as_deref()?;
    // The OCR records the phase's own label. Its chapter number can come
    // from a separately verified load or title card earlier in the recording.
    if event.heading != label
        && !crate::chapter_opening::chapter_heading(&event.heading)
            .is_some_and(|(_, rest)| rest.strip_prefix(' ') == Some(label))
    {
        return None;
    }
    let text = timed_lines(event.seen, &event.ocr)
        .filter_map(|(second, line)| (second == event.seen).then_some(line))
        .collect::<Vec<_>>()
        .join("\n");
    let display = reading(&text)?;
    (display.complete && display.label() == label).then_some(label)
}

fn center(image: &DynamicImage, ocr_reader: crate::ocr::Reader<'_>) -> DynamicImage {
    if ocr_reader.is_none() {
        return contrast::title(image);
    }
    let (w, h) = (image.width(), image.height());
    image
        .crop_imm(w / 8, h / 4, (w * 3 / 4).max(1), (h / 2).max(1))
        .thumbnail(400, 224)
}

#[derive(Default)]
pub(crate) struct Candidates {
    group: Vec<(u64, DynamicImage)>,
    seconds: BTreeSet<u64>,
    pub(crate) chapters: BTreeSet<u64>,
    failed: bool,
}

impl Candidates {
    // Reuse the decoder already visiting every sampled second for HUD notices.
    // A title visible for only one second can be the only clue in this sheet.
    pub(crate) fn observe(
        &mut self,
        second: u64,
        image: &DynamicImage,
        ocr_reader: crate::ocr::Reader<'_>,
    ) {
        if self.failed {
            return;
        }
        if crate::chapter_opening::color_clue(image) {
            self.chapters.insert(second);
        }
        self.group.push((second, center(image, ocr_reader)));
        if self.group.len() == 12 {
            self.flush(ocr_reader);
        }
    }

    pub(crate) fn flush(&mut self, ocr_reader: crate::ocr::Reader<'_>) {
        // Either line can survive OCR on a contact sheet. The source reread
        // below must establish both, including when this was a tally or menu.
        let hint = |text: &str| {
            clue(text)
                || text
                    .lines()
                    .any(|line| matches!(compact(line).as_str(), "開始" | "確定"))
        };
        match read_group(&self.group, 3, ocr_reader) {
            Ok(text) => {
                let seconds = self.group.iter().map(|(second, _)| *second);
                if hint(&text) {
                    self.seconds.extend(seconds.clone());
                }
                if crate::chapter_opening::clue(&text) {
                    self.chapters.extend(seconds);
                }
            }
            Err(error) => {
                self.failed = true;
                eprintln!("フェーズ表示の追加走査を続けられません ({error})");
            }
        }
        self.group.clear();
    }
}

fn read(frame: &Frame, ocr_reader: crate::ocr::Reader<'_>) -> Result<Option<Reading>> {
    let image = image::load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg)?;
    let Some(mut card) = reading(&recognize(&center(&image, ocr_reader), ocr_reader)?) else {
        return Ok(None);
    };
    // Choices and questions may be outside the centered title. The full
    // picture can also recover a status which the reduced crop did not read.
    let full = ocr::read(&frame.jpeg, ocr_reader)?;
    if operation(&full) {
        return Ok(None);
    }
    if !card.complete {
        card.complete = reading(&full).is_some_and(|r| r.noun == card.noun && r.complete);
    }
    if !card.complete {
        // Large, widely spaced state characters sometimes need their own line.
        let lower = if ocr_reader.is_none() {
            contrast::state(&image)
        } else {
            let (w, h) = (image.width(), image.height());
            image
                .crop_imm(w / 4, h / 2, (w / 2).max(1), (h / 6).max(1))
                .thumbnail(370, 150)
        };
        let line = recognize(&lower, ocr_reader)?;
        if operation(&line) {
            return Ok(None);
        }
        let status = |text: &str| compact(text).trim_matches(['_', '―', '─', '|']) == card.state;
        card.complete = line.lines().any(status) || status(&line);
    }
    Ok(Some(card))
}

pub(crate) fn supplement(
    events: &mut Vec<Event>,
    analyzer: &Analyzer<'_>,
    video: VideoSource<'_>,
    step: u32,
    candidates: Candidates,
) -> Result<bool> {
    if !analyzer.use_ocr {
        return Ok(false);
    }
    let complete = !candidates.failed;
    let mut seeds = candidates.seconds;
    for event in &*events {
        seeds.extend(
            timed_lines(event.seen, &event.ocr).filter_map(|(t, line)| clue(line).then_some(t)),
        );
    }
    // A coarse scan may have sampled a held card several times. Inspect the
    // intervening seconds of a nominated stretch to distinguish a hold from
    // a second opening separated by a different screen.
    let mut seconds = Vec::<u64>::new();
    for t in seeds {
        let first = match seconds.last() {
            Some(&last) if t.saturating_sub(last) <= u64::from(step) => last + 1,
            _ => t.saturating_sub(1),
        };
        seconds.extend(first..=t.saturating_add(1));
    }
    let mut readings = Vec::new();
    for chunk in seconds.chunks(48) {
        for (t, frame) in sample(video, chunk.to_vec())? {
            match read(&frame, analyzer.ocr_reader) {
                Ok(Some(r)) => readings.push((t, r)),
                Ok(None) => (),
                Err(error) => {
                    eprintln!("フェーズ表示を再読できません ({error})");
                    return Ok(false);
                }
            }
        }
    }
    for run in readings.chunk_by(|(a, x), (b, y)| *b == a + 1 && x.noun == y.noun) {
        // The title can fade in before the state. The first complete reading
        // is the seek target; an adjacent complete picture corroborates it.
        let mut proofs = run.iter().filter(|(_, r)| r.complete);
        let Some(open) = proofs.next() else {
            continue;
        };
        let (first, title) = open;
        let (seen, proof) = proofs
            .next()
            .filter(|(t, _)| *t == first + 1)
            .unwrap_or(open);
        let frames = sample(video, vec![*first, *seen])?;
        let start_image = save(
            analyzer.dir,
            frames
                .get(first)
                .context("フェーズの開始画像がありません")?,
        )?;
        let evidence_image = save(
            analyzer.dir,
            frames.get(seen).context("フェーズの根拠画像がありません")?,
        )?;
        let label = title.label();
        let mut evidence = title.evidence(*first);
        if seen != first {
            evidence.push('\n');
            evidence.push_str(&proof.evidence(*seen));
        }
        let displayed = run[0].0..=run.last().unwrap().0;
        events.retain(|e| !(displayed.contains(&e.seen) && title.describes(&e.heading)));
        events.push(Event {
            start: *first,
            seen: *seen,
            heading: label.clone(),
            basis: format!(
                "{seen}秒の画面中央に「{}」「{}」を表示",
                title.noun, title.state
            ),
            start_image: Some(start_image),
            evidence_image,
            screen_label: Some(label),
            ocr: evidence,
        });
    }
    events.sort_by_key(|e| e.start);
    Ok(complete)
}
