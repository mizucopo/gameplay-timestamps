use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::credentials::{Backend, Field, Layout, OsBackend, Store, lock_path};
use anyhow::{Context, Result, anyhow, ensure};
use gameplay_timestamps::review::{
    SearchSettings,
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
    GpuAssist,
    AnalysisBase,
    AnalysisModel,
    AnalysisKey,
    GeminiKey,
    BraveKey,
    TavilyKey,
    SearchCommand,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct FileSettings {
    ffmpeg_path: Option<PathBuf>,
    ffprobe_path: Option<PathBuf>,
    // Only user choices belong here. A missing value requests a fresh check.
    gpu_assist: Option<bool>,
    analysis_base: Option<String>,
    analysis_model: Option<String>,
    search_command: Option<PathBuf>,
}

impl FileSettings {
    fn model(&self, api_key: Option<String>) -> ModelOverrides {
        ModelOverrides {
            api_base: self.analysis_base.clone(),
            model: self.analysis_model.clone(),
            api_key,
        }
    }

    fn video_tools(&self) -> VideoTools {
        VideoTools {
            ffmpeg: self.ffmpeg_path.clone(),
            ffprobe: self.ffprobe_path.clone(),
        }
    }

    fn search(
        &self,
        known: &mut KnownKeys,
        mut read: impl FnMut(Field, &mut bool) -> Result<Option<String>>,
    ) -> Result<SearchSettings> {
        let mut search = SearchSettings::default();
        if let Some(key) = read(Field::Brave, &mut known.brave)? {
            search.brave_key = Some(key);
        } else if let Some(key) = read(Field::Tavily, &mut known.tavily)? {
            search.tavily_key = Some(key);
        } else if let Some(path) = &self.search_command {
            search.command = Some(executable_path(path)?);
        }
        Ok(search)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    #[serde(flatten)]
    values: FileSettings,
    analysis_key_set: bool,
    gemini_key_set: bool,
    brave_key_set: bool,
    tavily_key_set: bool,
    errors: BTreeMap<SettingField, String>,
}

#[derive(Default)]
struct KnownKeys {
    analysis: bool,
    gemini: bool,
    brave: bool,
    tavily: bool,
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
        let lock = match lock_path(&self.service) {
            Ok(path) => path,
            Err(error) => {
                // A missing credential directory must not disable local tool settings.
                let message = keyring_error(error).to_string();
                return self.read_fields(|_| Err(message.clone()));
            }
        };
        self.read_with_backend(
            OsBackend {
                service: &self.service,
            },
            lock,
            credential_layout(),
        )
    }

    /// Exercise the same settings read with an injected isolated store.
    pub fn read_with_backend<B: Backend>(
        &self,
        backend: B,
        lock: PathBuf,
        layout: Layout,
    ) -> Result<SettingsView> {
        let store = Store::new(backend, lock, layout);
        let mut read = store.reader();
        let mut group_error: Option<String> = None;
        self.read_fields(|key| {
            // A denied read of one OS item should not prompt again for each key.
            if let Some(error) = &group_error {
                return Err(error.clone());
            }
            read(key).map_err(|error| {
                let message = keyring_error(error).to_string();
                if matches!(layout, Layout::Grouped) {
                    group_error = Some(message.clone());
                }
                message
            })
        })
    }

    fn read_fields(
        &self,
        mut read: impl FnMut(Field) -> Result<Option<String>, String>,
    ) -> Result<SettingsView> {
        let mut known = self.lock()?;
        let known = &mut *known;
        let values = self.file()?;
        let mut errors = BTreeMap::new();
        for (key, field, present) in [
            (
                Field::Analysis,
                SettingField::AnalysisKey,
                &mut known.analysis,
            ),
            (Field::Gemini, SettingField::GeminiKey, &mut known.gemini),
            (Field::Brave, SettingField::BraveKey, &mut known.brave),
            (Field::Tavily, SettingField::TavilyKey, &mut known.tavily),
        ] {
            if let Err(error) = record_key_read(read(key), &key.guard_path(&self.path), present) {
                errors.insert(field, error);
            }
        }
        Ok(SettingsView {
            values,
            analysis_key_set: known.analysis,
            gemini_key_set: known.gemini,
            brave_key_set: known.brave,
            tavily_key_set: known.tavily,
            errors,
        })
    }

    pub fn set(&self, field: SettingField, value: Option<String>) -> Result<()> {
        let mut known = self.lock()?;
        let value = value.as_deref().filter(|value| !value.trim().is_empty());
        let key = match field {
            SettingField::AnalysisKey => Some((Field::Analysis, &mut known.analysis)),
            SettingField::GeminiKey => Some((Field::Gemini, &mut known.gemini)),
            SettingField::BraveKey => Some((Field::Brave, &mut known.brave)),
            SettingField::TavilyKey => Some((Field::Tavily, &mut known.tavily)),
            _ => None,
        };
        if let Some((key, present)) = key {
            return key.write(&self.service, &self.path, value, present);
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
            SettingField::GpuAssist => {
                settings.gpu_assist = value
                    .map(str::parse)
                    .transpose()
                    .context("GPU支援の設定が無効です")?;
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
            SettingField::SearchCommand => {
                settings.search_command = value.map(Path::new).map(executable_path).transpose()?;
            }
            SettingField::AnalysisKey
            | SettingField::GeminiKey
            | SettingField::BraveKey
            | SettingField::TavilyKey => unreachable!(),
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

    fn store(&self) -> Result<Store<OsBackend<'_>>> {
        Ok(Store::new(
            OsBackend {
                service: &self.service,
            },
            lock_path(&self.service).map_err(keyring_error)?,
            credential_layout(),
        ))
    }

    fn operation_keys<B: Backend>(
        &self,
        store: &Store<B>,
    ) -> impl FnMut(Field, &mut bool) -> Result<Option<String>> {
        let mut read = store.reader();
        let shared_guard = store.configured_path();
        move |key, present| {
            let guard = key.guard_path(&self.path);
            let result = record_key_read(read(key), &guard, present);
            key_for_operation(result, &guard, *present, &shared_guard)
        }
    }

    pub fn lookup(&self) -> Result<ModelOverrides> {
        let mut known = self.lock()?;
        let settings = self.file()?;
        let key = self.operation_keys(&self.store()?)(Field::Analysis, &mut known.analysis)?;
        Ok(settings.model(key))
    }

    pub fn analysis(&self) -> Result<(VideoTools, ModelOverrides, SearchSettings)> {
        let (tools, model, search, _) = self.analysis_with_gpu()?;
        Ok((tools, model, search))
    }

    pub(crate) fn analysis_with_gpu(
        &self,
    ) -> Result<(VideoTools, ModelOverrides, SearchSettings, Option<bool>)> {
        let store = self.store()?;
        let mut known = self.lock()?;
        let settings = self.file()?;
        let mut read = self.operation_keys(&store);
        let model = settings.model(read(Field::Analysis, &mut known.analysis)?);
        let search = settings.search(&mut known, read).unwrap_or_else(|error| {
            // Never send a query to a different provider when the selected key cannot be read.
            eprintln!("検索設定を読み取れないため、保存済みの辞書を使います: {error}");
            SearchSettings::default()
        });
        Ok((settings.video_tools(), model, search, settings.gpu_assist))
    }

    pub fn thumbnail(&self) -> Result<(VideoTools, Option<String>)> {
        let mut known = self.lock()?;
        let tools = self.file()?.video_tools();
        let key = self.operation_keys(&self.store()?)(Field::Gemini, &mut known.gemini)?;
        Ok((tools, key))
    }
}

fn tool_path(value: &str, name: &str, other: &str) -> Result<PathBuf> {
    let path = Path::new(value);
    ensure!(
        !path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case(other)),
        "{name} の実行ファイルを指定してください"
    );
    executable_path(path)
}

fn executable_path(path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute(),
        "実行ファイルを絶対パスで指定してください"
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

impl Field {
    fn guard_path(self, settings_path: &Path) -> PathBuf {
        settings_path.with_file_name(format!("{}.configured", self.account()))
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
                Self::Analysis | Self::Brave | Self::Tavily => 1024,
                Self::Gemini => 512,
            };
            ensure!(
                key.len() <= limit && key.bytes().all(|byte| byte.is_ascii_graphic()),
                "API キーの形式が無効です"
            );
        }
        let guard = self.guard_path(settings_path);
        write_guarded_key(&guard, value.is_some(), || {
            Store::new(
                OsBackend { service },
                lock_path(service)?,
                credential_layout(),
            )
            .set(self, value)
        })?;
        *present = value.is_some();
        Ok(())
    }
}

fn credential_layout() -> Layout {
    if cfg!(windows) {
        Layout::Windows
    } else {
        Layout::Grouped
    }
}

fn record_key_read<E>(
    result: Result<Option<String>, E>,
    guard: &Path,
    present: &mut bool,
) -> Result<Option<String>, E> {
    match result {
        Ok(key) => {
            *present = key.is_some();
            Ok(key)
        }
        Err(error) => {
            *present |= guard.is_file();
            Err(error)
        }
    }
}

pub fn key_for_operation(
    result: keyring::Result<Option<String>>,
    guard: &Path,
    present: bool,
    shared_guard: &Path,
) -> Result<Option<String>> {
    let missing = match &result {
        Err(keyring::Error::PlatformFailure(error)) => missing_secret_service(error.as_ref()),
        _ => false,
    };
    key_for_operation_with(result, guard, present, shared_guard, missing)
}

fn key_for_operation_with(
    result: keyring::Result<Option<String>>,
    guard: &Path,
    present: bool,
    shared_guard: &Path,
    missing_service: bool,
) -> Result<Option<String>> {
    if missing_service
        && !present
        && !guard
            .try_exists()
            .context("API キーの設定状態を確認できません")?
        && !shared_guard
            .try_exists()
            .context("API キーの設定状態を確認できません")?
    {
        return Ok(None);
    }
    result.map_err(keyring_error)
}

#[cfg(target_os = "linux")]
fn missing_secret_service(error: &(dyn std::error::Error + 'static)) -> bool {
    fn missing_fdo(error: &zbus::fdo::Error) -> bool {
        matches!(
            error,
            zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_)
        )
    }
    match error.downcast_ref::<secret_service::Error>() {
        Some(secret_service::Error::Zbus(zbus::Error::MethodError(name, _, _))) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.NameHasNoOwner"
        ),
        Some(secret_service::Error::Zbus(zbus::Error::FDO(error))) => missing_fdo(error),
        Some(secret_service::Error::ZbusFdo(error)) => missing_fdo(error),
        _ => false,
    }
}

