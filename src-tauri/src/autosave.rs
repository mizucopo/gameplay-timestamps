use std::fmt::Write as _;
use std::fs::{self, File, Metadata};
use std::io::{BufReader, BufWriter, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::editor::Session;

const SAMPLE_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct VideoKey(String);

impl VideoKey {
    pub(crate) fn read(canonical_path: &Path, video: &mut File) -> Result<Self> {
        let identity = FileIdentity::read(&video.metadata()?)?;
        let mut hash = Sha256::new();
        hash.update(b"gameplay-timestamps/video-identity-v1");
        let path = canonical_path
            .to_str()
            .context("動画パスを読み取れません")?
            .as_bytes();
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path);
        identity.hash_into(&mut hash);

        // Cover the beginning, middle and end with non-overlapping reads. Even
        // for small files the total is less than the length of the video.
        let length = (identity.length / 4).min(SAMPLE_BYTES as u64);
        if length > 0 {
            let mut sample = [0; SAMPLE_BYTES];
            let sample = &mut sample[..length as usize];
            for offset in [0, (identity.length - length) / 2, identity.length - length] {
                video.seek(SeekFrom::Start(offset))?;
                video.read_exact(sample)?;
                hash.update(&*sample);
            }
        }
        ensure!(
            identity == FileIdentity::read(&video.metadata()?)?
                && identity == FileIdentity::read(&canonical_path.metadata()?)?,
            "動画が開いている途中で変更されました"
        );

        let mut key = String::with_capacity(64);
        for byte in hash.finalize() {
            write!(&mut key, "{byte:02x}").expect("writing to String cannot fail");
        }
        Ok(Self(key))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Eq, PartialEq)]
