use gameplay_timestamps_lib::credentials::{
    ACCOUNT, Backend, Field, Layout, Store, WINDOWS_ANALYSIS_ACCOUNT, WINDOWS_GEMINI_ACCOUNT,
    configured_path,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Barrier, Mutex};

#[derive(Default)]
struct State {
    entries: BTreeMap<String, String>,
    legacy_accesses: usize,
    reads: usize,
    unavailable: bool,
    fail_write: bool,
    disconnect_on_write: bool,
    ignore_delete: bool,
}
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);
fn failure() -> keyring::Error {
    keyring::Error::NoStorageAccess(Box::new(std::io::Error::from(
        std::io::ErrorKind::PermissionDenied,
    )))
}
impl Backend for Fake {
    fn read(&self, account: &str) -> keyring::Result<Option<String>> {
        let mut state = self.0.lock().unwrap();
        state.reads += 1;
        if account != ACCOUNT {
            state.legacy_accesses += 1;
        }
        if state.unavailable {
            return Err(failure());
        }
        Ok(state.entries.get(account).cloned())
    }
    fn write(&self, account: &str, value: &str) -> keyring::Result<()> {
        let mut state = self.0.lock().unwrap();
        if account != ACCOUNT {
            state.legacy_accesses += 1;
        }
        if state.disconnect_on_write {
            state.unavailable = true;
        }
        if state.unavailable || state.fail_write {
            return Err(failure());
        }
        if account != ACCOUNT && value.encode_utf16().count() * 2 > 2560 {
            return Err(keyring::Error::TooLong("test".into(), 2560));
        }
        state.entries.insert(account.into(), value.into());
        Ok(())
    }
    fn delete(&self, account: &str) -> keyring::Result<()> {
        let mut state = self.0.lock().unwrap();
        if account != ACCOUNT {
            state.legacy_accesses += 1;
        }
        if state.unavailable {
            return Err(failure());
        }
        if !state.ignore_delete {
            state.entries.remove(account);
        }
        Ok(())
    }
}

#[test]
fn grouped_settings_read_attempts_access_only_once_even_when_locked() {
    use gameplay_timestamps_lib::settings::Settings;
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings::new(dir.path().into(), "test-only".into());
    for unavailable in [true, false] {
        let backend = Fake::default();
        backend.0.lock().unwrap().unavailable = unavailable;
        let view = settings
            .read_with_backend(backend.clone(), dir.path().join("lock"), Layout::Grouped)
            .unwrap();
        let view = serde_json::to_value(view).unwrap();
        assert_eq!(
            view["errors"].as_object().unwrap().len(),
            if unavailable { 3 } else { 0 }
        );
        assert_eq!(backend.0.lock().unwrap().reads, 1);
    }
}

