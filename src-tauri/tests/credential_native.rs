//! Product-only checks against native stores. The shared contract stays in memory.
use gameplay_timestamps_desktop_lib::{
    credentials::{configured_path, lock_path},
    settings::{SettingField, Settings},
};
use keyring::{Entry, Error};
use std::{env, fs, process::Command};
use uuid::Uuid;

const CHILD_ID: &str = "GAMEPLAY_CREDENTIAL_TEST_ID";
const STEP: &str = "GAMEPLAY_CREDENTIAL_TEST_STEP";
const LEGACY: &str = "fixture-old";

struct Fixtures {
    id: Uuid,
    grouped: Entry,
    analysis: Entry,
    gemini: Entry,
}

fn service(id: Uuid) -> String {
    format!("dev.mizu.gameplay-timestamps.test.{id}")
}

fn absent(entry: &Entry) -> bool {
    matches!(entry.get_secret(), Err(Error::NoEntry))
}

impl Fixtures {
    fn new() -> Self {
        let id = Uuid::new_v4();
        // Keep the deployed IDs independent of the implementation under test.
        let [grouped, analysis, gemini] = ["api-credentials", "analysis-api-key", "gemini-api-key"]
            .map(|account| Entry::new(&service(id), account).unwrap());
        assert!(absent(&grouped) && absent(&analysis) && absent(&gemini));
        let fixtures = Self {
            id,
            grouped,
            analysis,
            gemini,
        };
        if !cfg!(windows) {
            fixtures.analysis.set_password(LEGACY).unwrap();
            fixtures.gemini.set_password(LEGACY).unwrap();
        }
        fixtures
    }

    fn check_entries(&self, analysis: Option<&str>, gemini: Option<&str>) {
        if cfg!(windows) {
            assert!(absent(&self.grouped));
            for (entry, expected) in [(&self.analysis, analysis), (&self.gemini, gemini)] {
                match expected {
                    Some(value) => assert!(entry.get_password().unwrap() == value),
                    None => assert!(absent(entry)),
                }
            }
        } else {
            // A Keychain generic password is unique per service/account. Secret
            // Service also rejects ambiguous reads, and we count its items below.
            let present = analysis.is_some() || gemini.is_some();
            if present {
                assert!(!self.grouped.get_secret().unwrap().is_empty());
            } else {
                assert!(absent(&self.grouped));
            }
            assert!(self.analysis.get_password().unwrap() == LEGACY);
            assert!(self.gemini.get_password().unwrap() == LEGACY);
            #[cfg(target_os = "linux")]
            {
                use secret_service::{EncryptionType, blocking::SecretService};
                let ss = SecretService::connect(EncryptionType::Dh).unwrap();
                let name = service(self.id);
                let items = ss
                    .search_items([("service", name.as_str())].into())
                    .unwrap();
                assert_eq!(
                    items.locked.len() + items.unlocked.len(),
                    2 + usize::from(present)
                );
            }
        }
    }
}

impl Drop for Fixtures {
    fn drop(&mut self) {
        for entry in [&self.grouped, &self.analysis, &self.gemini] {
            let _ = entry.delete_credential();
        }
        if let Ok(path) = lock_path(&service(self.id)) {
            let _ = fs::remove_file(configured_path(&path));
            let _ = fs::remove_file(path);
        }
    }
}

fn restart() -> Command {
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.arg("--ignored");
    cmd
}

fn check_settings(settings: &Settings, analysis: Option<&str>, gemini: Option<&str>) {
    let view = serde_json::to_value(settings.read().unwrap()).unwrap();
    assert_eq!(view["errors"], serde_json::json!({}));
    assert_eq!(view["analysisKeySet"], analysis.is_some());
    assert_eq!(view["geminiKeySet"], gemini.is_some());
    assert!(settings.analysis().unwrap().1.api_key.as_deref() == analysis);
    assert!(settings.thumbnail().unwrap().1.as_deref() == gemini);
}

#[cfg(target_os = "linux")]
fn check_missing_service(id: Uuid, directory: &std::path::Path, configured: bool) {
    // No activation directory: the bus is reachable but org.freedesktop.secrets
    // has no owner and cannot be started on demand.
    let config = directory.join("empty-bus.conf");
    fs::write(
        &config,
        r#"<busconfig>
        <type>session</type><listen>unix:tmpdir=/tmp</listen>
        <policy context="default">
            <allow user="*"/><allow send_destination="*"/><allow receive_sender="*"/>
        </policy>
    </busconfig>"#,
    )
    .unwrap();
    let cmd = restart();
    let status = Command::new("dbus-run-session")
        .arg(format!("--config-file={}", config.display()))
        .arg("--")
        .arg(cmd.get_program())
        .args(cmd.get_args())
        .env(CHILD_ID, id.to_string())
        .env(
            STEP,
            if configured {
                "offline"
            } else {
                "unconfigured"
            },
        )
        .current_dir(directory)
        .status()
        .unwrap();
    assert!(status.success());
}