struct FileIdentity {
    length: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl FileIdentity {
    fn read(metadata: &Metadata) -> Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;

        ensure!(metadata.is_file(), "動画ファイルを指定してください");
        Ok(Self {
            length: metadata.len(),
            modified: metadata.modified()?,
            created: metadata.created().ok(),
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    fn hash_into(&self, hash: &mut Sha256) {
        hash.update(self.length.to_le_bytes());
        for time in [Some(self.modified), self.created] {
            let Some(time) = time else {
                hash.update([0]);
                continue;
            };
            let (sign, elapsed) = match time.duration_since(UNIX_EPOCH) {
                Ok(elapsed) => (1, elapsed),
                Err(error) => (2, error.duration()),
            };
            hash.update([sign]);
            hash.update(elapsed.as_nanos().to_le_bytes());
        }
        // Device/inode numbers can be reassigned across NAS mounts; changing
        // permissions updates ctime. They only guard the in-progress read.
    }
}

pub(crate) struct Autosave {
    directory: PathBuf,
}

#[derive(Deserialize, Serialize)]
struct StoredSession<S> {
    key: VideoKey,
    revision: String,
    session: S,
}

pub(crate) struct SavedSession {
    pub(crate) revision: String,
    pub(crate) session: Session,
}

#[derive(Default, Serialize)]
pub(crate) struct Deletion {
    pub(crate) deleted: usize,
    pub(crate) failed: usize,
}

impl Autosave {
    pub(crate) fn new(app_local_data_dir: PathBuf) -> Self {
        Self {
            directory: app_local_data_dir.join("autosaves"),
        }
    }

    fn path(&self, key: &VideoKey) -> PathBuf {
        self.directory.join(format!("{}.json", key.as_str()))
    }

    fn lock(&self) -> Result<File> {
        let path = self.directory.with_file_name("autosaves.lock");
        let parent = path
            .parent()
            .context("自動保存先のフォルダーがありません")?;
        fs::create_dir_all(parent).context("自動保存先のフォルダーを作成できません")?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .context("自動保存のロックファイルを開けません")?;
        lock.lock().context("自動保存をロックできません")?;
        Ok(lock)
    }

    fn directory_exists(&self) -> Result<bool> {
        match fs::symlink_metadata(&self.directory) {
            Ok(metadata) => {
                ensure!(metadata.is_dir(), "自動保存先のフォルダーが無効です");
                Ok(true)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).context("自動保存先のフォルダーを確認できません"),
        }
    }

    pub(crate) fn load(&self, key: &VideoKey, duration: f64) -> Result<Option<SavedSession>> {
        if !self.directory_exists()? {
            return Ok(None);
        }
        let path = self.path(key);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => ensure!(metadata.is_file(), "自動保存ファイルが無効です"),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("自動保存ファイルを確認できません"),
        }
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("自動保存ファイルを開けません"),
        };
        let saved: StoredSession<Session> = serde_json::from_reader(BufReader::new(file))
            .context("自動保存ファイルの形式が無効です")?;
        ensure!(
            saved.key == *key,
            "自動保存ファイルが別の動画を参照しています"
        );
        ensure!(
            Uuid::try_parse(&saved.revision).is_ok(),
            "自動保存ファイルの版識別子が無効です"
        );
        saved.session.validate(duration)?;
        Ok(Some(SavedSession {
            revision: saved.revision,
            session: saved.session,
        }))
    }

    pub(crate) fn save(
        &self,
        key: &VideoKey,
        duration: f64,
        session: &Session,
        expected_revision: Option<&str>,
    ) -> Result<String> {
        session.validate(duration)?;
        let _lock = self.lock()?;
        // Preserve invalid data for recovery and reject a stale save after a
        // different process replaces or deletes the last loaded snapshot.
        let existing = self.load(key, duration)?;
        let current_revision = existing.as_ref().map(|saved| saved.revision.as_str());
        ensure!(
            expected_revision == current_revision,
            "別のアプリ画面で自動保存データが更新または削除されました"
        );
        fs::create_dir_all(&self.directory).context("自動保存先のフォルダーを作成できません")?;
        let temp = tempfile::NamedTempFile::new_in(&self.directory)
            .context("自動保存用の一時ファイルを作成できません")?;
        let saved = StoredSession {
            key: key.clone(),
            revision: Uuid::new_v4().simple().to_string(),
            session,
        };
        let mut writer = BufWriter::new(temp);
        serde_json::to_writer(&mut writer, &saved).context("自動保存データを書き込めません")?;
        let temp = writer
            .into_inner()
            .map_err(|error| error.into_error())
            .context("自動保存データを書き込めません")?;
        temp.as_file()
            .sync_all()
            .context("自動保存データを書き込めません")?;
        temp.persist(self.path(key))
            .map_err(|error| error.error)
            .context("自動保存ファイルを更新できません")?;
        Ok(saved.revision)
    }

    pub(crate) fn delete(&self, keep: Option<&VideoKey>) -> Result<Deletion> {
        let mut result = Deletion::default();
        if !self.directory_exists()? {
            return Ok(result);
        }
        let _lock = self.lock()?;
        let entries = fs::read_dir(&self.directory).context("自動保存先の一覧を取得できません")?;
        for entry in entries {
            let Ok(entry) = entry else {
                result.failed += 1;
                continue;
            };
            let name = entry.file_name();
            let Some(key) = name.to_str().and_then(autosave_key) else {
                continue;
            };
            if keep.is_some_and(|keep| keep.as_str() == key) {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if !kind.is_file() => (),
                Ok(_) if fs::remove_file(entry.path()).is_ok() => result.deleted += 1,
                _ => result.failed += 1,
            }
        }
        Ok(result)
    }
}

fn autosave_key(name: &str) -> Option<&str> {
    let key = name.strip_suffix(".json")?;
    (key.len() == 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session(game: &str, position: f64) -> Session {
        serde_json::from_value(json!({
            "version": 1,
            "game": game,
            "position": position,
            "markers": [
                {"id": "first", "start": 30.25, "seen": 31.0, "heading": "開始", "reviewed": true},
                {"id": "second", "start": 3700.5, "seen": null, "heading": "追加", "reviewed": false}
            ]
        }))
        .unwrap()
    }

    fn assert_saved(store: &Autosave, key: &VideoKey, expected: &Session) {
        let restored = store.load(key, 4000.0).unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(restored.session).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }

    fn key(path: &Path) -> VideoKey {
        VideoKey::read(path, &mut File::open(path).unwrap()).unwrap()
    }

    fn video(dir: &Path, data: &[u8]) -> PathBuf {
        fs::create_dir(dir).unwrap();
        let path = dir.join("recording.mp4");
        fs::write(&path, data).unwrap();
        path.canonicalize().unwrap()
    }

    #[test]
    fn saves_each_video_independently_and_replaces_only_its_own_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let first_video = video(&root.path().join("first"), b"test recording");
        let second_video = video(&root.path().join("second"), b"test recording");
        let first = key(&first_video);
        let second = key(&second_video);
        let data = root.path().join("local-data");
        let store = Autosave::new(data.clone());
        let previous = session("ゲーム A", 3700.55);
        let current = session("ゲーム A 改訂版", 3831.75);
        let other = session("ゲーム B", 12.0);

        assert_ne!(first, second);
        assert!(store.load(&first, 4000.0).unwrap().is_none());
        let revision = store.save(&first, 4000.0, &previous, None).unwrap();
        store.save(&second, 4000.0, &other, None).unwrap();
        store
            .save(&first, 4000.0, &current, Some(&revision))
            .unwrap();

        let reopened_store = Autosave::new(data);
        let reopened_key = key(&first_video);
        assert_saved(&reopened_store, &reopened_key, &current);
        assert_saved(&reopened_store, &second, &other);
        assert_eq!(fs::read_dir(reopened_store.directory).unwrap().count(), 2);

        let replacement = root.path().join("replacement");
        fs::write(&replacement, b"new  recording").unwrap();
        let original_modified = first_video.metadata().unwrap().modified().unwrap();
        File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(original_modified)
            .unwrap();
        fs::rename(replacement, &first_video).unwrap();
        let replaced_key = key(&first_video);
        assert_ne!(replaced_key, reopened_key);
        assert!(store.load(&replaced_key, 4000.0).unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_pinned_video_when_its_path_has_been_replaced() {
        let root = tempfile::tempdir().unwrap();
        let original = video(&root.path().join("recordings"), b"first recording");
        let mut pinned = File::open(&original).unwrap();
        let original_key = VideoKey::read(&original, &mut pinned).unwrap();
        let replacement = root.path().join("replacement");
        fs::write(&replacement, b"a different recording").unwrap();
        fs::rename(replacement, &original).unwrap();

        assert!(VideoKey::read(&original, &mut pinned).is_err());
        assert_ne!(key(&original), original_key);
    }

    #[test]
    fn preserves_previous_good_data_on_error_and_refuses_to_overwrite_corruption() {
        let root = tempfile::tempdir().unwrap();
        let key = key(&video(&root.path().join("recordings"), b"video"));
        let store = Autosave::new(root.path().join("local-data"));
        let saved = session("ゲーム A", 0.0);
        let revision = store.save(&key, 4000.0, &saved, None).unwrap();

        assert!(
            store
                .save(&key, 4000.0, &session("", 5000.0), Some(&revision))
                .is_err()
        );
        assert_saved(&store, &key, &saved);

        let malformed = b"{\"key\":".as_slice();
        let out_of_range = serde_json::to_vec(&StoredSession {
            key: key.clone(),
            revision: revision.clone(),
            session: session("無効", 5000.0),
        })
        .unwrap();
        let wrong_key = serde_json::to_vec(&StoredSession {
            key: VideoKey("0".repeat(64)),
            revision: revision.clone(),
            session: &saved,
        })
        .unwrap();
        for corrupted in [malformed, &out_of_range, &wrong_key] {
            fs::write(store.path(&key), corrupted).unwrap();
            assert!(store.load(&key, 4000.0).is_err());
            assert!(store.save(&key, 4000.0, &saved, Some(&revision)).is_err());
            assert_eq!(fs::read(store.path(&key)).unwrap(), corrupted);
        }
    }

    #[test]
    fn rejects_stale_saves_after_another_instance_writes_or_deletes() {
        let root = tempfile::tempdir().unwrap();
        let key = key(&video(&root.path().join("recordings"), b"video"));
        let data = root.path().join("local-data");
        let first = Autosave::new(data.clone());
        let second = Autosave::new(data);
        let edits = session("ゲーム A", 43.3);
        let newer_edits = session("ゲーム B", 123.4);
        let revision = first.save(&key, 4000.0, &edits, None).unwrap();
        assert!(second.save(&key, 4000.0, &edits, None).is_err());
        let loaded = second.load(&key, 4000.0).unwrap().unwrap();
        assert_eq!(loaded.revision, revision);
        let newer_revision = first
            .save(&key, 4000.0, &newer_edits, Some(&revision))
            .unwrap();

        assert!(
            second
                .save(&key, 4000.0, &edits, Some(&loaded.revision))
                .is_err()
        );
        assert_saved(&second, &key, &newer_edits);
        assert_eq!(second.delete(None).unwrap().deleted, 1);
        assert!(
            first
                .save(&key, 4000.0, &newer_edits, Some(&newer_revision))
                .is_err()
        );
        assert!(first.load(&key, 4000.0).unwrap().is_none());
    }

    #[test]
    fn deletion_preserves_current_and_ignores_non_autosave_entries() {
        let root = tempfile::tempdir().unwrap();
        let first = key(&video(&root.path().join("first"), b"video A"));
        let second = key(&video(&root.path().join("second"), b"video B"));
        let store = Autosave::new(root.path().to_path_buf());
        let lock = root.path().join("autosaves.lock");
        assert_eq!(store.delete(None).unwrap().deleted, 0);
        assert!(!store.directory.exists());
        assert!(!lock.exists());
        let saved = session("ゲーム A", 30.0);
        store.save(&first, 4000.0, &saved, None).unwrap();
        store.save(&second, 4000.0, &saved, None).unwrap();
        fs::write(store.path(&second), "corrupt auto-save").unwrap();
        let manual = store.directory.join("確認作業.json");
        let settings = root.path().join("settings.json");
        fs::write(&manual, "manual session").unwrap();
        fs::write(&settings, "settings").unwrap();
        let directory = store.directory.join(format!("{}.json", "e".repeat(64)));
        fs::create_dir(&directory).unwrap();

        let result = store.delete(Some(&first)).unwrap();
        assert_eq!((result.deleted, result.failed), (1, 0));
        assert_saved(&store, &first, &saved);
        assert!(store.load(&second, 4000.0).unwrap().is_none());
        assert_eq!(store.delete(Some(&first)).unwrap().deleted, 0);

        let result = store.delete(None).unwrap();
        assert_eq!((result.deleted, result.failed), (1, 0));
        assert!(store.load(&first, 4000.0).unwrap().is_none());
        assert_eq!(fs::read_to_string(manual).unwrap(), "manual session");
        assert_eq!(fs::read_to_string(settings).unwrap(), "settings");
        assert!(directory.is_dir());
        assert!(lock.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn only_writes_under_app_data_for_a_read_only_video() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let video = video(&root.path().join("read-only"), b"test recording");
        let media_dir = video.parent().unwrap();
        let key_before = key(&video);
        fs::set_permissions(media_dir, fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(&video, fs::Permissions::from_mode(0o444)).unwrap();
        let key = key(&video);
        assert_eq!(key, key_before);
        let store = Autosave::new(root.path().join("local-data"));
        let saved = session("ゲーム A", 30.0);
        let saved_result = store.save(&key, 4000.0, &saved, None);
        fs::set_permissions(media_dir, fs::Permissions::from_mode(0o755)).unwrap();

        saved_result.unwrap();
        assert_saved(&store, &key, &saved);
        assert_eq!(fs::read(&video).unwrap(), b"test recording");
        assert_eq!(fs::read_dir(media_dir).unwrap().count(), 1);
    }
}
