use super::*;
use tempfile::tempdir;

fn reviewed(folder: &Path, name: &str, lines: &[(&str, &str)]) -> Result<()> {
    let input = folder.join(format!("{name}.txt"));
    fs::write(
        &input,
        lines
            .iter()
            .map(|line| line.0)
            .collect::<Vec<_>>()
            .join("\n"),
    )?;
    let mut blank = Vec::new();
    sheet(&input, &mut blank)?;
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(b'\t')
        .from_reader(blank.as_slice());
    let mut writer = csv::WriterBuilder::new()
        .delimiter(b'\t')
        .from_path(folder.join(format!("{name}.tsv")))?;
    writer.write_record(reader.headers()?)?;
    let mut rows = reader.records();
    for (_, judgment) in lines {
        let row = rows.next().unwrap()?;
        let mut columns = row
            .iter()
            .take(3)
            .chain(judgment.split('\t'))
            .collect::<Vec<_>>();
        columns.resize(8, "");
        writer.write_record(columns)?;
    }
    assert!(rows.next().is_none());
    Ok(writer.flush()?)
}

fn write_json(folder: &Path, name: &str, value: Value) -> Result<PathBuf> {
    let file = folder.join(name);
    fs::write(&file, value.to_string())?;
    Ok(file)
}

#[test]
fn semantic_matching_ranges_duplicates_and_paired_comparisons() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    write_json(
        folder,
        "blind.json",
        json!({"intervals":[[0,15],[3598,3610]], "events":[
            {"id":"opening","heading":"開始","evidence":"0:00 冒頭","start":[0,0]},
            {"id":"gate","heading":"東門へ 2回目","evidence":"0:08 地名・回数表示","start":[6,8],
                "names":{"place":"東門"},"numbers":{"number":"2"}},
            {"id":"ending","heading":"終幕","evidence":"1:00:04 暗転後の会話","start":[3600,3603]}
        ]}),
    )?;
    write_json(
        folder,
        "verified.json",
        json!([
            {"id":"detour","heading":"寄り道","evidence":"0:50 脇道の会話","start":[50,52]}
        ]),
    )?;
    let wrong = "gate\tnumber\tplace";
    reviewed(folder, "original", &[("0:12 西門への2回目の訪問", wrong)])?;
    reviewed(
        folder,
        "off",
        &[
            ("0:00 オープニング", "opening"),
            ("0:04 西門へ2回目", wrong),
            ("0:08 西門を再訪（2回目）", wrong),
            ("0:09 地図の表示", "-"),
            ("0:15 調査範囲の外", "-"),
            ("1:00:05 幕切れ", "ending"),
        ],
    )?;
    reviewed(
        folder,
        "dict",
        &[
            ("0:00 オープニング", "opening"),
            ("0:06 東門の3回目", "gate\tplace\tnumber"),
            ("1:00:02 終幕へ", "ending"),
        ],
    )?;
    reviewed(
        folder,
        "both",
        &[("0:00 開始", "opening"), ("0:51 街道を外れる", "detour")],
    )?;
    let path = write_json(
        folder,
        "case.json",
        json!({
            "recording":"fixture", "duration_seconds":3700, "split":"development", "blind":"blind.json",
            "verified":"verified.json","original":"original.txt","reference_review":"original.tsv",
            "runs":[
                {"audio":false, "dictionary":false,"timestamps":"off.txt","review":"off.tsv"},
                {"audio":false, "dictionary":true,"timestamps":"dict.txt","review":"dict.tsv"},
                {"audio":true, "dictionary":true,"timestamps":"both.txt","review":"both.tsv"},
            ],
        }),
    )?;
    let report = score_case(&path)?;
    assert_eq!(report["surveyed_seconds"], 27);
    assert_eq!(report["original_lines"], 1);
    let original = &report["reference"]["matched"]["gate"];
    assert_eq!(original["heading"], "西門への2回目の訪問");
    assert_eq!(original["drift_seconds"], 4);
    let off = &report["runs"]["audio_off_dictionary_off"];
    assert_eq!(off["matched"]["gate"]["drift_seconds"], 0);
    assert_eq!(off["duplicates"][0]["drift_seconds"], -2);
    assert_eq!(off["matched"]["ending"]["drift_seconds"], 2);
    assert_eq!(off["missed"], json!(["detour"]));
    assert_eq!(off["extra"][0]["second"], 9);
    assert_eq!(off["unassessed"][0]["second"], 15);
    assert_eq!(off["counts"]["wrong_names"], 2);
    let dictionary = &report["comparisons"]["audio_off_dictionary_off -> audio_off_dictionary_on"];
    assert_eq!(dictionary["corrected_count"], 1);
    assert_eq!(dictionary["regressed_count"], 1);
    assert_eq!(dictionary["corrected"][0]["field"], "place");
    assert_eq!(dictionary["regressed"][0]["field"], "number");
    let speech = &report["comparisons"]["audio_off_dictionary_on -> audio_on_dictionary_on"];
    assert_eq!(speech["gained"], json!(["detour"]));
    assert_eq!(speech["lost"], json!(["ending", "gate"]));
    assert_eq!(
        report["missing_conditions"],
        json!(["audio_on_dictionary_off"])
    );
    Ok(())
}