#[test]
fn search_keys_survive_restart_without_disclosing_secrets_or_changing_other_keys() {
    use gameplay_timestamps_lib::settings::Settings;

    for layout in [Layout::Grouped, Layout::Windows] {
        let backend = Fake::default();
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("lock");
        let store = || Store::new(backend.clone(), lock.clone(), layout);
        let original = "1:8:6:analysisgemini";
        if matches!(layout, Layout::Grouped) {
            backend.write(ACCOUNT, original).unwrap();
        } else {
            store().set(Field::Analysis, Some("analysis")).unwrap();
            store().set(Field::Gemini, Some("gemini")).unwrap();
        }
        store().set(Field::Brave, Some("brave:secret")).unwrap();
        store().set(Field::Tavily, Some("tavily:secret")).unwrap();
        let expected_items = if matches!(layout, Layout::Windows) {
            4
        } else {
            1
        };
        assert_eq!(backend.0.lock().unwrap().entries.len(), expected_items);

        let settings = Settings::new(dir.path().into(), "test-only".into());
        let view = settings
            .read_with_backend(backend.clone(), lock.clone(), layout)
            .unwrap();
        let view = serde_json::to_value(view).unwrap();
        assert_eq!(view["braveKeySet"], true);
        assert!(view.get("tavilyKeySet").is_none());
        assert!(!view.to_string().contains("secret"));
        assert!(!dir.path().join("settings.json").exists());

        store().set(Field::Brave, Some("updated")).unwrap();
        assert_eq!(
            store().get(Field::Brave).unwrap().as_deref(),
            Some("updated")
        );
        store().set(Field::Brave, None).unwrap();
        assert!(store().get(Field::Brave).unwrap().is_none());
        assert_eq!(
            store().get(Field::Tavily).unwrap().as_deref(),
            Some("tavily:secret")
        );
        store().set(Field::Tavily, None).unwrap();
        assert_eq!(
            store().get(Field::Analysis).unwrap().as_deref(),
            Some("analysis")
        );
        assert_eq!(
            store().get(Field::Gemini).unwrap().as_deref(),
            Some("gemini")
        );
        if matches!(layout, Layout::Grouped) {
            assert_eq!(backend.read(ACCOUNT).unwrap().as_deref(), Some(original));
            assert_eq!(backend.0.lock().unwrap().legacy_accesses, 0);
        }
        store().set(Field::Tavily, Some("new")).unwrap();
        store().set(Field::Analysis, None).unwrap();
        store().set(Field::Gemini, None).unwrap();
        assert_eq!(store().get(Field::Tavily).unwrap().as_deref(), Some("new"));
        store().set(Field::Tavily, None).unwrap();
        assert!(backend.0.lock().unwrap().entries.is_empty());
    }
}

#[test]
fn old_items_are_never_accessed_even_after_last_key_is_deleted() {
    let backend = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    {
        let mut state = backend.0.lock().unwrap();
        state
            .entries
            .insert(WINDOWS_ANALYSIS_ACCOUNT.into(), "old-a".into());
        state
            .entries
            .insert(WINDOWS_GEMINI_ACCOUNT.into(), "old-b".into());
    }
    let store = || Store::new(backend.clone(), dir.path().join("lock"), Layout::Grouped);
    assert_eq!(store().get(Field::Analysis).unwrap(), None);
    assert_eq!(store().get(Field::Gemini).unwrap(), None);
    store().set(Field::Analysis, Some("new-a")).unwrap();
    store().set(Field::Gemini, Some("new-b")).unwrap();
    assert_eq!(
        store().get(Field::Analysis).unwrap().as_deref(),
        Some("new-a")
    );
    store().set(Field::Analysis, None).unwrap();
    assert_eq!(
        store().get(Field::Gemini).unwrap().as_deref(),
        Some("new-b")
    );
    store().set(Field::Gemini, None).unwrap();
    assert_eq!(store().get(Field::Analysis).unwrap(), None);
    assert_eq!(store().get(Field::Gemini).unwrap(), None);
    let state = backend.0.lock().unwrap();
    assert_eq!(state.legacy_accesses, 0);
    assert_eq!(state.entries.len(), 2);
    assert_eq!(
        state
            .entries
            .get(WINDOWS_ANALYSIS_ACCOUNT)
            .map(String::as_str),
        Some("old-a")
    );
    assert_eq!(
        state
            .entries
            .get(WINDOWS_GEMINI_ACCOUNT)
            .map(String::as_str),
        Some("old-b")
    );
    assert!(!state.entries.contains_key(ACCOUNT));
}

#[test]
fn windows_keeps_existing_purpose_specific_items() {
    let backend = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    {
        let mut state = backend.0.lock().unwrap();
        state
            .entries
            .insert(WINDOWS_ANALYSIS_ACCOUNT.into(), "old-a".into());
        state
            .entries
            .insert(WINDOWS_GEMINI_ACCOUNT.into(), "old-b".into());
    }
    let store = Store::new(backend.clone(), dir.path().join("lock"), Layout::Windows);
    assert_eq!(
        store.get(Field::Analysis).unwrap().as_deref(),
        Some("old-a")
    );
    let limit = "x".repeat(1280);
    store.set(Field::Analysis, Some(&limit)).unwrap();
    assert!(store.set(Field::Analysis, Some(&"x".repeat(1281))).is_err());
    assert!(store.get(Field::Analysis).unwrap().as_deref() == Some(limit.as_str()));
    assert_eq!(store.get(Field::Gemini).unwrap().as_deref(), Some("old-b"));
    let state = backend.0.lock().unwrap();
    assert_eq!(state.entries.len(), 2);
    assert!(!state.entries.contains_key(ACCOUNT));
}

