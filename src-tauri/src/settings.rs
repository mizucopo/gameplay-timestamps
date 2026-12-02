use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, anyhow, ensure};
use gameplay_timestamps::review::{
    game::{ModelOverrides, validate_model_url},
    video::VideoTools,
};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SettingField {
    FfmpegPath,
    FfprobePath,
    AnalysisBase,
    AnalysisModel,
    AnalysisKey,
    GeminiKey,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct FileSettings {
    ffmpeg_path: Option<PathBuf>,
    ffprobe_path: Option<PathBuf>,
    analysis_base: Option<String>,
    analysis_model: Option<String>,
}

impl FileSettings {
    fn video_tools(&self) -> VideoTools {
        VideoTools {
            ffmpeg: self.ffmpeg_path.clone(),
            ffprobe: self.ffprobe_path.clone(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    #[serde(flatten)]
    values: FileSettings,
    analysis_key_set: bool,
    gemini_key_set: bool,
    errors: BTreeMap<SettingField, String>,
}

#[derive(Default)]
struct KnownKeys {
    analysis: bool,
    gemini: bool,
}

pub struct Settings {
    path: PathBuf,
    service: String,
    // Serialize file edits, keyring access and operation snapshots.
    known_keys: Mutex<KnownKeys>,
}

impl Settings {
    pub fn new(config_dir: PathBuf, service: String) -> Self {
        Self {
            path: config_dir.join("settings.json"),
            service,
            known_keys: Mutex::default(),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, KnownKeys>> {
        self.known_keys
            .lock()
            .map_err(|_| anyhow!("設定にアクセスできません"))
    }

    fn file(&self) -> Result<FileSettings> {
        match fs::read(&self.path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|_| anyhow!("設定ファイルの形式が無効です"))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(FileSettings::default()),
            Err(error) => Err(error).context("設定ファイルを読み取れません"),
        }
    }

    pub fn read(&self) -> Result<SettingsView> {
        let mut known = self.lock()?;
        let known = &mut *known;
        let values = self.file()?;
        let mut errors = BTreeMap::new();
        for (key, field, present) in [
            (
                SecureKey::Analysis,
                SettingField::AnalysisKey,
                &mut known.analysis,
            ),
            (
                SecureKey::Gemini,
                SettingField::GeminiKey,
                &mut known.gemini,
            ),
        ] {
            if let Err(error) = key.read(&self.service, &key.guard_path(&self.path), present) {
                errors.insert(field, keyring_error(error).to_string());
            }
        }
        Ok(SettingsView {
            values,
            analysis_key_set: known.analysis,
            gemini_key_set: known.gemini,
            errors,
        })
    }

    pub fn set(&self, field: SettingField, value: Option<String>) -> Result<()> {
        let mut known = self.lock()?;
        let value = value.as_deref().filter(|value| !value.trim().is_empty());
        match field {
            SettingField::AnalysisKey => {
                return SecureKey::Analysis.write(
                    &self.service,
                    &self.path,
                    value,
                    &mut known.analysis,
                );
            }
            SettingField::GeminiKey => {
                return SecureKey::Gemini.write(
                    &self.service,
                    &self.path,
                    value,
                    &mut known.gemini,
                );
            }
            _ => {}
        }
        let mut settings = self.file()?;
        match field {
            SettingField::FfmpegPath => {
                settings.ffmpeg_path = value
                    .map(|path| tool_path(path, "FFmpeg", "ffprobe"))
                    .transpose()?;
            }
            SettingField::FfprobePath => {
                settings.ffprobe_path = value
                    .map(|path| tool_path(path, "ffprobe", "ffmpeg"))
                    .transpose()?;
            }
            SettingField::AnalysisBase => {
                settings.analysis_base = value
                    .map(str::trim)
                    .map(|url| {
                        validate_model_url(url)?;
                        Ok::<_, anyhow::Error>(url.to_owned())
                    })
                    .transpose()?;
            }
            SettingField::AnalysisModel => {
                let value = value.map(str::trim);
                ensure!(
                    value.is_none_or(|value| !value.chars().any(char::is_control)),
                    "モデル名に制御文字は使用できません"
                );
                settings.analysis_model = value.map(str::to_owned);
            }
            SettingField::AnalysisKey | SettingField::GeminiKey => unreachable!(),
        }
        let config_dir = self.path.parent().context("設定フォルダを取得できません")?;
        fs::create_dir_all(config_dir).context("設定フォルダを作成できません")?;
        let mut temp = NamedTempFile::new_in(config_dir).context("設定ファイルを作成できません")?;
        serde_json::to_writer_pretty(&mut temp, &settings).context("設定を書き込めません")?;
        temp.as_file().sync_all().context("設定を書き込めません")?;
        temp.persist(&self.path)
            .map_err(|error| error.error)
            .context("設定を保存できません")?;
        Ok(())
    }

    pub fn video_tools(&self) -> Result<VideoTools> {
        let _guard = self.lock()?;
        Ok(self.file()?.video_tools())
    }

    pub fn analysis(&self) -> Result<(VideoTools, ModelOverrides)> {
        let mut known = self.lock()?;
        let settings = self.file()?;
        let api_key =
            SecureKey::Analysis.for_operation(&self.service, &self.path, &mut known.analysis)?;
        Ok((
            settings.video_tools(),
            ModelOverrides {
                api_base: settings.analysis_base,
                model: settings.analysis_model,
                api_key,
            },
        ))
    }

    pub fn thumbnail(&self) -> Result<(VideoTools, Option<String>)> {
        let mut known = self.lock()?;
        let tools = self.file()?.video_tools();
        let key = SecureKey::Gemini.for_operation(&self.service, &self.path, &mut known.gemini)?;
        Ok((tools, key))
    }
}

fn tool_path(value: &str, name: &str, other: &str) -> Result<PathBuf> {
    let path = Path::new(value);
    ensure!(
        path.is_absolute(),
        "実行ファイルを絶対パスで指定してください"
    );
    ensure!(
        !path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case(other)),
        "{name} の実行ファイルを指定してください"
    );
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        ensure!(
            matches!(
                path.components().next(),
                Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            ),
            "ドライブ文字から始まる実行ファイルのパスを指定してください"
        );
        ensure!(
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("exe")),
            "拡張子が .exe の実行ファイルを指定してください"
        );
    }
    let metadata = path
        .metadata()
        .context("指定した実行ファイルを確認できません")?;
    ensure!(metadata.is_file(), "実行ファイルを指定してください");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o111 != 0,
            "指定したファイルに実行権限がありません"
        );
    }
    Ok(path.to_path_buf())
}

