use super::*;
use std::time::UNIX_EPOCH;

fn generate(output: &Path) -> Result<()> {
    fs::create_dir_all(output.join("frames"))?;
    fs::write(output.join("timestamps.txt"), "0:00 test\n")?;
    fs::write(output.join("evidence.jsonl"), "{}\n")?;
    fs::write(output.join("frames/00000000.jpg"), b"first")?;
    fs::write(output.join("frames/speech-00000001.jpg"), b"second")?;
    Ok(())
}

const WEEK: Duration = Duration::from_secs(168 * 3600);
const SECOND: Duration = Duration::from_secs(1);

fn completed(data: &Path, at: SystemTime) -> Result<PathBuf> {
    let batch = new_batch(data)?.keep();
    generate(&batch.join("timestamps"))?;
    drop(publish(&batch, at)?);
    Ok(batch)
}

#[test]
fn strictly_older_than_seven_days_since_success_and_never_the_last_result() -> Result<()> {
    let data = tempfile::tempdir()?;
    let first = UNIX_EPOCH + WEEK;
    let old = completed(data.path(), first)?;
    let boundary = completed(data.path(), first + SECOND)?;
    let recent = completed(data.path(), first + SECOND * 2)?;
    let newest = completed(data.path(), first + SECOND * 3)?;
    let bytes = fs::metadata(old.join(MARKER))?.len() + 10 + 3 + 5 + 6;
    let report = clean(data.path(), first + WEEK + SECOND)?;
    assert_eq!((report.deleted, report.bytes, report.failed), (1, bytes, 0));
    assert!(!old.exists());
    assert!(boundary.exists() && recent.exists() && newest.exists());
    let later = first + WEEK * 2;
    assert_eq!(clean(data.path(), later)?.deleted, 2);
    assert_eq!(clean(data.path(), later)?.deleted, 0);
    assert!(newest.join("timestamps/evidence.jsonl").is_file());
    Ok(())
}

#[test]
fn running_failed_and_unmarked_legacy_results_do_not_displace_a_success() -> Result<()> {
    let data = tempfile::tempdir()?;
    let first = UNIX_EPOCH + WEEK;
    let old = completed(data.path(), first - SECOND)?;
    let last = completed(data.path(), first)?;
    let running = new_batch(data.path())?;
    generate(&running.path().join("timestamps"))?;
    let legacy = data.path().join("analysis/recording-abcdef/timestamps");
    generate(&legacy)?;
    let mut partial = PathBuf::new();
    let failed = Artifacts::default().run::<()>(data.path(), |output| {
        generate(output)?;
        partial = output.to_owned();
        anyhow::bail!("failed to read evidence")
    });
    assert!(failed.is_err());
    assert_eq!(clean(data.path(), first + WEEK * 2)?.deleted, 1);
    assert!(!old.exists() && partial.join("timestamps.txt").exists());
    assert!(last.exists() && legacy.exists() && running.path().exists());
    assert_eq!(fs::read_dir(data.path().join("analysis"))?.count(), 4);
    Ok(())
}

#[test]
fn other_instances_cannot_collect_an_open_result_even_after_a_failed_retry() -> Result<()> {
    let data = tempfile::tempdir()?;
    let active = Artifacts::default();
    let (_, output) = active.run(data.path(), generate)?;
    let later = SystemTime::now() + SECOND;
    let newest = completed(data.path(), later)?;
    let now = later + WEEK * 2;
    assert!(
        active
            .run::<()>(data.path(), |_| anyhow::bail!("failed"))
            .is_err()
    );
    assert_eq!(clean(data.path(), now)?.deleted, 0);
    assert!(output.join("timestamps.txt").is_file());
    drop(active);
    assert_eq!(clean(data.path(), now)?.deleted, 1);
    assert!(!output.exists() && newest.exists());
    Ok(())
}

#[test]
fn unrecognized_or_changed_content_is_never_collected() -> Result<()> {
    let data = tempfile::tempdir()?;
    let first = UNIX_EPOCH + WEEK;
    let user = completed(data.path(), first)?;
    fs::write(user.join("timestamps/export.txt"), "keep")?;
    let extra = completed(data.path(), first)?;
    fs::write(extra.join("timestamps/frames/12345678.jpg"), "user image")?;
    let changed = completed(data.path(), first)?;
    fs::write(changed.join("timestamps/timestamps.txt"), "edited")?;
    let corrupt = completed(data.path(), first)?;
    fs::write(corrupt.join(MARKER), "{")?;
    let copied = completed(data.path(), first)?;
    fs::copy(user.join(MARKER), copied.join(MARKER))?;
    let old = completed(data.path(), first)?;
    let last = completed(data.path(), first + SECOND)?;
    let broken = completed(data.path(), first + SECOND * 2)?;
    fs::remove_file(broken.join("timestamps/evidence.jsonl"))?;

    let report = clean(data.path(), first + WEEK * 2)?;
    assert_eq!(report.deleted, 1);
    assert!(report.failed > 0 && !old.exists());
    for batch in [user, extra, changed, corrupt, copied, last, broken] {
        assert!(batch.join("timestamps/frames/00000000.jpg").is_file());
    }
    Ok(())
}

