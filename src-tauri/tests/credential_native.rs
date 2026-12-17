//! Product-only checks against native stores. The shared contract stays in memory.
use gameplay_timestamps_lib::{
    credentials::{Field, Layout, OsBackend, Store, configured_path, lock_path},
    settings::{SettingField, Settings},
};
use keyring::{Entry, Error};
use std::{env, fs, process::Command};
use uuid::Uuid;

const CHILD_ID: &str = "GAMEPLAY_CREDENTIAL_TEST_ID";
const STEP: &str = "GAMEPLAY_CREDENTIAL_TEST_STEP";
const LEGACY: &str = "fixture-old";
type Keys<'a> = [Option<&'a str>; 4];

struct Fixtures {
    id: Uuid,
    grouped: Entry,
    analysis: Entry,
    gemini: Entry,
    brave: Entry,
    tavily: Entry,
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
        #[cfg(target_os = "linux")]
        let store = zbus_secret_service_keyring_store::Store::new().unwrap();
        // Keep the deployed IDs independent of the implementation under test.
        let [grouped, analysis, gemini, brave, tavily] = [
            "api-credentials",
            "analysis-api-key",
            "gemini-api-key",
            "brave-search-api-key",
            "tavily-api-key",
        ]
        .map(|account| {
            #[cfg(target_os = "linux")]
            {
                use keyring::api::CredentialStoreApi;
                let modifiers = [("target", "default")].into();
                store
                    .build(&service(id), account, Some(&modifiers))
                    .unwrap()
            }
            #[cfg(not(target_os = "linux"))]
            Entry::new(&service(id), account).unwrap()
        });
        assert!(
            [&grouped, &analysis, &gemini, &brave, &tavily]
                .into_iter()
                .all(absent)
        );
        let fixtures = Self {
            id,
            grouped,
            analysis,
            gemini,
            brave,
            tavily,
        };
        if !cfg!(windows) {
            fixtures.analysis.set_password(LEGACY).unwrap();
            fixtures.gemini.set_password(LEGACY).unwrap();
        }
        fixtures
    }

    fn check_entries(&self, keys: Keys<'_>) {
        if cfg!(windows) {
            assert!(absent(&self.grouped));
            for (entry, expected) in [&self.analysis, &self.gemini, &self.brave, &self.tavily]
                .into_iter()
                .zip(keys)
            {
                match expected {
                    Some(value) => assert!(entry.get_password().unwrap() == value),
                    None => assert!(absent(entry)),
                }
            }
        } else {
            // A Keychain generic password is unique per service/account. Secret
            // Service also rejects ambiguous reads, and we count its items below.
            let present = keys.iter().any(Option::is_some);
            if present {
                assert!(!self.grouped.get_secret().unwrap().is_empty());
            } else {
                assert!(absent(&self.grouped));
            }
            assert!(self.analysis.get_password().unwrap() == LEGACY);
            assert!(self.gemini.get_password().unwrap() == LEGACY);
            assert!(absent(&self.brave) && absent(&self.tavily));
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
        for entry in [
            &self.grouped,
            &self.analysis,
            &self.gemini,
            &self.brave,
            &self.tavily,
        ] {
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

fn check_settings(settings: &Settings, [analysis, gemini, brave, _]: Keys<'_>) {
    let view = serde_json::to_value(settings.read().unwrap()).unwrap();
    assert_eq!(view["errors"], serde_json::json!({}));
    assert_eq!(view["analysisKeySet"], analysis.is_some());
    assert_eq!(view["geminiKeySet"], gemini.is_some());
    assert_eq!(view["braveKeySet"], brave.is_some());
    assert!(view.get("tavilyKeySet").is_none());
    assert!(settings.lookup().unwrap().api_key.as_deref() == analysis);
    let (_, model, search) = settings.analysis().unwrap();
    assert!(model.api_key.as_deref() == analysis);
    assert!(search.brave_key.as_deref() == brave);
    assert!(settings.thumbnail().unwrap().1.as_deref() == gemini);
}

#[cfg(target_os = "linux")]
fn check_existing_linux_item(id: Uuid, settings: &Settings) {
    use secret_service::{EncryptionType, blocking::SecretService};

    // Seed the deployed keyring 3 item independently of the new store.
    let ss = SecretService::connect(EncryptionType::Dh).unwrap();
    let collection = ss.get_default_collection().unwrap();
    let name = service(id);
    let seed = |target| {
        let attributes = [
            ("service", name.as_str()),
            ("username", "api-credentials"),
            ("target", target),
            ("application", "rust-keyring"),
        ];
        collection
            .create_item(
                "fixture",
                attributes.into(),
                b"1:3:-:old",
                false,
                "text/plain",
            )
            .unwrap()
    };
    let current = seed("default");
    let other = seed("other");
    check_settings(settings, [Some("old"), None, None, None]);
    settings
        .set(SettingField::AnalysisKey, Some("new".into()))
        .unwrap();
    assert!(current.get_secret().unwrap() == b"1:3:-:new");
    settings.set(SettingField::AnalysisKey, None).unwrap();
    check_settings(settings, [None; 4]);
    assert!(other.get_secret().unwrap() == b"1:3:-:old");
    other.delete().unwrap();
}

#[cfg(target_os = "linux")]
fn check_unavailable_store(id: Uuid, directory: &std::path::Path, step: &str) {
    use std::os::unix::fs::PermissionsExt;

    let mut session = Command::new("dbus-run-session");
    let home = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    if step == "no-collection" {
        // Let D-Bus activate Secret Service with a fresh, uninitialized keyring.
        session
            .env_remove("GNOME_KEYRING_CONTROL")
            .env("HOME", home.path())
            .env("XDG_RUNTIME_DIR", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"));
    } else {
        // A reachable bus without service activation.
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
        session.arg(format!("--config-file={}", config.display()));
    }
    let cmd = restart();
    let status = session
        .arg("--")
        .arg(cmd.get_program())
        .args(cmd.get_args())
        .env(CHILD_ID, id.to_string())
        .env(STEP, step)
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
    fixtures.check_entries([Some(&limit), gemini, None, None]);
    settings
        .set(SettingField::AnalysisKey, Some(analysis.to_owned()))
        .unwrap();
}

#[test]
#[ignore = "uses the OS credential store with a fresh test service"]
fn native_credential_round_trip() {
    #[cfg(target_os = "linux")]
    if env::var_os("GAMEPLAY_PRIVATE_KEYRING").is_none() {
        let cmd = restart();
        let status = Command::new("bash")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../tests/with-test-keyring.sh"
            ))
            .arg(cmd.get_program())
            .args(cmd.get_args())
            .env("GAMEPLAY_PRIVATE_KEYRING", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    // The maximum valid keys together exceed a single Windows credential blob.
    let a = "a".repeat(1024);
    let b = "b".repeat(512);
    let c = "c".repeat(1024);
    let d = "d".repeat(1024);
    let [analysis, gemini, brave, tavily] = [&a, &b, &c, &d].map(|key| Some(key.as_str()));
    let states = [
        [None; 4],
        [analysis, None, None, None],
        [analysis, gemini, None, None],
        [analysis, gemini, brave, None],
        [analysis, gemini, brave, tavily],
        [Some("updated-a"), gemini, Some("updated-c"), tavily],
        [Some("updated-a"), Some("updated-b"), None, tavily],
        [None, Some("updated-b"), None, Some("updated-d")],
        [None, None, None, Some("updated-d")],
        [None; 4],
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
        if step == "no-collection" {
            use gameplay_timestamps_lib::credentials::Backend;
            let name = service(id);
            let backend = OsBackend { service: &name };
            assert!(matches!(
                backend.read("api-credentials"),
                Err(Error::NoStorageAccess(_))
            ));
            assert!(matches!(
                backend.delete("api-credentials"),
                Err(Error::NoStorageAccess(_))
            ));
        }
        #[cfg(target_os = "linux")]
        if step == "offline" || step == "no-collection" {
            assert!(settings.analysis().is_err() && settings.thumbnail().is_err());
            assert!(settings.set(SettingField::AnalysisKey, None).is_err());
            assert!(configured_path(&lock_path(&service(id)).unwrap()).exists());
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
        check_settings(&settings, states[step.parse::<usize>().unwrap()]);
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
    #[cfg(target_os = "linux")]
    check_existing_linux_item(fixtures.id, &settings);
    // Only the legacy store fixture writes the retired key. Updating active keys
    // should neither expose nor remove it, including after a restart.
    let name = service(fixtures.id);
    let store = Store::new(
        OsBackend { service: &name },
        lock_path(&name).unwrap(),
        if cfg!(windows) {
            Layout::Windows
        } else {
            Layout::Grouped
        },
    );
    let mut previous = [None; 4];
    for (index, keys) in states.into_iter().enumerate() {
        for (field, (key, old)) in [
            SettingField::AnalysisKey,
            SettingField::GeminiKey,
            SettingField::BraveKey,
        ]
        .into_iter()
        .zip(keys.into_iter().zip(previous))
        {
            if key != old {
                settings.set(field, key.map(str::to_owned)).unwrap();
            }
        }
        if keys[3] != previous[3] {
            store.set(Field::Tavily, keys[3]).unwrap();
        }
        assert!(store.get(Field::Tavily).unwrap().as_deref() == keys[3]);
        previous = keys;
        fixtures.check_entries(keys);
        #[cfg(target_os = "linux")]
        // After the first save only the shared marker protects the other field.
        if index == 1 || index == 2 {
            check_unavailable_store(fixtures.id, dir.path(), "offline");
            if index == 1 {
                check_unavailable_store(fixtures.id, dir.path(), "no-collection");
            }
        } else if index == states.len() - 1 {
            check_unavailable_store(fixtures.id, dir.path(), "unconfigured");
        }
        #[cfg(windows)]
        if index == 2 {
            check_windows_limit(&fixtures, &settings, &a, keys[1]);
        }
        // Previous environment-only settings must not reappear after a key is cleared.
        let status = restart()
            .env(CHILD_ID, fixtures.id.to_string())
            .env(STEP, index.to_string())
            .env("GAMEPLAY_VLM_API_KEY", "obsolete")
            .env("GEMINI_API_KEY", "obsolete")
            .env("BRAVE_SEARCH_API_KEY", "obsolete")
            .env("TAVILY_API_KEY", "obsolete")
            .env("GAMEPLAY_SEARCH_COMMAND", "obsolete")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        fixtures.check_entries(keys);
        assert!(fs::read(&file).unwrap() == original);
    }
    assert!(!configured_path(&lock_path(&service(fixtures.id)).unwrap()).exists());
    if !cfg!(windows) {
        fixtures.analysis.delete_credential().unwrap();
        fixtures.gemini.delete_credential().unwrap();
        assert!(absent(&fixtures.analysis) && absent(&fixtures.gemini));
    }
}
