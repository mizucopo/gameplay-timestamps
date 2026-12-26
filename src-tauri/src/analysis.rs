//! Retention applies only to successful desktop analyses. Old results have
//! neither a completion record nor a lease, so they cannot be adopted safely.
use std::cmp::Reverse;
use std::fs::{self, File, TryLockError};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, ensure};
use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::fs::{Dir, Metadata, OpenOptions};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const RETENTION: Duration = Duration::from_secs(168 * 3600);
const PREFIX: &str = "recording-";
const MARKER: &str = ".gameplay-timestamps-v1.json";

/// Own the shared lock for as long as the editor can reference this result.
#[derive(Default)]
pub(crate) struct Artifacts(Mutex<Option<File>>);

impl Artifacts {
    pub(crate) fn run<T>(
        &self,
        data: &Path,
        analyze: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<(T, PathBuf)> {
        let path = new_batch(data)?.keep();
        let output = path.join("timestamps");
        // The analyzer owns its staging area. On failure we can only
        // remove an empty batch, never unverified contents.
        let result = analyze(&output).inspect_err(|_| {
            let _ = fs::remove_dir(&path);
        })?;
        match publish(&path, SystemTime::now()) {
            Ok(lock) => *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(lock),
            Err(error) => eprintln!("analysis retained without cleanup: {error:#}"),
        }
        Ok((result, output))
    }
}

fn new_batch(data: &Path) -> Result<tempfile::TempDir> {
    let root = data.join("analysis");
    fs::create_dir_all(&root)?;
    Ok(tempfile::Builder::new().prefix(PREFIX).tempdir_in(root)?)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    at: SystemTime,
    fingerprint: [u8; 32],
}

fn publish(path: &Path, at: SystemTime) -> Result<File> {
    let batch = Dir::open_ambient_dir(path, cap_std::ambient_authority())?;
    let files = Files::inspect(&batch)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("invalid batch name")?;
    let mut staged = tempfile::NamedTempFile::new_in(path)?;
    let record = Completion {
        at,
        fingerprint: files.fingerprint(name, at, staged.as_file())?,
    };
    serde_json::to_writer(&mut staged, &record)?;
    staged.as_file().sync_all()?;
    // No other instance can see a completed result before it is protected.
    staged.as_file().try_lock_shared()?;
    Ok(staged.persist_noclobber(path.join(MARKER))?)
}

pub(crate) fn schedule_cleanup(data: PathBuf) {
    tauri::async_runtime::spawn_blocking(move || match clean(&data, SystemTime::now()) {
        Ok(report) => eprintln!(
            "analysis cleanup: {} deleted, {} bytes, {} failed",
            report.deleted, report.bytes, report.failed
        ),
        Err(error) => eprintln!("analysis cleanup failed: {error:#}"),
    });
}

#[derive(Default)]
struct Report {
    deleted: usize,
    bytes: u64,
    failed: usize,
}

fn clean(data: &Path, now: SystemTime) -> Result<Report> {
    let mut report = Report::default();
    let parent = Dir::open_ambient_dir(
        data.parent().context("missing parent")?,
        cap_std::ambient_authority(),
    )?;
    let root = match parent
        .open_dir_nofollow(data.file_name().context("missing app folder")?)
        .and_then(|app| app.open_dir_nofollow("analysis"))
    {
        Ok(root) => root,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(report),
        Err(error) => return Err(error.into()),
    };

    let mut candidates = Vec::new();
    for entry in root.entries()? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.starts_with(PREFIX) || !entry.file_type()?.is_dir() {
            continue;
        }
        match completion_time(&root, &name) {
            Ok(Some(at)) if at <= now => candidates.push((at, name)),
            Ok(_) => (),
            Err(_) => report.failed += 1,
        }
    }
    let expired = |at| now.duration_since(at).is_ok_and(|age| age > RETENTION);
    if candidates.len() < 2 || !candidates.iter().any(|(at, _)| expired(*at)) {
        return Ok(report);
    }
    candidates.sort_unstable_by_key(|(at, _)| Reverse(*at));
    let mut latest = None;
    for (at, name) in candidates {
        // A broken or incomplete newer result must not displace the last
        // intact one. Keep ties when the system clock cannot order them.
        if latest.is_some() && (latest == Some(at) || !expired(at)) {
            continue;
        }
        match check_batch(&root, &name, at, latest.is_some(), &mut report) {
            Ok(()) => {
                latest.get_or_insert(at);
            }
            Err(error) => {
                report.failed += 1;
                eprintln!("analysis cleanup skipped a result: {error:#}");
            }
        }
    }
    Ok(report)
}

fn completion_time(root: &Dir, name: &str) -> Result<Option<SystemTime>> {
    let batch = root.open_dir_nofollow(name)?;
    match batch.symlink_metadata(MARKER) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let file = regular_file(&batch, MARKER)?.into_std();
    Ok(Some(read_completion(&file)?.at))
}

fn read_completion(file: &File) -> Result<Completion> {
    ensure!(file.metadata()?.len() <= 1024, "invalid completion size");
    Ok(serde_json::from_reader(file.take(1025))?)
}

