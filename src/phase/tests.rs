use super::*;

fn event(t: u64, heading: &str) -> Event {
    Event {
        start: t,
        seen: t,
        heading: heading.into(),
        basis: String::new(),
        screen_label: None,
        ocr: String::new(),
        start_image: None,
        evidence_image: String::new(),
    }
}

#[test]
fn distinguishes_the_card_from_choices_tallies_and_a_name_in_other_evidence() {
    for text in [
        "調査フェーズを終了し、全体議論フェーズへ進みますか？",
        "投票フェーズ\n開始\nはい\nいいえ",
        "調査フェーズ\n開始\nはい　いいえ",
        "調査フェーズ\n開始\n▶ はい ／ いいえ",
        "投票フェーズ\n開始\n- 投票する\n- キャンセル",
        "この人物に投票しますか？\n投票結果\n確定",
        "投票結果\n発表",
        "投票結果\n開票開始",
        "得票数\n3票",
        "投票フェーズ\n調査フェーズ\n開始",
    ] {
        assert!(!reading(text).is_some_and(|r| r.complete), "{text}");
    }
    assert!(reading("調査フェーズ\n開始\nはい、始めましょう").is_some_and(|r| r.complete));
    let mut row = event(52, "投票結果確定");
    row.screen_label = Some(row.heading.clone());
    row.ocr = "51 投票結果\n52 確定".into();
    assert!(confirmed_label(&row).is_none());
    row.ocr = "51 得票数\n52 投 票 結 果\n52 確 定".into();
    assert_eq!(confirmed_label(&row), row.screen_label.as_deref());
    row.heading = "「投票結果確定」を入手".into();
    assert!(confirmed_label(&row).is_none());
}

#[test]
fn missing_phases_get_their_own_source_images_and_later_showings() -> Result<()> {
    use std::{fs, process::Command};

    let dir = tempfile::tempdir()?;
    let video = dir.path().join("cards.mp4");
    let filters = [
        "drawbox=c=red:t=fill:enable='between(t,3,4)+between(t,16,24)'",
        "drawbox=c=lime:t=fill:enable='eq(t,6)'",
        "drawbox=c=cyan:t=fill:enable='eq(t,8)'",
        "drawbox=c=yellow:y=48:h=6:t=fill:enable='eq(t,8)'",
        "drawbox=c=blue:t=fill:enable='eq(t,11)'",
    ];
    assert!(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=black:s=96x54:r=1:d=28",
                "-vf"
            ])
            .arg(filters.join(","))
            .args(["-c:v", "mpeg4"])
            .arg(&video)
            .status()?
            .success()
    );
    let adapter = |jpeg: &[u8]| -> Result<String> {
        let pixels = image::load_from_memory(jpeg)?
            .resize_exact(30, 16, image::imageops::FilterType::Triangle)
            .into_rgb8();
        let colors: BTreeSet<_> = pixels.pixels().map(|p| p.0.map(|c| c > 128)).collect();
        Ok([
            ([true, false, false], "探索フェーズ\n開始"),
            ([false, true, false], "投票結果\n発表"),
            ([false, true, true], "投票フェーズ\n開始"),
            ([true, true, false], "▶ はい　いいえ"),
            ([false, false, true], "投票結果\n確定"),
        ]
        .into_iter()
        .filter_map(|(color, text)| colors.contains(&color).then_some(text))
        .collect::<Vec<_>>()
        .join("\n"))
    };
    fs::create_dir(dir.path().join("frames"))?;
    let model = crate::model::Model::connect("http://localhost", Some("unused".into()), None)?;
    let analyzer = Analyzer {
        game: "",
        edition: "",
        model: &model,
        dir: dir.path(),
        use_ocr: true,
        ocr_reader: Some(&adapter),
    };
    let mut candidates = Candidates::default();
    let step = 4;
    crate::media::scan(VideoSource::from_path(&video), step, |frame| {
        let img = image::load_from_memory(&frame.jpeg)?;
        candidates.observe(frame.second, &img, Some(&adapter));
        Ok(())
    })?;
    candidates.flush(Some(&adapter));
    let item = "探索フェーズ開始の準備で道具を入手";
    let mut events = vec![event(3, "探索フェーズが開始される"), event(3, item)];
    assert!(supplement(
        &mut events,
        &analyzer,
        VideoSource::from_path(&video),
        step,
        candidates
    )?);
    assert_eq!(
        events
            .iter()
            .filter(|e| confirmed_label(e).is_none())
            .map(|e| e.heading.as_str())
            .collect::<Vec<_>>(),
        [item]
    );
    let cards: Vec<_> = events
        .iter()
        .filter(|e| confirmed_label(e).is_some())
        .collect();
    assert_eq!(
        cards
            .iter()
            .map(|e| (e.start, e.seen, e.heading.as_str()))
            .collect::<Vec<_>>(),
        [
            (3, 4, "探索フェーズ開始"),
            (11, 11, "投票結果確定"),
            (16, 17, "探索フェーズ開始")
        ]
    );
    let originals = sample(VideoSource::from_path(&video), vec![3, 4, 11, 16, 17])?;
    for card in cards {
        assert_eq!(
            fs::read(dir.path().join(card.start_image.as_ref().unwrap()))?,
            originals[&card.start].jpeg
        );
        assert_eq!(
            fs::read(dir.path().join(&card.evidence_image))?,
            originals[&card.seen].jpeg
        );
    }
    let failed_ocr = Analyzer {
        ocr_reader: Some(&|_| anyhow::bail!("OCR failure")),
        ..analyzer
    };
    // A failed contact sheet or a failed individual reread leaves the
    // recorded evidence available but cannot establish recording-wide coverage.
    let mut unreadable = Candidates::default();
    unreadable.observe(0, &DynamicImage::new_rgb8(96, 54), failed_ocr.ocr_reader);
    unreadable.flush(failed_ocr.ocr_reader);
    assert!(!supplement(
        &mut vec![],
        &failed_ocr,
        VideoSource::from_path(&video),
        step,
        unreadable
    )?);
    let count = events.len();
    assert!(!supplement(
        &mut events,
        &failed_ocr,
        VideoSource::from_path(&video),
        step,
        Candidates::default()
    )?);
    assert_eq!(events.len(), count);
    Ok(())
}