#[cfg(not(target_os = "linux"))]
fn missing_secret_service(_error: &(dyn std::error::Error + 'static)) -> bool {
    false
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
        keyring::Error::TooLong(_, _) => "OS の認証情報保管に保存するデータが大きすぎます",
        keyring::Error::Invalid(ref name, _) if name == "credentials" => {
            "API キーの保存状態を確認できません。保存先の状態を確認して再試行してください"
        }
        keyring::Error::Invalid(_, _) => "API キーの形式が無効です",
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
    fn gpu_preference_survives_restart_and_unrelated_edits_until_reset() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let settings = test_settings(dir.path());
        assert_eq!(settings.file()?.gpu_assist, None);
        fs::write(
            &settings.path,
            r#"{"gpuAssist":false,"analysisModel":"test"}"#,
        )?;
        settings.set(SettingField::FfmpegPath, None)?;
        assert_eq!(test_settings(dir.path()).file()?.gpu_assist, Some(false));
        for enabled in [true, false] {
            settings.set(SettingField::GpuAssist, Some(enabled.to_string()))?;
            assert!(
                settings
                    .set(SettingField::GpuAssist, Some("invalid".into()))
                    .is_err()
            );
            let saved = test_settings(dir.path()).file()?;
            assert_eq!(saved.gpu_assist, Some(enabled));
            assert_eq!(saved.analysis_model.as_deref(), Some("test"));
        }
        settings.set(SettingField::GpuAssist, Some(String::new()))?;
        assert_eq!(test_settings(dir.path()).file()?.gpu_assist, None);
        Ok(())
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
    fn search_uses_the_first_available_key_then_the_saved_command() {
        let dir = tempfile::tempdir().unwrap();
        let settings = test_settings(dir.path());
        let exe = std::env::current_exe().unwrap();
        settings
            .set(
                SettingField::SearchCommand,
                Some(exe.to_str().unwrap().into()),
            )
            .unwrap();
        let mut known = KnownKeys::default();
        let saved = test_settings(dir.path()).file().unwrap();
        let brave = saved
            .search(&mut known, |field, _| match field {
                Field::Brave => Ok(Some("brave".into())),
                _ => panic!("should not read another key"),
            })
            .unwrap();
        assert_eq!(brave.brave_key.as_deref(), Some("brave"));
        assert!(brave.command.is_none());
        let tavily = saved
            .search(&mut known, |field, _| match field {
                Field::Brave => Ok(None),
                Field::Tavily => Ok(Some("tavily".into())),
                _ => panic!("unexpected key"),
            })
            .unwrap();
        assert_eq!(tavily.tavily_key.as_deref(), Some("tavily"));
        assert!(
            saved
                .search(&mut known, |_, _| Err(keyring_error(locked_keyring())))
                .is_err()
        );
        let command = saved.search(&mut known, |_, _| Ok(None)).unwrap();
        assert_eq!(command.command.as_ref(), Some(&exe));
        settings.set(SettingField::SearchCommand, None).unwrap();
        let disabled = settings
            .file()
            .unwrap()
            .search(&mut known, |_, _| Ok(None))
            .unwrap();
        assert!(disabled.command.is_none());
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
            (SettingField::BraveKey, "invalid\r\nkey"),
            (SettingField::TavilyKey, "invalid key"),
            (SettingField::SearchCommand, "relative/search"),
            (SettingField::SearchCommand, dir.path().to_str().unwrap()),
        ] {
            assert!(settings.set(field, Some(invalid.into())).is_err());
            assert_eq!(saved, fs::read(&settings.path).unwrap());
        }
    }

    fn locked_keyring() -> keyring::Error {
        keyring::Error::NoStorageAccess(Box::new(std::io::Error::from(ErrorKind::PermissionDenied)))
    }

    #[test]
    fn credential_guard_preserves_presence_when_the_store_is_locked() {
        let dir = tempfile::tempdir().unwrap();
        let settings = test_settings(dir.path());
        let analysis = Field::Analysis.guard_path(&settings.path);
        let gemini = Field::Gemini.guard_path(&settings.path);
        let shared = dir.path().join("shared");
        assert!(key_for_operation(Err(locked_keyring()), &analysis, false, &shared).is_err());
        let platform_failure =
            keyring::Error::PlatformFailure(Box::new(std::io::Error::other("unavailable")));
        assert!(key_for_operation(Err(platform_failure), &analysis, false, &shared).is_err());

        write_guarded_key(&analysis, true, || Ok(())).unwrap();
        assert!(fs::read(&analysis).unwrap().is_empty());
        let mut restarted_known = false;
        let locked = record_key_read(Err(locked_keyring()), &analysis, &mut restarted_known);
        assert!(restarted_known);
        assert!(key_for_operation(locked, &analysis, restarted_known, &shared).is_err());
        assert!(key_for_operation(Err(locked_keyring()), &gemini, false, &shared).is_err());

        let missing = record_key_read(Ok(None), &analysis, &mut restarted_known);
        assert!(!restarted_known);
        assert!(
            key_for_operation(missing, &analysis, restarted_known, &shared)
                .unwrap()
                .is_none()
        );
        write_guarded_key(&analysis, false, || Ok(())).unwrap();
        assert!(key_for_operation(Err(locked_keyring()), &analysis, false, &shared).is_err());
    }

    #[test]
    fn missing_service_falls_back_only_without_any_configuration_record() {
        let directory = tempfile::tempdir().unwrap();
        let guard = directory.path().join("field");
        let shared = directory.path().join("shared");
        let failure = || {
            Err(keyring::Error::PlatformFailure(Box::new(
                std::io::Error::other("test missing service"),
            )))
        };
        assert!(
            key_for_operation_with(failure(), &guard, false, &shared, true)
                .unwrap()
                .is_none()
        );
        assert!(key_for_operation_with(failure(), &guard, false, &shared, false).is_err());
        assert!(key_for_operation_with(failure(), &guard, true, &shared, true).is_err());
        fs::write(&guard, "").unwrap();
        assert!(key_for_operation_with(failure(), &guard, false, &shared, true).is_err());
        fs::remove_file(&guard).unwrap();
        fs::write(&shared, "").unwrap();
        assert!(key_for_operation_with(failure(), &guard, false, &shared, true).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_accepts_only_the_structured_missing_service_errors() {
        let directory = tempfile::tempdir().unwrap();
        let guard = directory.path().join("field");
        let shared = directory.path().join("shared");
        let error = |error| {
            Err(keyring::Error::PlatformFailure(Box::new(
                secret_service::Error::ZbusFdo(error),
            )))
        };
        for missing in [
            zbus::fdo::Error::ServiceUnknown("not installed".into()),
            zbus::fdo::Error::NameHasNoOwner("not running".into()),
        ] {
            assert!(
                key_for_operation(error(missing), &guard, false, &shared)
                    .unwrap()
                    .is_none()
            );
        }
        assert!(
            key_for_operation(
                error(zbus::fdo::Error::NoReply("timeout".into())),
                &guard,
                false,
                &shared
            )
            .is_err()
        );
        assert!(
            key_for_operation(
                Err(keyring::Error::PlatformFailure(Box::new(
                    secret_service::Error::Unavailable
                ))),
                &guard,
                false,
                &shared
            )
            .is_err()
        );
        fs::write(&shared, "").unwrap();
        assert!(
            key_for_operation(
                error(zbus::fdo::Error::ServiceUnknown("not installed".into())),
                &guard,
                false,
                &shared
            )
            .is_err()
        );
    }

    #[test]
    fn credential_failure_leaves_the_previous_presence_intact() {
        let dir = tempfile::tempdir().unwrap();
        let settings = test_settings(dir.path());
        let guard = Field::Analysis.guard_path(&settings.path);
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