fn holdout(folder: &Path, duration: i64, blind: Value) -> Result<PathBuf> {
    write_json(folder, "blind.json", blind)?;
    write_json(
        folder,
        "case.json",
        json!({
            "recording":"unseen","duration_seconds":duration,"split":"holdout","blind":"blind.json",
            "runs":[{"audio":false,"dictionary":false,"timestamps":"run.txt","review":"run.tsv"}]
        }),
    )
}

#[test]
fn input_changed_after_semantic_review() -> Result<()> {
    let dir = tempdir()?;
    reviewed(dir.path(), "run", &[("0:00 元の行", "-")])?;
    fs::write(dir.path().join("run.txt"), "0:00 別の実行の行")?;
    let case = holdout(dir.path(), 100, json!({"intervals":[[0,10]],"events":[]}))?;
    let error = score_case(&case).unwrap_err();
    assert!(format!("{error:#}").contains("different output"));
    Ok(())
}

fn revisions(before: &Value, after: &Value) -> Result<Value> {
    compare_revisions(
        serde_json::from_value(before.clone())?,
        serde_json::from_value(after.clone())?,
    )
}

#[test]
fn revision_comparison_pairs_starts_and_separates_missing_headings() -> Result<()> {
    let dir = tempdir()?;
    let events: Vec<_> = [("early", 10), ("late", 20), ("lost", 30), ("gained", 40)]
        .into_iter()
        .map(|(id, n)| json!({"id":id,"heading":id,"evidence":id,"start":[n,n+1]}))
        .collect();
    let case = holdout(
        dir.path(),
        60,
        json!({"intervals":[[0,60]],"events":events}),
    )?;
    reviewed(
        dir.path(),
        "run",
        &[
            ("0:05 A", "early"),
            ("0:20 B", "late"),
            ("0:34 C", "lost"),
            ("0:45 X", "-"),
        ],
    )?;
    let before = score(std::slice::from_ref(&case))?;
    reviewed(
        dir.path(),
        "run",
        &[
            ("0:11 A", "early"),
            ("0:25 B", "late"),
            ("0:28 B", "late"),
            ("0:40 D", "gained"),
        ],
    )?;
    let mut after = score(&[case])?;
    let paired =
        &revisions(&before, &after)?["recordings"][0]["conditions"]["audio_off_dictionary_off"];
    assert_eq!(paired["gained"], json!(["gained"]));
    assert_eq!(paired["lost"], json!(["lost"]));
    assert_eq!(paired["entered_start_window"], json!(["early"]));
    assert_eq!(paired["left_start_window"], json!(["late"]));
    assert_eq!(
        paired["drift_seconds"],
        json!({"early":{"before":-5,"after":0},"late":{"before":0,"after":4}})
    );
    assert_eq!(paired["count_changes"]["extra"], -1);
    assert_eq!(paired["count_changes"]["duplicates"], 1);

    assert!(
        revisions(&before, &json!({"recordings":[]}))
            .unwrap_err()
            .to_string()
            .contains("recordings differ")
    );
    after["recordings"][0]["events"]["early"]["evidence"] = json!("別の場面で同じ台詞が出る");
    assert!(
        revisions(&before, &after)
            .unwrap_err()
            .to_string()
            .contains("events")
    );
    after["recordings"][0]["events"] = json!({});
    assert!(
        revisions(&before, &after)
            .unwrap_err()
            .to_string()
            .contains("events")
    );
    Ok(())
}

#[test]
fn uncertain_row_keeps_the_reason_inside_a_surveyed_interval() -> Result<()> {
    let dir = tempdir()?;
    reviewed(
        dir.path(),
        "run",
        &[
            ("0:04 会話", "?\t\t\t\t話者と話題を判別できない"),
            ("0:05 地図", "-"),
        ],
    )?;
    let case = holdout(dir.path(), 10, json!({"intervals":[[0,8]],"events":[]}))?;
    let run = &score_case(&case)?["runs"]["audio_off_dictionary_off"];
    assert_eq!(run["counts"]["uncertain"], 1);
    assert_eq!(run["counts"]["extra"], 1);
    assert_eq!(run["counts"]["unassessed"], 0);
    assert_eq!(run["uncertain"][0]["note"], "話者と話題を判別できない");
    Ok(())
}