#[cfg(windows)]
fn check_windows_limit(
    fixtures: &Fixtures,
    settings: &Settings,
    analysis: &str,
    gemini: Option<&str>,
) {
    // Settings caps input below the OS limit. Exercise the Windows backend directly here.
    use gameplay_timestamps_desktop_lib::credentials::{Field, Layout, OsBackend, Store};
    let name = service(fixtures.id);
    let store = Store::new(
        OsBackend { service: &name },
        lock_path(&name).unwrap(),
        Layout::Windows,
    );
    let limit = "x".repeat(1280);
    store.set(Field::Analysis, Some(&limit)).unwrap();
    assert_eq!(fixtures.analysis.get_secret().unwrap().len(), 2560);
    assert!(matches!(
        store.set(Field::Analysis, Some(&"x".repeat(1281))),
        Err(Error::TooLong(_, 2560))
    ));
    fixtures.check_entries(Some(&limit), gemini);
    settings
        .set(SettingField::AnalysisKey, Some(analysis.to_owned()))
        .unwrap();
}

#[test]
#[ignore = "uses the OS credential store with a fresh test service"]
fn native_credential_round_trip() {
    #[cfg(target_os = "linux")]
    if env::var_os("GAMEPLAY_PRIVATE_KEYRING").is_none() {
        let home = tempfile::tempdir().unwrap();
        let cmd = restart();
        let status = Command::new("dbus-run-session")
            .args([
                "--",
                "bash",
                "-euc",
                r#"
                printf %s fixture | gnome-keyring-daemon --unlock --components=secrets >/dev/null
                exec "$@"
            "#,
                "test-keyring",
            ])
            .arg(cmd.get_program())
            .args(cmd.get_args())
            .env("GAMEPLAY_PRIVATE_KEYRING", "1")
            .env("HOME", home.path())
            .env("XDG_RUNTIME_DIR", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env_remove("GNOME_KEYRING_CONTROL")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    // The maximum valid keys together exceed a single Windows credential blob.
    let a = "a".repeat(1024);
    let b = "b".repeat(512);
    let states = [
        (None, None),
        (Some(a.as_str()), None),
        (Some(a.as_str()), Some(b.as_str())),
        (Some("updated-a"), Some(b.as_str())),
        (Some("updated-a"), Some("updated-b")),
        (None, Some("updated-b")),
        (None, None),
    ];
    if let Ok(child) = env::var(CHILD_ID) {
        let id = Uuid::parse_str(&child).unwrap();
        let settings = Settings::new(env::current_dir().unwrap(), service(id));
        let step = env::var(STEP).unwrap();
        #[cfg(target_os = "linux")]
        if step == "unconfigured" {
            assert!(settings.analysis().unwrap().1.api_key.is_none());
            assert!(settings.thumbnail().unwrap().1.is_none());
            return;
        }
        #[cfg(target_os = "linux")]
        if step == "offline" {
            assert!(settings.analysis().is_err() && settings.thumbnail().is_err());
            assert!(settings.set(SettingField::AnalysisKey, None).is_err());
            assert!(
                settings
                    .set(SettingField::GeminiKey, Some("unavailable".into()))
                    .is_err()
            );
            assert_eq!(
                settings.video_tools().unwrap().ffprobe,
                Some(env::current_exe().unwrap())
            );
            return;
        }
        let (analysis, gemini) = states[step.parse::<usize>().unwrap()];
        check_settings(&settings, analysis, gemini);
        assert_eq!(
            settings.video_tools().unwrap().ffprobe,
            Some(env::current_exe().unwrap())
        );
        return;
    }

    let fixtures = Fixtures::new();
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings::new(dir.path().into(), service(fixtures.id));
    settings
        .set(
            SettingField::FfprobePath,
            Some(env::current_exe().unwrap().to_str().unwrap().into()),
        )
        .unwrap();
    let file = dir.path().join("settings.json");
    let original = fs::read(&file).unwrap();
    let mut previous = (None, None);
    for (index, (analysis, gemini)) in states.into_iter().enumerate() {
        if analysis != previous.0 {
            settings
                .set(SettingField::AnalysisKey, analysis.map(str::to_owned))
                .unwrap();
        }
        if gemini != previous.1 {
            settings
                .set(SettingField::GeminiKey, gemini.map(str::to_owned))
                .unwrap();
        }
        previous = (analysis, gemini);
        fixtures.check_entries(analysis, gemini);
        #[cfg(target_os = "linux")]
        // After the first save only the shared marker protects the other field.
        if index == 1 || index == 2 || index == states.len() - 1 {
            check_missing_service(fixtures.id, dir.path(), analysis.is_some());
        }
        #[cfg(windows)]
        if index == 2 {
            check_windows_limit(&fixtures, &settings, &a, gemini);
        }
        // Give the new process only the test ID, phase and configuration directory.
        let status = restart()
            .env(CHILD_ID, fixtures.id.to_string())
            .env(STEP, index.to_string())
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        fixtures.check_entries(analysis, gemini);
        assert!(fs::read(&file).unwrap() == original);
    }
    assert!(!configured_path(&lock_path(&service(fixtures.id)).unwrap()).exists());
    if !cfg!(windows) {
        fixtures.analysis.delete_credential().unwrap();
        fixtures.gemini.delete_credential().unwrap();
        assert!(absent(&fixtures.analysis) && absent(&fixtures.gemini));
    }
}
