use super::*;
use crate::media::scan;

#[test]
fn reject_different_images_small_gains_and_losses_including_the_trial_cost() {
    let sample = |image, ms| Trial {
        images: vec![vec![image]],
        elapsed: Duration::from_millis(ms),
    };
    let cpu = sample(1, 100);
    let check = |gpu: Trial, count, previous| {
        compare(&cpu, &gpu, count, previous + cpu.elapsed + gpu.elapsed)
    };
    assert!(check(sample(2, 50), 600, Duration::ZERO).is_err());
    assert!(check(sample(1, 110), 600, Duration::ZERO).is_err());
    assert!(check(sample(1, 95), 600, Duration::ZERO).is_err());
    assert!(check(sample(1, 89), 60, Duration::ZERO).is_err());
    assert!(check(sample(1, 89), 600, Duration::ZERO).is_ok());
    // A faster second decoder cannot make back an earlier driver timeout.
    assert!(check(sample(1, 80), 60, Duration::ZERO).is_ok());
    assert!(check(sample(1, 80), 60, Duration::from_secs(8)).is_err());
}

fn recording(path: &Path) -> Result<()> {
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=96x54:r=4:d=8",
            "-c:v",
            "mpeg4",
        ])
        .arg(path)
        .status()?;
    ensure!(status.success());
    Ok(())
}

fn collect(video: VideoSource<'_>) -> Result<Vec<(u64, Vec<u8>)>> {
    let mut frames = Vec::new();
    scan(video, SCAN_STEP, |frame| {
        frames.push((frame.second, frame.jpeg));
        Ok(())
    })?;
    Ok(frames)
}

// Exercise the actual multipart stream without depending on GPU availability
// or on a particular host winning a timing comparison.
#[test]
fn only_complete_scans_are_replayed_and_consumer_errors_are_terminal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sample.mp4");
    recording(&path)?;
    let video = VideoSource::from_path(&path);
    assert!(prepare(video, true)?.1.contains("抽出枚数"));
    let expected = collect(video)?;
    let mut plan = Plan {
        route: Route {
            decoder: NVDEC,
            transfer: "",
        },
        count: expected.len(),
        sample: trial(video, None)?.images,
        detail: String::new(),
    };
    let full = || command(video, None, false);
    let partial = command(video, None, true);
    let rejected = stage(partial, &plan, tempfile::tempfile()?)?;
    assert!(rejected.is_none());
    assert_eq!(
        collect(VideoSource {
            staged: rejected.as_ref(),
            ..video
        })?,
        expected
    );
    let error = stage(full(), &plan, File::open(&path)?).err().unwrap();
    assert!(error.is::<SaveError>());
    let staged = stage(full(), &plan, tempfile::tempfile()?)?.unwrap();
    let accelerated = VideoSource {
        staged: Some(&staged),
        ..video
    };
    for _ in 0..2 {
        assert_eq!(collect(accelerated)?, expected);
    }
    let mut calls = 0;
    let cancelled = scan(accelerated, SCAN_STEP, |_| {
        calls += 1;
        bail!("中止")
    });
    assert_eq!(calls, 1);
    assert_eq!(cancelled.unwrap_err().to_string(), "中止");
    plan.sample.swap(0, 2);
    assert!(stage(full(), &plan, tempfile::tempfile()?)?.is_none());
    Ok(())
}

#[cfg(unix)]
#[test]
fn decoder_failure_after_output_discards_the_entire_attempt() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("source.mp4");
    recording(&path)?;
    let video = VideoSource::from_path(&path);
    let script = dir.path().join("fail");
    std::fs::write(&script, "#!/bin/sh\nffmpeg \"$@\"\nexit 1\n")?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let tools = VideoTools {
        ffmpeg: Some(script),
        ffprobe: None,
    };
    let plan = Plan {
        route: Route {
            decoder: NVDEC,
            transfer: "",
        },
        count: 8,
        sample: trial(video, None)?.images,
        detail: String::new(),
    };
    let failed = command(tools.source(&path), None, false);
    assert!(stage(failed, &plan, tempfile::tempfile()?)?.is_none());
    Ok(())
}
