use std::{collections::BTreeSet, ops::RangeInclusive, sync::LazyLock};

use anyhow::Result;
use image::{DynamicImage, GrayImage, Luma, imageops};
use regex::Regex;

use crate::{
    analyze::{Analyzer, Event, japanese, save},
    evidence::timed_lines,
    media::{Frame, VideoSource},
    notice::{recognize, supplemental_ocr},
    ocr, scenario,
    scene::Signal,
    speech::frames::sample,
    visit,
};

use super::{Fade, milestone};

fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn crop(image: &DynamicImage, [left, top, right, bottom]: [u32; 4]) -> DynamicImage {
    let (w, h) = (image.width(), image.height());
    let (x, y) = (left * w / 100, top * h / 100);
    image.crop_imm(
        x,
        y,
        (right * w / 100 - x).max(1),
        (bottom * h / 100 - y).max(1),
    )
}

fn stamped(second: u64, text: &str) -> String {
    text.lines()
        .map(|line| format!("{second} {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn ending_card(text: &str) -> Option<String> {
    static ENDING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^エンディング[#＃]([0-9０-９]+)「([^」]+)」$").unwrap());
    let text = compact(text);
    let card = ENDING.captures(&text)?;
    let number: String = card[1]
        .chars()
        .map(|c| match c {
            '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
            _ => c,
        })
        .collect();
    japanese(&card[2]).then(|| format!("エンディング#{number}「{}」", &card[2]))
}

fn endings(
    events: &[Event],
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
    warned: &mut bool,
) -> Result<Vec<Event>> {
    let seeds: BTreeSet<_> = events
        .iter()
        .filter(|event| {
            [event.heading.as_str(), &event.ocr]
                .iter()
                .any(|s| s.contains("エンディング"))
        })
        .map(|event| event.seen)
        .collect();
    let mut endings: Vec<Event> = Vec::new();
    for seed in seeds {
        if endings.iter().any(|ending| ending.seen.abs_diff(seed) <= 6) {
            continue;
        }
        let frames = sample(
            video,
            (seed.saturating_sub(9)..=seed.saturating_add(8)).collect(),
        )?;
        let mut first: Option<(&Frame, String, String)> = None;
        for frame in frames.values() {
            let image = image::load_from_memory(&frame.jpeg)?;
            let region = crop(&image, [18, 34, 82, 65]);
            let mut text = supplemental_ocr(recognize(&region, a.ocr_command), warned);
            let heading = ending_card(&text).or_else(|| {
                text = supplemental_ocr(ocr::read(&frame.jpeg, a.ocr_command), warned);
                ending_card(&text)
            });
            let Some(heading) = heading else {
                continue;
            };
            if let Some((start, prior, first_text)) = &first
                && *prior == heading
                && frame.second - start.second <= 3
                && start.jpeg != frame.jpeg
            {
                if !endings
                    .iter()
                    .any(|e| e.heading == heading && e.start.abs_diff(start.second) <= 8)
                {
                    endings.push(milestone(
                        a,
                        start,
                        frame,
                        heading,
                        format!(
                            "{}秒と{}秒のカードにエンディング番号と題名を表示。",
                            start.second, frame.second
                        ),
                        format!(
                            "{}\n{}",
                            stamped(start.second, first_text),
                            stamped(frame.second, &text)
                        ),
                    )?);
                }
                break;
            }
            first = Some((frame, heading, text));
        }
    }
    Ok(endings)
}

// The story captions have bright blue-edged letters over textured rooms.
// Remove the local luminance before a second OCR pass over the small lines.
fn caption_ink(region: &DynamicImage) -> DynamicImage {
    let blue = GrayImage::from_fn(region.width(), region.height(), |x, y| {
        Luma([image::GenericImageView::get_pixel(region, x, y)[2]])
    });
    let local = imageops::blur(&blue, 3.0);
    let mut ink = GrayImage::from_pixel(blue.width() + 28, blue.height() + 28, Luma([255]));
    for (x, y, px) in blue.enumerate_pixels() {
        if px[0].saturating_sub(local[(x, y)][0]) >= 23 {
            ink.put_pixel(x + 14, y + 14, Luma([0]));
        }
    }
    DynamicImage::ImageLuma8(ink)
}

fn caption(frame: &Frame) -> Result<DynamicImage> {
    let image = image::load_from_memory(&frame.jpeg)?;
    Ok(crop(&image, [18, 75, 82, 94]))
}

fn past_context(text: &str) -> bool {
    let text = compact(text);
    [
        "と言われたあと",
        "あの時",
        "あのとき",
        "あの日",
        "昼間",
        "昨日",
        "思い出す",
        "回想",
    ]
    .iter()
    .any(|cue| text.contains(cue))
}

fn memory_summary(text: &str) -> bool {
    let text = compact(text);
    (text.contains("情報") || text.contains("事情"))
        && ["得ることができた", "聞くことができた", "知ることができた"]
            .iter()
            .any(|cue| text.contains(cue))
}

fn resume_narration(text: &str) -> bool {
    let text = compact(text);
    (text.contains("と言ってくれた") || text.contains("と話してくれた"))
        && ["もう", "必要", "わたし", "私"]
            .iter()
            .any(|cue| text.contains(cue))
}

type Reading<'a> = (&'a Frame, String);

struct SceneWindow {
    cut: Fade,
    prior: Fade,
    until: u64,
}

impl SceneWindow {
    fn after(&self, seconds: u64) -> RangeInclusive<u64> {
        self.cut.field..=self.cut.field.saturating_add(seconds).min(self.until - 1)
    }
}

fn scene_windows(fades: &[Fade], chapter: u64, end: u64) -> impl Iterator<Item = SceneWindow> + '_ {
    fades.iter().enumerate().filter_map(move |(i, &cut)| {
        if cut.start <= chapter.saturating_add(12) || cut.field >= end {
            return None;
        }
        let prior = i.checked_sub(1).map_or(
            Fade {
                start: chapter,
                field: chapter,
            },
            |j| {
                let previous = fades[j];
                Fade {
                    start: previous.start.max(chapter),
                    field: previous.field.max(chapter),
                }
            },
        );
        let until = fades.get(i + 1).map_or(end, |next| next.start.min(end));
        Some(SceneWindow { cut, prior, until })
    })
}

fn narration<'a>(
    frames: impl Iterator<Item = &'a Frame>,
    a: &Analyzer<'_>,
    warned: &mut bool,
    predicate: impl Fn(&str) -> bool,
    use_ink: bool,
) -> Result<Option<Reading<'a>>> {
    for frame in frames {
        let region = caption(frame)?;
        let text = supplemental_ocr(recognize(&region, a.ocr_command), warned);
        if predicate(&text) {
            return Ok(Some((frame, text)));
        }
        if use_ink {
            let text = supplemental_ocr(recognize(&caption_ink(&region), a.ocr_command), warned);
            if predicate(&text) {
                return Ok(Some((frame, text)));
            }
        }
    }
    Ok(None)
}

