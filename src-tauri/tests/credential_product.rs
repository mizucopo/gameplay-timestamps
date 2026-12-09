use gameplay_timestamps_desktop_lib::credentials::{
    ACCOUNT, Backend, Field, Layout, Store, WINDOWS_ANALYSIS_ACCOUNT, WINDOWS_GEMINI_ACCOUNT,
    configured_path,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Barrier, Mutex};

#[derive(Default)]
struct State {
    entries: BTreeMap<String, String>,
    legacy_accesses: usize,
    unavailable: bool,
    fail_write: bool,
    ignore_delete: bool,
    limit: Option<usize>,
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
        if state.unavailable || state.fail_write {
            return Err(failure());
        }
        if state.limit.is_some_and(|limit| value.len() > limit) {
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
        state.limit = Some(2560);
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
    store.set(Field::Analysis, Some("new-a")).unwrap();
    assert!(store.set(Field::Gemini, Some(&"x".repeat(2561))).is_err());
    assert_eq!(store.get(Field::Gemini).unwrap().as_deref(), Some("old-b"));
    let state = backend.0.lock().unwrap();
    assert_eq!(state.entries.len(), 2);
    assert!(!state.entries.contains_key(ACCOUNT));
}

#[test]
fn failure_preserves_stored_values_and_does_not_claim_deletion() {
    let backend = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(backend.clone(), dir.path().join("lock"), Layout::Grouped);
    store.set(Field::Analysis, Some("value")).unwrap();
    backend.0.lock().unwrap().fail_write = true;
    assert!(store.set(Field::Analysis, Some("different")).is_err());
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