#[derive(Clone, Copy)]
enum SecureKey {
    Analysis,
    Gemini,
}

impl SecureKey {
    fn account(self) -> &'static str {
        match self {
            Self::Analysis => "analysis-api-key",
            Self::Gemini => "gemini-api-key",
        }
    }

    fn guard_path(self, settings_path: &Path) -> PathBuf {
        settings_path.with_file_name(format!("{}.configured", self.account()))
    }

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    fn entry(self, service: &str) -> keyring::Result<keyring::Entry> {
        keyring::Entry::new(service, self.account())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    fn entry(self, _service: &str) -> keyring::Result<keyring::Entry> {
        Err(keyring::Error::NoStorageAccess(Box::new(
            std::io::Error::from(ErrorKind::Unsupported),
        )))
    }

    fn read(
        self,
        service: &str,
        guard: &Path,
        present: &mut bool,
    ) -> keyring::Result<Option<String>> {
        record_key_read(
            self.entry(service).and_then(|entry| entry.get_password()),
            guard,
            present,
        )
    }

    fn for_operation(
        self,
        service: &str,
        settings_path: &Path,
        present: &mut bool,
    ) -> Result<Option<String>> {
        let guard = self.guard_path(settings_path);
        let result = self.read(service, &guard, present);
        key_for_operation(result, &guard, *present)
    }

    fn write(
        self,
        service: &str,
        settings_path: &Path,
        value: Option<&str>,
        present: &mut bool,
    ) -> Result<()> {
        let value = value.map(str::trim);
        if let Some(key) = value {
            let limit = match self {
                Self::Analysis => 1024,
                Self::Gemini => 512,
            };
            ensure!(
                key.len() <= limit && key.bytes().all(|byte| byte.is_ascii_graphic()),
                "API キーの形式が無効です"
            );
        }
        let entry = self.entry(service).map_err(keyring_error)?;
        let guard = self.guard_path(settings_path);
        write_guarded_key(&guard, value.is_some(), || match value {
            Some(key) => entry.set_password(key),
            None => match entry.delete_credential() {
                Err(keyring::Error::NoEntry) => Ok(()),
                result => result,
            },
        })?;
        *present = value.is_some();
        Ok(())
    }
}