#[test]
fn preserve_edits_even_when_the_file_size_and_modification_time_match() -> Result<()> {
    let data = tempfile::tempdir()?;
    let first = UNIX_EPOCH + WEEK;
    let old = completed(data.path(), first)?;
    let latest = completed(data.path(), first + SECOND)?;
    let text = old.join("timestamps/timestamps.txt");
    let before = fs::metadata(&text)?;
    fs::write(&text, "0:00 edit\n")?;
    File::options()
        .write(true)
        .open(&text)?
        .set_modified(before.modified()?)?;
    let after = fs::metadata(&text)?;
    assert_eq!(after.len(), before.len());
    assert_eq!(after.modified()?, before.modified()?);
    assert_eq!(clean(data.path(), first + WEEK * 2)?.deleted, 0);
    assert_eq!(fs::read_to_string(text)?, "0:00 edit\n");
    assert!(latest.exists());
    Ok(())
}

#[test]
fn never_remove_a_replacement_marker() -> Result<()> {
    let data = tempfile::tempdir()?;
    let path = completed(data.path(), UNIX_EPOCH + WEEK)?;
    let batch = Dir::open_ambient_dir(&path, cap_std::ambient_authority())?;
    let lock = regular_file(&batch, MARKER)?.into_std();
    lock.try_lock()?;
    fs::rename(path.join(MARKER), path.join("original"))?;
    fs::write(path.join(MARKER), "keep")?;
    assert!(remove_marker(&batch, lock).is_err());
    assert_eq!(fs::read_to_string(path.join(MARKER))?, "keep");
    Ok(())
}

#[test]
fn tracking_failure_preserves_the_successful_output() -> Result<()> {
    let data = tempfile::tempdir()?;
    let (_, output) = Artifacts::default().run(data.path(), |output| {
        generate(output)?;
        fs::write(output.join("user.txt"), "keep")?;
        Ok(())
    })?;
    assert!(!output.parent().unwrap().join(MARKER).exists());
    assert!(output.join("timestamps.txt").is_file());
    Ok(())
}

#[test]
fn releases_previous_lease_only_after_success_and_includes_full_results() -> Result<()> {
    let data = tempfile::tempdir()?;
    let active = Artifacts::default();
    let (_, previous) = active.run(data.path(), |output| {
        generate(output)?;
        fs::write(output.join("evidence-full.jsonl"), "{}\n")?;
        fs::write(output.join("timestamps-full.txt"), "0:00 full\n")?;
        Ok(())
    })?;
    let (_, current) = active.run(data.path(), generate)?;
    let later = SystemTime::now() + SECOND;
    let newest = completed(data.path(), later)?;
    let tied = completed(data.path(), later)?;
    let future = completed(data.path(), later + WEEK * 3)?;
    let report = clean(data.path(), later + WEEK * 2)?;
    assert_eq!((report.deleted, report.failed), (1, 0));
    assert!(!previous.exists() && current.exists());
    assert!(newest.exists() && tied.exists() && future.exists());
    Ok(())
}

#[test]
fn a_file_added_during_removal_or_linked_elsewhere_is_preserved() -> Result<()> {
    let data = tempfile::tempdir()?;
    let first = UNIX_EPOCH + WEEK;
    let linked = completed(data.path(), first)?;
    fs::hard_link(
        linked.join("timestamps/timestamps.txt"),
        data.path().join("export.txt"),
    )?;
    let latest = completed(data.path(), first + SECOND)?;
    let report = clean(data.path(), first + WEEK * 2)?;
    assert_eq!((report.deleted, report.failed), (0, 1));
    assert!(linked.join("timestamps/timestamps.txt").exists() && latest.exists());

    let path = completed(data.path(), first)?;
    let batch = Dir::open_ambient_dir(&path, cap_std::ambient_authority())?;
    let files = Files::inspect(&batch)?;
    let late = path.join("timestamps/frames/added.jpg");
    fs::write(&late, "keep")?;
    assert!(files.remove(&batch, &mut Report::default()).is_err());
    assert_eq!(fs::read_to_string(late)?, "keep");
    Ok(())
}

#[cfg(unix)]
#[test]
fn links_at_each_level_never_lead_to_deleting_external_data() -> Result<()> {
    use std::os::unix::fs::symlink;
    let data = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let first = UNIX_EPOCH + WEEK;
    let now = first + WEEK * 2;
    let external = completed(other.path(), first)?;
    completed(other.path(), first + SECOND)?;
    let root = data.path().join("analysis");
    symlink(other.path().join("analysis"), &root)?;
    assert!(clean(data.path(), now).is_err());
    fs::remove_file(&root)?;
    fs::create_dir(&root)?;
    symlink(&external, root.join(external.file_name().unwrap()))?;
    let paths = [
        MARKER,
        "timestamps",
        "timestamps/frames",
        "timestamps/frames/00000000.jpg",
    ];
    for path in paths {
        let batch = completed(data.path(), first)?;
        let entry = batch.join(path);
        fs::rename(&entry, other.path().join(batch.file_name().unwrap()))?;
        symlink(external.join(path), entry)?;
    }
    completed(data.path(), first + SECOND)?;
    assert_eq!(clean(data.path(), now)?.deleted, 0);
    assert_eq!(
        fs::read(external.join("timestamps/frames/00000000.jpg"))?,
        b"first"
    );
    Ok(())
}