fn check_batch(
    root: &Dir,
    name: &str,
    at: SystemTime,
    delete: bool,
    report: &mut Report,
) -> Result<()> {
    let batch = root.open_dir_nofollow(name)?;
    let lock = regular_file(&batch, MARKER)?.into_std();
    if delete {
        match lock.try_lock() {
            Ok(()) => (),
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    } else {
        lock.try_lock_shared()?;
    }
    let record = read_completion(&lock)?;
    ensure!(record.at == at, "completion changed");
    let files = Files::inspect(&batch)?;
    ensure!(
        files.fingerprint(name, at, &lock)? == record.fingerprint,
        "analysis files changed"
    );
    if delete {
        files.remove(&batch, report)?;
        report.bytes += remove_marker(&batch, lock)?;
        remove_empty(root, name, batch)?;
        report.deleted += 1;
    }
    Ok(())
}

fn remove_marker(batch: &Dir, lock: File) -> Result<u64> {
    let locked = Metadata::from_file(&lock)?;
    let current = regular_file(batch, MARKER)?.metadata()?;
    ensure_same(&locked, &current)?;
    batch.remove_file(MARKER)?;
    Ok(locked.len())
}

fn remove_empty(parent: &Dir, name: &str, dir: Dir) -> Result<()> {
    let current = parent.open_dir_nofollow(name)?.dir_metadata()?;
    ensure_same(&dir.dir_metadata()?, &current)?;
    drop(dir);
    Ok(parent.remove_dir(name)?)
}

fn ensure_same(known: &Metadata, current: &Metadata) -> Result<()> {
    ensure!(
        (known.dev(), known.ino()) == (current.dev(), current.ino()),
        "entry replaced during cleanup"
    );
    Ok(())
}

// Use directory handles for every removal. Never follow a replacement
// symlink, trust a path from JSON, or recursively delete a directory.
fn regular_file(dir: &Dir, name: &str) -> Result<cap_std::fs::File> {
    ensure!(dir.symlink_metadata(name)?.is_file(), "unexpected entry");
    let file = dir.open_with(
        name,
        OpenOptions::new().read(true).follow(FollowSymlinks::No),
    )?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1,
        "unexpected file or hard link"
    );
    Ok(file)
}

#[derive(Serialize, PartialEq)]
struct Stamp {
    name: String,
    id: u64,
    modified: SystemTime,
    bytes: u64,
    digest: [u8; 32],
}

impl Stamp {
    fn read(dir: &Dir, name: &str) -> Result<Self> {
        let mut file = regular_file(dir, name)?;
        let meta = file.metadata()?;
        // Image and text editors can preserve both length and timestamps.
        let mut hash = Sha256::new();
        let mut buffer = [0; 64 * 1024];
        let mut remaining = meta.len();
        while remaining != 0 {
            let size = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..size])?;
            hash.update(&buffer[..size]);
            remaining -= size as u64;
        }
        let current = regular_file(dir, name)?.metadata()?;
        ensure_same(&meta, &current)?;
        ensure!(
            meta.len() == current.len() && meta.modified()? == current.modified()?,
            "file changed while reading"
        );
        Ok(Self {
            name: name.to_owned(),
            id: meta.ino(),
            modified: meta.modified()?.into_std(),
            bytes: meta.len(),
            digest: hash.finalize().into(),
        })
    }

    fn remove(self, dir: &Dir, report: &mut Report) -> Result<()> {
        ensure!(
            Self::read(dir, &self.name)? == self,
            "file changed during cleanup"
        );
        dir.remove_file(&self.name)?;
        report.bytes += self.bytes;
        Ok(())
    }
}

struct Files {
    output: Dir,
    frames: Dir,
    documents: Vec<Stamp>,
    images: Vec<Stamp>,
}

fn names(dir: &Dir) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in dir.entries()? {
        names.push(
            entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid name"))?,
        );
    }
    names.sort_unstable();
    Ok(names)
}

impl Files {
    fn inspect(batch: &Dir) -> Result<Self> {
        ensure!(
            names(batch)?
                .iter()
                .all(|n| matches!(n.as_str(), MARKER | "timestamps")),
            "unexpected batch contents"
        );
        let output = batch.open_dir_nofollow("timestamps")?;
        let frames = output.open_dir_nofollow("frames")?;
        let mut documents = Vec::new();
        let entries = names(&output)?;
        ensure!(
            entries == ["evidence.jsonl", "frames", "timestamps.txt"]
                || entries
                    == [
                        "evidence-full.jsonl",
                        "evidence.jsonl",
                        "frames",
                        "timestamps-full.txt",
                        "timestamps.txt"
                    ],
            "unexpected output contents"
        );
        for name in entries {
            if name != "frames" {
                documents.push(Stamp::read(&output, &name)?);
            }
        }
        let mut images = Vec::new();
        for name in names(&frames)? {
            let digits = name
                .strip_prefix("speech-")
                .unwrap_or(&name)
                .strip_suffix(".jpg")
                .context("unexpected frame")?;
            ensure!(
                digits.len() == 8 && digits.bytes().all(|b| b.is_ascii_digit()),
                "unexpected frame"
            );
            images.push(Stamp::read(&frames, &name)?);
        }
        Ok(Self {
            output,
            frames,
            documents,
            images,
        })
    }

    fn fingerprint(&self, batch: &str, at: SystemTime, marker: &File) -> Result<[u8; 32]> {
        // A copied marker must not stand in for the file holding the lease.
        let id = Metadata::from_file(marker)?.ino();
        let inventory = serde_json::to_vec(&(batch, at, id, &self.documents, &self.images))?;
        Ok(Sha256::digest(inventory).into())
    }

    fn remove(self, batch: &Dir, report: &mut Report) -> Result<()> {
        for image in self.images {
            image.remove(&self.frames, report)?;
        }
        remove_empty(&self.output, "frames", self.frames)?;
        for document in self.documents {
            document.remove(&self.output, report)?;
        }
        remove_empty(batch, "timestamps", self.output)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