#[test]
fn holdout_without_manual_examples_and_blind_window_validation() -> Result<()> {
    let dir = tempdir()?;
    reviewed(
        dir.path(),
        "run",
        &[("0:09 調査済み", "-"), ("0:10 未調査", "-")],
    )?;
    let mut blind = json!({"intervals":[[0,10]],"events":[]});
    let case = holdout(dir.path(), 11, blind.clone())?;
    let report = score_case(&case)?;
    assert!(report["reference"].is_null());
    let counts = &report["runs"]["audio_off_dictionary_off"]["counts"];
    assert_eq!(counts["extra"], 1);
    assert_eq!(counts["unassessed"], 1);
    blind["events"] =
        json!([{"id":"e","heading":"到着","evidence":"0:10 地名表示","start":[9,10]}]);
    write_json(dir.path(), "blind.json", blind)?;
    assert!(
        score_case(&case)
            .unwrap_err()
            .to_string()
            .contains("inside a surveyed interval")
    );
    Ok(())
}

#[test]
fn ungraded_field_cannot_be_counted_as_correct() -> Result<()> {
    let dir = tempdir()?;
    reviewed(dir.path(), "run", &[("0:00 甲", "boss\tname")])?;
    let case = holdout(
        dir.path(),
        10,
        json!({"intervals":[[0,10]],"events":[
            {"id":"boss","heading":"甲","evidence":"0:00","start":[0,0],"names":{"name":"甲"},"numbers":{"form":"第二"}}
        ]}),
    )?;
    let error = score_case(&case).unwrap_err();
    assert!(format!("{error:#}").contains("missing spelling"));
    Ok(())
}

#[test]
fn sheet_preserves_source_line_numbers_and_quoted_headings() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("run.txt");
    fs::write(&path, "\u{feff}\r\n01:02:03 A\t\"B\"\r\n")?;
    let mut out = Vec::new();
    sheet(&path, &mut out)?;
    assert_eq!(
        String::from_utf8(out)?,
        "line\ttime\theading\tevent\tcorrect\twrong\tomitted\tnote\n2\t01:02:03\t\"A\t\"\"B\"\"\"\t\t\t\t\t\n"
    );
    Ok(())
}

#[test]
fn original_lines_keep_their_positions_with_mixed_line_breaks() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("original.txt");
    fs::write(
        &path,
        "0:00 開始\r0:05 移動\r\n\r0:10 到着\u{2028}0:12 会話",
    )?;
    let mut out = Vec::new();
    sheet(&path, &mut out)?;
    let lines = String::from_utf8(out)?;
    assert_eq!(
        lines.lines().skip(1).map(str::trim_end).collect::<Vec<_>>(),
        [
            "1\t0:00\t開始",
            "2\t0:05\t移動",
            "4\t0:10\t到着",
            "5\t0:12\t会話"
        ]
    );
    Ok(())
}

#[test]
fn original_stamp_keeps_its_digits_when_converted_to_seconds() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("original.txt");
    fs::write(&path, "１:2３ 戦闘\n𝟙:0𝟚:0𝟛 終幕")?;
    let rows = timestamps(&path)?;
    assert_eq!((rows[0].time.as_str(), rows[0].second), ("１:2３", 83));
    assert_eq!((rows[1].time.as_str(), rows[1].second), ("𝟙:0𝟚:0𝟛", 3723));
    Ok(())
}

// docs/evaluation-issue-26.md, evaluation-issues-32-33.md and evaluation-issue-34.md.
// Timing and correspondence only. Generated headings were reconstructed from the tables.
#[test]
fn historical_chapter_scores() -> Result<()> {
    let folder = Path::new("tests/fixtures/evaluation");
    let before = score(&[folder.join("before.json")])?;
    let after = score(&[folder.join("after.json")])?;
    let condition = "audio_on_dictionary_off";
    for (study, matched, within) in [(&before, 7, 6), (&after, 8, 8)] {
        assert_eq!(study["original_lines"], 8);
        let record = &study["recordings"][0];
        assert_eq!(record["surveyed_seconds"], 10100);
        let counts = &record["runs"][condition]["counts"];
        assert_eq!(counts["matched"], matched);
        assert_eq!(counts["outside_start_window"], matched - within);
        assert_eq!(counts["missed"], 8 - matched);
        assert_eq!(counts["extra"], 0);
        assert_eq!(counts["duplicates"], 0);
        assert_eq!(counts["uncertain"], 0);
    }
    let comparison = &revisions(&before, &after)?["recordings"][0]["conditions"][condition];
    assert_eq!(comparison["gained"], json!(["chapter4"]));
    assert_eq!(comparison["lost"], json!([]));
    assert_eq!(comparison["entered_start_window"], json!(["resume"]));
    assert_eq!(
        comparison["drift_seconds"]["resume"],
        json!({"before":8,"after":0})
    );
    Ok(())
}