fn record_key_read(
    result: keyring::Result<String>,
    guard: &Path,
    present: &mut bool,
) -> keyring::Result<Option<String>> {
    match result {
        Ok(key) => {
            *present = true;
            Ok(Some(key))
        }
        Err(keyring::Error::NoEntry) => {
            *present = false;
            Ok(None)
        }
        Err(error) => {
            *present |= guard.is_file();
            Err(error)
        }
    }
}

fn key_for_operation(
    result: keyring::Result<Option<String>>,
    guard: &Path,
    present: bool,
) -> Result<Option<String>> {
    // Keep environment-only setups working on Linux without Secret Service.
    if matches!(
        &result,
        Err(keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_))
    ) && !present
        && !guard
            .try_exists()
            .context("API キーの設定状態を確認できません")?
    {
        return Ok(None);
    }
    result.map_err(keyring_error)
}

fn write_guarded_key(
    guard: &Path,
    setting: bool,
    write: impl FnOnce() -> keyring::Result<()>,
) -> Result<()> {
    // Record only presence, before writing the value to the OS credential store.
    let created = if setting {
        let config_dir = guard.parent().context("設定フォルダを取得できません")?;
        fs::create_dir_all(config_dir).context("設定フォルダを作成できません")?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(guard)
        {
            Ok(file) => {
                if let Err(error) = file.sync_all() {
                    drop(file);
                    let _ = fs::remove_file(guard);
                    return Err(error).context("API キーの設定状態を保存できません");
                }
                true
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                ensure!(guard.is_file(), "API キーの設定状態を保存できません");
                false
            }
            Err(error) => return Err(error).context("API キーの設定状態を保存できません"),
        }
    } else {
        false
    };
    let result = write();
    if (created && result.is_err()) || (!setting && result.is_ok()) {
        let _ = fs::remove_file(guard);
    }
    result.map_err(keyring_error)
}

