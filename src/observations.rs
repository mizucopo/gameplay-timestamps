mod legacy_source;

use std::{
    collections::BTreeSet,
    fs,
    io::{ErrorKind, Read},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::analyze::{Analyzer, Event, Scan};
use crate::hash::sha256_hex;
use crate::media::VideoSource;

fn file_hash(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => return Ok(sha256_hex(hash)),
            Ok(count) => hash.update(&buffer[..count]),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

fn model_source_for_cache(source: &str) -> String {
    // The sha2 0.11 formatting change preserves response filenames. Hash its
    // old spelling so existing observations remain valid; include all other
    // source changes in the fingerprint as before.
    source.replacen(
        r#"dir.join(format!("{}.json", crate::hash::sha256_hex(hash)))"#,
        r#"dir.join(format!("{:x}.json", hash.finalize()))"#,
        1,
    )
}

fn media_source_for_cache(source: &str) -> String {
    // Executable discovery does not change the scan or its cache inputs.
    // Preserve the original spelling of the two command constructors.
    source
        .replacen(
            r#"crate::video_tool::command(self.ffprobe.as_deref(), "ffprobe")"#,
            r#"Command::new(self.ffprobe.as_deref().unwrap_or(Path::new("ffprobe")))"#,
            1,
        )
        .replacen(
            r#"crate::video_tool::command(self.ffmpeg.as_deref(), "ffmpeg")"#,
            r#"Command::new(self.ffmpeg.as_deref().unwrap_or(Path::new("ffmpeg")))"#,
            1,
        )
}

pub fn read_or_scan(
    a: &Analyzer<'_>,
    video: VideoSource<'_>,
    step: u32,
    cache: Option<&Path>,
) -> Result<Scan> {
    let Some(cache) = cache else {
        return a.run(video, step);
    };
    let mut hash = Sha256::new();
    for src in [
        include_str!("analyze.rs"),
        include_str!("battle.rs"),
        include_str!("editor.rs"),
        include_str!("ocr.rs"),
        include_str!("quest.rs"),
        include_str!("location.rs"),
        include_str!("map.rs"),
        include_str!("objective.rs"),
        &model_source_for_cache(include_str!("model.rs")),
        include_str!("sheet.rs"),
        include_str!("scene.rs"),
        &media_source_for_cache(include_str!("media.rs")),
    ] {
        hash.update(src);
    }
    let custom_tools = video.tools.ffmpeg.is_some() || video.tools.ffprobe.is_some();
    let legacy_prefixes = (!custom_tools).then(|| legacy_source::path_source_prefixes(&hash));
    // A command name may be resolved through PATH, or OCR may be unavailable. In
    // either case we can scan normally without reusing an unidentified adapter.
    let adapter = match a.ocr_command {
        Some(path) => match file_hash(path) {
            Ok(hash) if path.components().count() > 1 => Some(hash),
            _ => return a.run(video, step),
        },
        None => None,
    };
    let inputs = serde_json::to_vec(&(
        file_hash(video.path)?,
        a.game,
        a.edition,
        step,
        a.model.identity(),
        a.use_ocr,
        adapter,
    ))?;
    hash.update(&inputs);
    if custom_tools {
        hash.update(serde_json::to_vec(&(
            &video.tools.ffmpeg,
            &video.tools.ffprobe,
        ))?);
    }
    let dir = cache.join(format!("observations-{}", sha256_hex(hash)));
    if dir.exists() {
        return materialize(&dir, a.dir, load(&dir)?);
    }
    for mut prefix in legacy_prefixes.into_iter().flatten() {
        prefix.update(&inputs);
        let prior = cache.join(format!("observations-{}", sha256_hex(prefix)));
        if prior.exists()
            && let Some(scan) = load_legacy(&prior)?
        {
            return materialize(&prior, a.dir, scan);
        }
    }
    let tmp = tempfile::tempdir_in(cache)?;
    let worker = Analyzer {
        dir: tmp.path(),
        ..*a
    };
    let scan = worker.run(video, step)?;
    finish(tmp.path(), &dir, a.dir, scan)
}

fn finish(work: &Path, cache: &Path, output: &Path, scan: Scan) -> Result<Scan> {
    if scan.complete {
        fs::write(work.join("events.json"), serde_json::to_vec(&scan.events)?)?;
        fs::write(
            work.join("map-cursor-seconds.json"),
            serde_json::to_vec(&scan.cursor_seconds)?,
        )?;
        if let Err(error) = fs::rename(work, cache)
            && !cache.is_dir()
        {
            return Err(error.into());
        }
    } else if !cache.is_dir() {
        // Return this invocation's evidence without publishing a degraded scan.
        return materialize(work, output, scan);
    }
    // A concurrent successful scan may have already published its complete evidence.
    materialize(cache, output, load(cache)?)
}

fn load(cache: &Path) -> Result<Scan> {
    let events: Vec<Event> = serde_json::from_reader(fs::File::open(cache.join("events.json"))?)?;
    ensure!(!events.is_empty(), "映像観察キャッシュに記録がありません");
    let cursor_seconds =
        serde_json::from_reader(fs::File::open(cache.join("map-cursor-seconds.json"))?)?;
    Ok(Scan {
        events,
        cursor_seconds,
        complete: true,
    })
}

fn load_legacy(cache: &Path) -> Result<Option<Scan>> {
    let scan = load(cache)?;
    // The old filter could invent a single delayed sample when no whole
    // second contained video. Several events can share that same picture.
    let first = scan.events[0].seen;
    if first != 0 && scan.events.iter().all(|event| event.seen == first) {
        return Ok(None);
    }
    Ok(Some(scan))
}

fn materialize(source: &Path, output: &Path, scan: Scan) -> Result<Scan> {
    fs::create_dir(output.join("frames"))?;
    let images = scan
        .events
        .iter()
        .flat_map(|e| e.start_image.iter().chain([&e.evidence_image]))
        .collect::<BTreeSet<_>>();
    for path in images {
        // Only numeric frame names produced by the observation pass may be materialized.
        let name = path
            .strip_prefix("frames/")
            .and_then(|s| s.strip_suffix(".jpg"))
            .context("キャッシュ画像の名前が不正です")?;
        ensure!(
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()),
            "キャッシュ画像の番号が不正です"
        );
        let (src, dst) = (source.join(path), output.join(path));
        fs::copy(src, dst)?;
    }
    Ok(scan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;
    use std::time::Duration;
    use tempfile::tempdir;

    const LEGACY_BASE: &str = "http://127.0.0.1:38471/v1";
    const LEGACY_MODEL: &str = "sha2-legacy-fixture";

    #[test]
    fn file_hash_covers_empty_files_and_multiple_buffers() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        assert_eq!(
            file_hash(file.path())?,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        fs::write(file.path(), vec![b'a'; 16_385])?;
        assert_eq!(
            file_hash(file.path())?,
            "608b801060d579a7b659a01755259a13dec8853b97d3d8062763c97ffac6ddae"
        );
        Ok(())
    }

    #[test]
    fn analysis_source_changes_still_change_the_fingerprint() {
        let source = include_str!("model.rs");
        let changed = source.replace("max_tokens", "output_limit");
        assert_ne!(
            Sha256::digest(model_source_for_cache(source)),
            Sha256::digest(model_source_for_cache(&changed))
        );
    }

    #[test]
    fn reuses_observations_written_by_sha2_010() -> Result<()> {
        let root = tempdir()?;
        let video = root.path().join("recording.mp4");
        let cache = root.path().join("cache");
        let output = root.path().join("output");
        // The old application hashed the source files with checkout line endings.
        let directory = if include_str!("model.rs").contains("\r\n") {
            "observations-a122159462813f515adccd87ab9328194e54af2311cf5d255940e3447b2fb4d5"
        } else {
            "observations-b3b4ad664655048705a15b3a38e362c1a43b66c5777362d9df4e45fc31b88014"
        };
        let observations = cache.join(directory);
        let frame = include_bytes!("../tests/fixtures/sha2-0.10/00000000.jpg");
        let events = include_str!("../tests/fixtures/sha2-0.10/events.json");
        fs::create_dir_all(observations.join("frames"))?;
        fs::create_dir(&output)?;
        fs::write(
            &video,
            include_bytes!("../tests/fixtures/sha2-0.10/recording.mp4"),
        )?;
        fs::write(observations.join("frames/00000000.jpg"), frame)?;
        fs::write(observations.join("events.json"), events)?;
        fs::write(
            observations.join("map-cursor-seconds.json"),
            include_bytes!("../tests/fixtures/sha2-0.10/map-cursor-seconds.json"),
        )?;
        let model = Model::connect_with_timeout(
            LEGACY_BASE,
            Some(LEGACY_MODEL.into()),
            None,
            Duration::from_secs(1),
        )?;
        let analyzer = Analyzer {
            game: "旧キャッシュ回帰用",
            edition: "",
            model: &model,
            dir: &output,
            use_ocr: false,
            ocr_command: None,
        };
        let scan = read_or_scan(&analyzer, VideoSource::from_path(&video), 1, Some(&cache))?;
        assert!(scan.complete);
        assert_eq!(scan.cursor_seconds, BTreeSet::new());
        assert_eq!(
            serde_json::to_value(scan.events)?,
            serde_json::from_str::<serde_json::Value>(events)?
        );
        assert_eq!(fs::read(output.join("frames/00000000.jpg"))?, frame);
        assert_eq!(fs::read_dir(&cache)?.count(), 1);
        Ok(())
    }

    #[test]
    fn legacy_observations_need_more_than_one_delayed_picture() -> Result<()> {
        let cache = tempdir()?;
        let events = cache.path().join("events.json");
        fs::write(cache.path().join("map-cursor-seconds.json"), "[]")?;
        let event = |seen| Event {
            start: 0,
            seen,
            heading: "動画開始".into(),
            basis: "録画の先頭".into(),
            start_image: None,
            evidence_image: format!("frames/{seen:08}.jpg"),
            screen_label: None,
            ocr: String::new(),
        };
        fs::write(&events, serde_json::to_vec(&[event(1), event(1)])?)?;
        assert!(load_legacy(cache.path())?.is_none());

        fs::write(&events, serde_json::to_vec(&[event(1), event(2)])?)?;
        assert!(load_legacy(cache.path())?.is_some());
        Ok(())
    }

    #[test]
    fn reuses_model_response_written_by_sha2_010() -> Result<()> {
        let cache = tempdir()?;
        let response = include_str!("../tests/fixtures/sha2-0.10/response.json");
        fs::write(
            cache
                .path()
                .join("c7b283005f27a0106d3a0023808bf677067ae22523faa3d49510d5f65b8d6d5a.json"),
            response,
        )?;
        let model = Model::connect_with_timeout(
            LEGACY_BASE,
            Some(LEGACY_MODEL.into()),
            Some(cache.path()),
            Duration::from_secs(1),
        )?;
        let value: serde_json::Value = model.infer("旧キャッシュ応答", b"legacy-image")?;
        assert_eq!(value, serde_json::from_str::<serde_json::Value>(response)?);
        Ok(())
    }

    #[test]
    fn incomplete_scan_returns_evidence_but_cannot_replace_a_complete_scan() -> Result<()> {
        let root = tempdir()?;
        let cache = root.path().join("observations");
        let frame = "frames/00000000.jpg";
        let scan = |complete, evidence: &str| -> Result<_> {
            let work = tempfile::tempdir_in(root.path())?;
            let output = tempfile::tempdir_in(root.path())?;
            fs::create_dir(work.path().join("frames"))?;
            fs::write(work.path().join(frame), evidence)?;
            let event = Event {
                start: 0,
                seen: 0,
                heading: evidence.into(),
                basis: evidence.into(),
                start_image: Some(frame.into()),
                evidence_image: frame.into(),
                screen_label: None,
                ocr: String::new(),
            };
            let returned = finish(
                work.path(),
                &cache,
                output.path(),
                Scan {
                    events: vec![event],
                    cursor_seconds: [42].into(),
                    complete,
                },
            )?;
            assert_eq!(
                fs::read_to_string(output.path().join(frame))?,
                returned.events[0].heading
            );
            assert_eq!(returned.cursor_seconds, [42].into());
            Ok(returned.events.into_iter().next().unwrap().heading)
        };
        assert_eq!(scan(false, "映像のみ")?, "映像のみ");
        assert!(!cache.exists());
        assert_eq!(scan(true, "完了済み")?, "完了済み");
        assert_eq!(scan(false, "別実行のOCR失敗")?, "完了済み");
        assert_eq!(scan(true, "並行した走査")?, "完了済み");
        assert_eq!(fs::read_to_string(cache.join(frame))?, "完了済み");
        Ok(())
    }
}