fn memory_entry(
    window: &SceneWindow,
    actor: &str,
    chapter: &Event,
    events: &[Event],
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
    warned: &mut bool,
) -> Result<Option<Event>> {
    let cut = window.cut;
    let after = window.after(8);
    let play = events.iter().find(|e| {
        after.contains(&e.seen)
            && !visit::confirmed(e)
            && !scenario::confirmed(e)
            && timed_lines(e.seen, &e.ocr)
                .any(|(t, line)| t == e.seen && line.contains("AUTO") && japanese(line))
    });
    let Some(play) = play else { return Ok(None) };
    let first = cut.start.saturating_sub(12).max(window.prior.field);
    let frames = sample(video, (first..=play.seen).collect())?;
    let Some((summary, words)) = narration(
        frames
            .range(cut.start.saturating_sub(5)..cut.start)
            .rev()
            .map(|(_, f)| f),
        a,
        warned,
        memory_summary,
        false,
    )?
    else {
        return Ok(None);
    };
    let Some((past, context)) = narration(
        frames.range(..summary.second).rev().map(|(_, f)| f),
        a,
        warned,
        past_context,
        true,
    )?
    else {
        return Ok(None);
    };
    let (Some(start), Some(scene)) = (frames.get(&cut.start), frames.get(&play.seen)) else {
        return Ok(None);
    };
    let present = Signal::measure(summary, None)?;
    if Signal::measure(scene, Some(&present))?.change < 18 {
        return Ok(None);
    }
    let actor_image = chapter
        .start_image
        .as_deref()
        .unwrap_or(&chapter.evidence_image);
    Ok(Some(milestone(
        a,
        start,
        scene,
        format!("{actor}の回想に入る"),
        format!(
            "{}秒の過去の話（{}）と{}秒の述懐（{}）から暗転し、{}秒に当時の会話。視点人物はシナリオカード（{actor_image}）。",
            past.second,
            save(a.dir, past)?,
            summary.second,
            save(a.dir, summary)?,
            scene.second
        ),
        format!(
            "{}\n{}\n{}",
            stamped(past.second, &context),
            stamped(summary.second, &words),
            play.ocr
        ),
    )?))
}