fn keyring_error(error: keyring::Error) -> anyhow::Error {
    // Some keyring errors carry raw credential bytes or platform details.
    let message = match error {
        keyring::Error::NoStorageAccess(_) => {
            "OS の認証情報保管にアクセスできません。ロックやアクセス権を確認してください"
        }
        keyring::Error::BadEncoding(_) => "OS に保存された API キーの文字形式が無効です",
        keyring::Error::Ambiguous(_) => "OS の認証情報保管に同じ API キー設定が複数あります",
        keyring::Error::TooLong(_, _) | keyring::Error::Invalid(_, _) => "API キーの形式が無効です",
        _ => "OS の認証情報保管を利用できません",
    };
    anyhow!(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_settings(dir: &Path) -> Settings {
        Settings::new(dir.into(), "dev.mizu.gameplay-timestamps.test".into())
    }

    #[test]
    fn valid_settings_survive_restart_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let settings = test_settings(dir.path());
        settings
            .set(SettingField::FfmpegPath, Some(exe.to_str().unwrap().into()))
            .unwrap();
        settings
            .set(
                SettingField::AnalysisBase,
                Some("http://localhost:8000/v1".into()),
            )
            .unwrap();
        settings
            .set(SettingField::AnalysisModel, Some("game-model".into()))
            .unwrap();
        let restarted = test_settings(dir.path());
        assert_eq!(restarted.video_tools().unwrap().ffmpeg.as_ref(), Some(&exe));
        assert_eq!(restarted.video_tools().unwrap().ffprobe, None);
        let initial = restarted.file().unwrap();
        assert_eq!(
            initial.analysis_base.as_deref(),
            Some("http://localhost:8000/v1")
        );
        assert_eq!(initial.analysis_model.as_deref(), Some("game-model"));
        restarted
            .set(
                SettingField::FfprobePath,
                Some(exe.to_str().unwrap().into()),
            )
            .unwrap();
        restarted
            .set(SettingField::FfmpegPath, Some("  ".into()))
            .unwrap();
        restarted.set(SettingField::AnalysisBase, None).unwrap();
        let tools = restarted.video_tools().unwrap();
        assert_eq!(tools.ffmpeg, None);
        assert_eq!(tools.ffprobe.as_ref(), Some(&exe));
        let cleared = restarted.file().unwrap();
        assert_eq!(cleared.analysis_base, None);
        assert_eq!(cleared.analysis_model.as_deref(), Some("game-model"));
    }

    #[test]
    fn invalid_input_leaves_last_saved_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let settings = test_settings(dir.path());
        settings
            .set(
                SettingField::AnalysisBase,
                Some("http://localhost:8000/v1".into()),
            )
            .unwrap();
        let saved = fs::read(&settings.path).unwrap();
        for (field, invalid) in [
            (SettingField::AnalysisBase, "https://example.com/v1"),
            (SettingField::FfmpegPath, "relative/ffmpeg"),
            (SettingField::FfprobePath, dir.path().to_str().unwrap()),
            (SettingField::AnalysisModel, "invalid\0model"),
            (SettingField::AnalysisKey, "invalid\nkey"),
            (SettingField::GeminiKey, "invalid key"),
        ] {
            assert!(settings.set(field, Some(invalid.into())).is_err());
            assert_eq!(saved, fs::read(&settings.path).unwrap());
        }
    }

    fn locked_keyring() -> keyring::Error {
        keyring::Error::NoStorageAccess(Box::new(std::io::Error::from(ErrorKind::PermissionDenied)))
    }

    #[test]
    fn credential_guard_prevents_environment_fallback_when_the_store_is_locked() {
        let dir = tempfile::tempdir().unwrap();
        let settings = test_settings(dir.path());
        let analysis = SecureKey::Analysis.guard_path(&settings.path);
        let gemini = SecureKey::Gemini.guard_path(&settings.path);
        assert!(
            key_for_operation(Err(locked_keyring()), &analysis, false)
                .unwrap()
                .is_none()
        );

        write_guarded_key(&analysis, true, || Ok(())).unwrap();
        assert!(fs::read(&analysis).unwrap().is_empty());
        let mut restarted_known = false;
        let locked = record_key_read(Err(locked_keyring()), &analysis, &mut restarted_known);
        assert!(restarted_known);
        assert!(key_for_operation(locked, &analysis, restarted_known).is_err());
        assert!(
            key_for_operation(Err(locked_keyring()), &gemini, false)
                .unwrap()
                .is_none()
        );

        let missing = record_key_read(
            Err(keyring::Error::NoEntry),
            &analysis,
            &mut restarted_known,
        );
        assert!(!restarted_known);
        assert!(
            key_for_operation(missing, &analysis, restarted_known)
                .unwrap()
                .is_none()
        );
        write_guarded_key(&analysis, false, || Ok(())).unwrap();
        assert!(
            key_for_operation(Err(locked_keyring()), &analysis, false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn credential_failure_leaves_the_previous_presence_intact() {
        let dir = tempfile::tempdir().unwrap();
        let settings = test_settings(dir.path());
        let guard = SecureKey::Analysis.guard_path(&settings.path);
        let first_write = write_guarded_key(&guard, true, || {
            assert!(guard.is_file());
            Err(locked_keyring())
        });
        assert!(first_write.is_err());
        assert!(!guard.exists());

        write_guarded_key(&guard, true, || Ok(())).unwrap();
        for setting in [true, false] {
            assert!(write_guarded_key(&guard, setting, || Err(locked_keyring())).is_err());
            assert!(guard.is_file());
        }
    }

    #[test]
    fn rejects_the_other_tool_name_and_allows_custom_executable_names() {
        let dir = tempfile::tempdir().unwrap();
        let wrapper = dir.path().join("custom-ffmpeg.exe");
        let wrong_tool = dir.path().join("FFPROBE.exe");
        fs::write(&wrapper, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::copy(&wrapper, &wrong_tool).unwrap();
        assert_eq!(
            tool_path(wrapper.to_str().unwrap(), "FFmpeg", "ffprobe").unwrap(),
            wrapper
        );
        let rejected = tool_path(wrong_tool.to_str().unwrap(), "FFmpeg", "ffprobe").unwrap_err();
        assert_eq!(
            rejected.to_string(),
            "FFmpeg の実行ファイルを指定してください"
        );
    }

    #[test]
    #[cfg(windows)]
    fn unc_tool_path_is_rejected_before_filesystem_access() {
        let error = tool_path(r"\\invalid-host\share\ffmpeg.exe", "FFmpeg", "ffprobe").unwrap_err();
        assert_eq!(
            error.to_string(),
            "ドライブ文字から始まる実行ファイルのパスを指定してください"
        );
    }
}