#[test]
fn first_failed_save_removes_only_a_confirmed_empty_configuration() {
    let backend = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock");
    let guard = configured_path(&path);
    let store = Store::new(backend.clone(), path, Layout::Grouped);
    backend.0.lock().unwrap().fail_write = true;
    assert!(store.set(Field::Analysis, Some("first")).is_err());
    assert!(!guard.exists());

    // Losing the connection after the write starts leaves its outcome unknown.
    backend.0.lock().unwrap().disconnect_on_write = true;
    assert!(store.set(Field::Gemini, Some("second")).is_err());
    assert!(guard.is_file());
}

#[test]
fn failure_preserves_stored_values_and_does_not_claim_deletion() {
    let backend = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(backend.clone(), dir.path().join("lock"), Layout::Grouped);
    store.set(Field::Analysis, Some("value")).unwrap();
    backend.0.lock().unwrap().fail_write = true;
    assert!(store.set(Field::Analysis, Some("different")).is_err());
    assert!(configured_path(&dir.path().join("lock")).is_file());
    backend.0.lock().unwrap().fail_write = false;
    assert_eq!(
        store.get(Field::Analysis).unwrap().as_deref(),
        Some("value")
    );
    backend.0.lock().unwrap().ignore_delete = true;
    assert!(store.set(Field::Analysis, None).is_err());
    assert_eq!(
        store.get(Field::Analysis).unwrap().as_deref(),
        Some("value")
    );
    backend.0.lock().unwrap().unavailable = true;
    assert!(store.get(Field::Analysis).is_err());
}

#[test]
fn configured_record_tracks_current_group_and_is_removed_after_last_delete() {
    let backend = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock");
    let store = Store::new(backend, path.clone(), Layout::Grouped);
    assert!(!configured_path(&path).exists());
    store.set(Field::Analysis, Some("value")).unwrap();
    assert!(configured_path(&path).is_file());
    store.set(Field::Analysis, None).unwrap();
    assert!(!configured_path(&path).exists());
}

#[test]
fn configured_record_cleanup_failure_leaves_no_os_item_and_returns_error() {
    let backend = Fake::default();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("lock");
    let store = Store::new(backend.clone(), path.clone(), Layout::Grouped);
    store.set(Field::Analysis, Some("value")).unwrap();
    std::fs::remove_file(configured_path(&path)).unwrap();
    std::fs::create_dir(configured_path(&path)).unwrap();
    assert!(store.set(Field::Analysis, None).is_err());
    assert!(backend.0.lock().unwrap().entries.is_empty());
    assert!(configured_path(&path).is_dir());
}

#[test]
fn two_independent_instances_preserve_updates_to_both_fields() {
    let backend = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let barrier = Arc::new(Barrier::new(3));
    let mut workers = Vec::new();
    for (field, value) in [(Field::Analysis, "new-a"), (Field::Gemini, "new-b")] {
        let barrier = barrier.clone();
        let backend = backend.clone();
        let path = dir.path().join("lock");
        workers.push(std::thread::spawn(move || {
            barrier.wait();
            Store::new(backend, path, Layout::Grouped)
                .set(field, Some(value))
                .unwrap();
        }));
    }
    barrier.wait();
    for worker in workers {
        worker.join().unwrap();
    }
    let store = Store::new(backend, dir.path().join("lock"), Layout::Grouped);
    assert_eq!(
        store.get(Field::Analysis).unwrap().as_deref(),
        Some("new-a")
    );
    assert_eq!(store.get(Field::Gemini).unwrap().as_deref(), Some("new-b"));
}