fn memory_exit(
    window: &SceneWindow,
    actor: &str,
    entered: &Event,
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
    warned: &mut bool,
) -> Result<Option<Event>> {
    let cut = window.cut;
    // The notice can stay visible around a reference page. Keep its reading
    // on the preceding fade, without using observations from an earlier cut.
    let first = cut.start.saturating_sub(5).max(window.prior.start);
    let frames = sample(video, (first..=*window.after(10).end()).collect())?;
    let Some((scene, words)) = narration(
        frames.range(cut.field..).map(|(_, f)| f),
        a,
        warned,
        resume_narration,
        false,
    )?
    else {
        return Ok(None);
    };
    for prior in frames.range(..cut.start).rev().map(|(_, f)| f) {
        let text = supplemental_ocr(ocr::read(&prior.jpeg, a.ocr_command), warned);
        if !compact(&text).contains("更新ページを開く") {
            continue;
        }
        let Some(start) = frames.get(&cut.start) else {
            return Ok(None);
        };
        return Ok(Some(milestone(
            a,
            start,
            scene,
            format!("{actor}の回想が終わる"),
            format!(
                "{}秒の回想開始（{}）から、{}秒の資料更新（{}）と暗転を経て{}秒の述懐に戻る。",
                entered.start,
                entered
                    .start_image
                    .as_deref()
                    .unwrap_or(&entered.evidence_image),
                prior.second,
                save(a.dir, prior)?,
                scene.second
            ),
            format!(
                "{}\n{}",
                stamped(prior.second, &text),
                stamped(scene.second, &words)
            ),
        )?));
    }
    Ok(None)
}

pub(super) fn detect(
    fades: &[Fade],
    events: &[Event],
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
) -> Result<Vec<Event>> {
    let mut warned = false;
    let mut found = endings(events, a, video, &mut warned)?;
    let mut chapters = events.iter().filter(|e| scenario::confirmed(e)).peekable();
    while let Some(chapter) = chapters.next() {
        let Some(actor) = chapter
            .heading
            .split_once('「')
            .and_then(|(lead, _)| lead.split_whitespace().last())
            .filter(|actor| visit::actor_name(actor))
        else {
            continue;
        };
        let end = chapters.peek().map_or(u64::MAX, |e| e.start);
        let mut entered = None;
        for window in scene_windows(fades, chapter.seen, end) {
            if let Some(memory) = &entered {
                if let Some(exit) = memory_exit(&window, actor, memory, a, video, &mut warned)? {
                    found.push(entered.take().unwrap());
                    found.push(exit);
                }
            } else {
                entered = memory_entry(&window, actor, chapter, events, a, video, &mut warned)?;
            }
        }
        found.extend(entered);
    }
    Ok(found)
}

pub(super) fn archive_related(witness: &Event, old: &Event) -> bool {
    if old.screen_label.is_some() || !witness.heading.starts_with("エンディング#") {
        return false;
    }
    let Some((_, title)) = witness.heading.split_once('「') else {
        return false;
    };
    let title = title.trim_end_matches('」');
    let duplicate = old.seen.abs_diff(witness.seen) <= 8
        && old.heading.contains("エンディング")
        && old.heading.contains(title);
    let chart_guide = (witness.seen..=witness.seen.saturating_add(180)).contains(&old.seen)
        && old.heading.contains("ストーリーチャート")
        && old.basis.contains("案内人");
    duplicate || chart_guide
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(at: u64, title: &str, basis: &str, label: Option<&str>) -> Event {
        Event {
            start: at,
            seen: at,
            heading: title.into(),
            basis: basis.into(),
            start_image: None,
            evidence_image: format!("frames/{at:08}.jpg"),
            screen_label: label.map(str::to_owned),
            ocr: String::new(),
        }
    }

    #[test]
    fn a_numbered_ending_needs_both_the_heading_and_quoted_title() {
        assert_eq!(
            ending_card("エンディング ＃ １２\n「霧の港」").as_deref(),
            Some("エンディング#12「霧の港」")
        );
        assert_eq!(ending_card("「霧の港」"), None);
        assert_eq!(ending_card("次はエンディング #12 「霧の港」"), None);
        assert_eq!(ending_card("エンディング #12"), None);
    }

    #[test]
    fn recall_proof_cannot_cross_the_next_cut_or_scenario() {
        let cuts = [
            Fade {
                start: 100,
                field: 101,
            },
            Fade {
                start: 104,
                field: 105,
            },
            Fade {
                start: 150,
                field: 151,
            },
        ];
        let windows: Vec<_> = scene_windows(&cuts, 80, 108).collect();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].after(8), 101..=103);
        assert!(!windows[0].after(10).contains(&106));
        assert_eq!(windows[1].prior.field, 101);
        assert_eq!(windows[1].after(10), 105..=107);
    }

    #[test]
    fn an_ending_supersedes_its_preview_and_chart_explanation_only() {
        let ending = row(
            150,
            "エンディング#1「霧の港」",
            "",
            Some("エンディング#1「霧の港」"),
        );
        assert!(archive_related(
            &ending,
            &row(153, "「霧の港」のエンディング開始", "", None)
        ));
        assert!(archive_related(
            &ending,
            &row(230, "ストーリーチャートの進展", "案内人の説明。", None)
        ));
        assert!(!archive_related(
            &ending,
            &row(100, "「霧の港」開始", "", Some("霧の港"))
        ));
        assert!(!archive_related(
            &ending,
            &row(
                240,
                "ストーリーチャートの分岐を開始",
                "本編が始まる。",
                None
            )
        ));
        assert!(!archive_related(
            &ending,
            &row(440, "ストーリーチャートを説明", "案内人の説明。", None)
        ));
    }
}
