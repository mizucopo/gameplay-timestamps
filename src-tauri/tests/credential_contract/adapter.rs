// Connect the product's store to an isolated fake; never use a real OS store.
use super::Platform;
use gameplay_timestamps_lib::credentials::{
    ACCOUNT, Backend, Field, Layout, Store, WINDOWS_ANALYSIS_ACCOUNT, WINDOWS_GEMINI_ACCOUNT,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::time::Duration;

#[derive(Default)]
struct ReadGate {
    state: Mutex<(usize, bool)>,
    changed: Condvar,
}
#[derive(Default)]
struct State {
    entries: BTreeMap<(String, String), String>,
    unavailable: bool,
    legacy_accesses: usize,
    race_gate: Option<Arc<ReadGate>>,
}
#[derive(Clone)]
struct Fake {
    state: Arc<Mutex<State>>,
    scope: String,
    platform: Platform,
}
fn failure() -> keyring::Error {
    keyring::Error::NoStorageAccess(Box::new(std::io::Error::from(
        std::io::ErrorKind::PermissionDenied,
    )))
}
impl Backend for Fake {
    fn read(&self, account: &str) -> keyring::Result<Option<String>> {
        let mut state = self.state.lock().unwrap();
        if is_legacy(self.platform, account) {
            state.legacy_accesses += 1;
        }
        if state.unavailable {
            return Err(failure());
        }
        let value = state
            .entries
            .get(&(self.scope.clone(), account.into()))
            .cloned();
        let gate = if account == ACCOUNT {
            state.race_gate.clone()
        } else {
            None
        };
        drop(state);
        if let Some(gate) = gate {
            let mut arrivals = gate.state.lock().unwrap();
            if !arrivals.1 {
                arrivals.0 += 1;
                if arrivals.0 == 2 {
                    arrivals.1 = true;
                    gate.changed.notify_all();
                } else {
                    let (mut arrivals, _) = gate
                        .changed
                        .wait_timeout_while(arrivals, Duration::from_millis(250), |state| !state.1)
                        .unwrap();
                    arrivals.1 = true;
                    gate.changed.notify_all();
                }
            }
        }
        Ok(value)
    }
    fn write(&self, account: &str, value: &str) -> keyring::Result<()> {
        let mut state = self.state.lock().unwrap();
        if is_legacy(self.platform, account) {
            state.legacy_accesses += 1;
        }
        if state.unavailable {
            return Err(failure());
        }
        // OsBackend uses keyring's UTF-16 password API for Windows.
        if matches!(self.platform, Platform::Windows) && value.encode_utf16().count() * 2 > 2560 {
            return Err(keyring::Error::TooLong("test".into(), 2560));
        }
        state
            .entries
            .insert((self.scope.clone(), account.into()), value.into());
        Ok(())
    }
    fn delete(&self, account: &str) -> keyring::Result<()> {
        let mut state = self.state.lock().unwrap();
        if is_legacy(self.platform, account) {
            state.legacy_accesses += 1;
        }
        if state.unavailable {
            return Err(failure());
        }
        state.entries.remove(&(self.scope.clone(), account.into()));
        Ok(())
    }
}
fn field(name: &str) -> Field {
    match name {
        "provider-a" => Field::Analysis,
        "provider-b" => Field::Gemini,
        _ => panic!("unknown field"),
    }
}
fn account(platform: Platform, name: &str) -> &'static str {
    match (platform, field(name)) {
        (Platform::Windows, Field::Analysis) => "fixture-obsolete-analysis",
        (Platform::Windows, Field::Gemini) => "fixture-obsolete-gemini",
        (_, Field::Analysis) => WINDOWS_ANALYSIS_ACCOUNT,
        (_, Field::Gemini) => WINDOWS_GEMINI_ACCOUNT,
        (_, Field::Brave | Field::Tavily) => unreachable!("contract exercises providers a and b"),
    }
}
fn is_legacy(platform: Platform, name: &str) -> bool {
    name == account(platform, "provider-a") || name == account(platform, "provider-b")
}
fn layout(platform: Platform) -> Layout {
    if matches!(platform, Platform::Windows) {
        Layout::Windows
    } else {
        Layout::Grouped
    }
}
pub struct Harness {
    state: Arc<Mutex<State>>,
    scope: String,
    platform: Platform,
    directory: tempfile::TempDir,
    fallback_uses: usize,
}
impl Harness {
    pub fn new(platform: Platform) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            scope: "production".into(),
            platform,
            directory: tempfile::tempdir().unwrap(),
            fallback_uses: 0,
        }
    }
    fn backend(&self) -> Fake {
        Fake {
            state: self.state.clone(),
            scope: self.scope.clone(),
            platform: self.platform,
        }
    }
    fn store(&self) -> Store<Fake> {
        Store::new(
            self.backend(),
            self.directory.path().join(format!("{}.lock", self.scope)),
            layout(self.platform),
        )
    }

    fn read_settings(&self) -> serde_json::Value {
        let settings = gameplay_timestamps_lib::settings::Settings::new(
            self.directory.path().into(),
            "test-fake-only".into(),
        );
        let view = settings
            .read_with_backend(
                self.backend(),
                self.directory.path().join(format!("{}.lock", self.scope)),
                layout(self.platform),
            )
            .unwrap();
        serde_json::to_value(view).unwrap()
    }
    pub fn set(&mut self, name: &str, value: Option<&str>) -> Result<(), ()> {
        self.store().set(field(name), value).map_err(|_| ())
    }
    pub fn get(&self, name: &str) -> Result<Option<String>, ()> {
        self.store().get(field(name)).map_err(|_| ())
    }
    pub fn race_new_version_updates(&mut self) -> Result<(), ()> {
        self.state.lock().unwrap().race_gate = Some(Arc::new(ReadGate::default()));
        let barrier = Arc::new(Barrier::new(3));
        let path = self.directory.path().join(format!("{}.lock", self.scope));
        let mut workers = Vec::new();
        for (which, value) in [(Field::Analysis, "new-a"), (Field::Gemini, "new-b")] {
            let backend = self.backend();
            let path = path.clone();
            let barrier = barrier.clone();
            let layout = layout(self.platform);
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                Store::new(backend, path, layout)
                    .set(which, Some(value))
                    .map_err(|_| ())
            }));
        }
        barrier.wait();
        for worker in workers {
            worker.join().unwrap()?;
        }
        self.state.lock().unwrap().race_gate = None;
        Ok(())
    }
    pub fn select_scope(&mut self, scope: &str) {
        self.scope = scope.into();
    }
    pub fn restart(&mut self) {
        let state = self.read_settings();
        assert_eq!(state["errors"], serde_json::json!({}));
    }
    pub fn item_count(&self) -> usize {
        self.state.lock().unwrap().entries.len()
    }
    // This product has no visibility, enabled, or selection controls for keys.
    pub fn set_visible(&mut self, _name: &str, _visible: bool) {}
    pub fn set_selected(&mut self, _name: &str, _selected: bool) {}
    pub fn set_enabled(&mut self, _name: &str, _enabled: bool) {}
    pub fn set_unavailable(&mut self, unavailable: bool) {
        self.state.lock().unwrap().unavailable = unavailable;
    }
    pub fn resolve_for_operation(&mut self, name: &str, fallback: &str) -> Result<String, ()> {
        let result = self.store().get(field(name));
        let guard = self.directory.path().join("guard");
        let shared = gameplay_timestamps_lib::credentials::configured_path(
            &self.directory.path().join(format!("{}.lock", self.scope)),
        );
        match gameplay_timestamps_lib::settings::key_for_operation(result, &guard, false, &shared)
            .map_err(|_| ())?
        {
            Some(value) => Ok(value),
            None => {
                self.fallback_uses += 1;
                Ok(fallback.into())
            }
        }
    }
    pub fn fallback_uses(&self) -> usize {
        self.fallback_uses
    }
    pub fn run_local_operation(&self) -> Result<(), ()> {
        gameplay_timestamps_lib::settings::Settings::new(
            self.directory.path().into(),
            "test-local-only".into(),
        )
        .video_tools()
        .map(|_| ())
        .map_err(|_| ())
    }
    pub fn new_with_legacy_only(platform: Platform, name: &str, value: &str) -> Self {
        let harness = Self::new(platform);
        harness.state.lock().unwrap().entries.insert(
            (harness.scope.clone(), account(platform, name).into()),
            value.into(),
        );
        let state = harness.read_settings();
        assert_eq!(state["analysisKeySet"], false);
        assert_eq!(state["geminiKeySet"], false);
        assert_eq!(state["errors"], serde_json::json!({}));
        harness
    }
    pub fn legacy_accesses(&self) -> usize {
        self.state.lock().unwrap().legacy_accesses
    }
    pub fn legacy_only_value(&self, name: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .entries
            .get(&(self.scope.clone(), account(self.platform, name).into()))
            .cloned()
    }
}
