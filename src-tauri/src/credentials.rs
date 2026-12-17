//! Platform-specific OS storage for independently managed API keys.
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::path::PathBuf;

pub const ACCOUNT: &str = "api-credentials";
pub const WINDOWS_ANALYSIS_ACCOUNT: &str = "analysis-api-key";
pub const WINDOWS_GEMINI_ACCOUNT: &str = "gemini-api-key";

#[derive(Clone, Copy)]
pub enum Field {
    Analysis,
    Gemini,
    Brave,
    Tavily,
}
impl Field {
    pub(crate) fn account(self) -> &'static str {
        match self {
            Self::Analysis => WINDOWS_ANALYSIS_ACCOUNT,
            Self::Gemini => WINDOWS_GEMINI_ACCOUNT,
            Self::Brave => "brave-search-api-key",
            Self::Tavily => "tavily-api-key",
        }
    }
}
#[derive(Clone, Copy)]
pub enum Layout {
    Grouped,
    Windows,
}

#[derive(Default, PartialEq, Eq)]
struct Credentials {
    analysis: Option<String>,
    gemini: Option<String>,
    brave: Option<String>,
    tavily: Option<String>,
}
impl Credentials {
    fn field(&self, field: Field) -> &Option<String> {
        match field {
            Field::Analysis => &self.analysis,
            Field::Gemini => &self.gemini,
            Field::Brave => &self.brave,
            Field::Tavily => &self.tavily,
        }
    }
    fn field_mut(&mut self, field: Field) -> &mut Option<String> {
        match field {
            Field::Analysis => &mut self.analysis,
            Field::Gemini => &mut self.gemini,
            Field::Brave => &mut self.brave,
            Field::Tavily => &mut self.tavily,
        }
    }
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

// Keep the deployed two-field format whenever no search keys are stored,
// including after the user clears the last one.
fn encode(values: &Credentials) -> String {
    let (version, fields): (_, &[_]) = if values.brave.is_none() && values.tavily.is_none() {
        ("1", &[&values.analysis, &values.gemini])
    } else {
        (
            "2",
            &[
                &values.analysis,
                &values.gemini,
                &values.brave,
                &values.tavily,
            ],
        )
    };
    let mut result = version.to_owned();
    for field in fields {
        result.push(':');
        result.push_str(
            &field
                .as_ref()
                .map_or_else(|| "-".into(), |value| value.len().to_string()),
        );
    }
    result.push(':');
    for field in fields {
        result.push_str(field.as_deref().unwrap_or_default());
    }
    result
}
fn decode(value: &str) -> keyring::Result<Credentials> {
    fn invalid() -> keyring::Error {
        keyring::Error::BadEncoding(Vec::new())
    }
    fn length(value: &str) -> keyring::Result<Option<usize>> {
        if value == "-" {
            Ok(None)
        } else {
            value.parse().map(Some).map_err(|_| invalid())
        }
    }
    let (version, mut data) = value.split_once(':').ok_or_else(invalid)?;
    let count = match version {
        "1" => 2,
        "2" => 4,
        _ => return Err(invalid()),
    };
    let mut lengths = [None; 4];
    for size in &mut lengths[..count] {
        let (prefix, remaining) = data.split_once(':').ok_or_else(invalid)?;
        *size = length(prefix)?;
        data = remaining;
    }
    let mut fields = [const { None }; 4];
    for (field, size) in fields.iter_mut().zip(lengths) {
        if let Some(size) = size {
            let (value, remaining) = data.split_at_checked(size).ok_or_else(invalid)?;
            *field = Some(value.to_owned());
            data = remaining;
        }
    }
    if !data.is_empty() {
        return Err(invalid());
    }
    let [analysis, gemini, brave, tavily] = fields;
    Ok(Credentials {
        analysis,
        gemini,
        brave,
        tavily,
    })
}

/// Injectable backend permits testing without accessing a real credential store.
pub trait Backend {
    fn read(&self, account: &str) -> keyring::Result<Option<String>>;
    fn write(&self, account: &str, value: &str) -> keyring::Result<()>;
    fn delete(&self, account: &str) -> keyring::Result<()>;
}
pub struct OsBackend<'a> {
    pub service: &'a str,
}
impl OsBackend<'_> {
    #[cfg(target_os = "linux")]
    fn entry(&self, account: &str) -> keyring::Result<keyring::Entry> {
        use keyring::api::CredentialStoreApi;

        // keyring 3 supplied this attribute. Omitting it would match other targets.
        let modifiers = [("target", "default")].into();
        zbus_secret_service_keyring_store::Store::new()?.build(
            self.service,
            account,
            Some(&modifiers),
        )
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn entry(&self, account: &str) -> keyring::Result<keyring::Entry> {
        keyring::Entry::new(self.service, account)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    fn entry(&self, _account: &str) -> keyring::Result<keyring::Entry> {
        Err(keyring::Error::NoStorageAccess(Box::new(
            std::io::Error::from(std::io::ErrorKind::Unsupported),
        )))
    }

    fn confirm_absence() -> keyring::Result<()> {
        #[cfg(target_os = "linux")]
        {
            use secret_service::{EncryptionType, blocking::SecretService};
            use zbus_secret_service_keyring_store::errors::{decode_error, platform_failure};

            // An empty service-wide search can also mean there is no usable
            // default collection. Never clear a presence marker in that case.
            let service = SecretService::connect(EncryptionType::Dh).map_err(platform_failure)?;
            service
                .get_default_collection()
                .and_then(|collection| collection.ensure_unlocked())
                .map_err(decode_error)?;
        }
        Ok(())
    }
}
impl Backend for OsBackend<'_> {
    fn read(&self, account: &str) -> keyring::Result<Option<String>> {
        let entry = self.entry(account)?;
        let result = if account == ACCOUNT {
            entry.get_secret().and_then(|bytes| {
                String::from_utf8(bytes).map_err(|_| keyring::Error::BadEncoding(Vec::new()))
            })
        } else {
            entry.get_password()
        };
        match result {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Self::confirm_absence().map(|()| None),
            Err(error) => Err(error),
        }
    }
    fn write(&self, account: &str, value: &str) -> keyring::Result<()> {
        if account == ACCOUNT {
            self.entry(account)?.set_secret(value.as_bytes())
        } else {
            self.entry(account)?.set_password(value)
        }
    }
    fn delete(&self, account: &str) -> keyring::Result<()> {
        match self.entry(account)?.delete_credential() {
            Err(keyring::Error::NoEntry) => Self::confirm_absence(),
            result => result,
        }
    }
}

pub struct Store<B> {
    backend: B,
    lock_path: PathBuf,
    layout: Layout,
}
impl<B: Backend> Store<B> {
    pub fn new(backend: B, lock_path: PathBuf, layout: Layout) -> Self {
        Self {
            backend,
            lock_path,
            layout,
        }
    }
    fn lock(&self) -> keyring::Result<File> {
        fn failure() -> keyring::Error {
            keyring::Error::Invalid("credentials".into(), "credential lock unavailable".into())
        }
        let directory = self.lock_path.parent().ok_or_else(failure)?;
        std::fs::create_dir_all(directory).map_err(|_| failure())?;
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.lock_path)
            .map_err(|_| failure())?;
        file.lock().map_err(|_| failure())?;
        Ok(file)
    }
    fn read_group(&self) -> keyring::Result<Credentials> {
        self.backend
            .read(ACCOUNT)?
            .map(|value| decode(&value))
            .transpose()
            .map(Option::unwrap_or_default)
    }
    fn delete_verified(&self, account: &str) -> keyring::Result<()> {
        self.backend.delete(account)?;
        if self.backend.read(account)?.is_some() {
            return Err(keyring::Error::Invalid(
                "credentials".into(),
                "credential deletion failed".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn configured_path(&self) -> PathBuf {
        configured_path(&self.lock_path)
    }

    fn mark_configured(&self) -> keyring::Result<bool> {
        let path = configured_path(&self.lock_path);
        let failure =
            || keyring::Error::Invalid("credentials".into(), "configured state unavailable".into());
        match File::create_new(&path) {
            Ok(file) => {
                if file.sync_all().is_err() {
                    drop(file);
                    self.clear_configured()?;
                    return Err(failure());
                }
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && path.is_file() => {
                Ok(false)
            }
            Err(_) => Err(failure()),
        }
    }

    fn clear_configured(&self) -> keyring::Result<()> {
        match std::fs::remove_file(configured_path(&self.lock_path)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(keyring::Error::Invalid(
                "credentials".into(),
                "configured state unavailable".into(),
            )),
        }
    }
    pub fn get(&self, field: Field) -> keyring::Result<Option<String>> {
        self.reader()(field)
    }
    // A settings view or operation can request multiple fields. Read a grouped
    // OS item once, and never retain the snapshot beyond that operation.
    pub(crate) fn reader(&self) -> impl FnMut(Field) -> keyring::Result<Option<String>> {
        let mut group = None;
        move |field| {
            if matches!(self.layout, Layout::Windows) {
                let _lock = self.lock()?;
                return self.backend.read(field.account());
            }
            if group.is_none() {
                let _lock = self.lock()?;
                group = Some(self.read_group()?);
            }
            Ok(group.as_ref().and_then(|keys| keys.field(field).clone()))
        }
    }
    pub fn set(&self, field: Field, value: Option<&str>) -> keyring::Result<()> {
        let _lock = self.lock()?;
        match self.layout {
            Layout::Grouped => {
                let mut current = self.read_group()?;
                let was_empty = current.is_empty();
                *current.field_mut(field) = value.map(str::to_owned);
                if current.is_empty() {
                    self.delete_verified(ACCOUNT)?;
                    self.clear_configured()
                } else {
                    let created = self.mark_configured()?;
                    let result = self.backend.write(ACCOUNT, &encode(&current));
                    // An interrupted write might have succeeded. Clear the
                    // marker only after confirming the item is absent.
                    if result.is_err()
                        && created
                        && was_empty
                        && matches!(self.backend.read(ACCOUNT), Ok(None))
                    {
                        self.clear_configured()?;
                    }
                    result
                }
            }
            Layout::Windows => match value {
                Some(value) => self.backend.write(field.account(), value),
                None => self.delete_verified(field.account()),
            },
        }
    }
}

pub fn configured_path(lock: &std::path::Path) -> PathBuf {
    let mut path = lock.as_os_str().to_os_string();
    path.push(".configured");
    PathBuf::from(path)
}
/// Resolve independently of XDG_CONFIG_HOME and other per-process configuration.
pub fn lock_path(service: &str) -> keyring::Result<PathBuf> {
    let digest = Sha256::digest(service.as_bytes());
    let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(profile_dir()?
        .join(".gameplay-timestamps")
        .join("credential-state")
        .join(format!("api-credentials-{digest}.lock")))
}

#[cfg(unix)]
fn profile_dir() -> keyring::Result<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    let failure =
        || keyring::Error::Invalid("credentials".into(), "user profile unavailable".into());
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut result = std::ptr::null_mut();
    let mut buffer = vec![0_u8; 65_536];
    // SAFETY: getpwuid_r writes only to the provided storage, and result is
    // checked before dereferencing the returned NUL-terminated directory.
    let status = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        return Err(failure());
    }
    // SAFETY: a successful getpwuid_r returned an initialized passwd entry.
    let entry = unsafe { entry.assume_init() };
    if entry.pw_dir.is_null() {
        return Err(failure());
    }
    // SAFETY: pw_dir points into buffer and is a NUL-terminated C string.
    let home = unsafe { CStr::from_ptr(entry.pw_dir) };
    let path = PathBuf::from(OsStr::from_bytes(home.to_bytes()));
    if !path.is_absolute() {
        return Err(failure());
    }
    Ok(path)
}

#[cfg(windows)]
fn profile_dir() -> keyring::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Profile, SHGetKnownFolderPath};
    let failure =
        || keyring::Error::Invalid("credentials".into(), "user profile unavailable".into());
    let mut ptr = std::ptr::null_mut();
    // SAFETY: the API allocates a NUL-terminated UTF-16 path for the current user.
    let status =
        unsafe { SHGetKnownFolderPath(&FOLDERID_Profile, 0, std::ptr::null_mut(), &mut ptr) };
    if status < 0 || ptr.is_null() {
        return Err(failure());
    }
    let mut len = 0;
    // SAFETY: the returned buffer is a valid NUL-terminated UTF-16 string.
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
    }
    // SAFETY: len was measured before the buffer is freed.
    let path = PathBuf::from(std::ffi::OsString::from_wide(unsafe {
        std::slice::from_raw_parts(ptr, len)
    }));
    // SAFETY: SHGetKnownFolderPath allocates the buffer with CoTaskMemAlloc.
    unsafe {
        CoTaskMemFree(ptr.cast());
    }
    if !path.is_absolute() {
        return Err(failure());
    }
    Ok(path)
}

#[cfg(not(any(unix, windows)))]
fn profile_dir() -> keyring::Result<PathBuf> {
    Err(keyring::Error::NoStorageAccess(Box::new(
        std::io::Error::from(std::io::ErrorKind::Unsupported),
    )))
}

#[cfg(test)]
mod tests {
    #[test]
    fn state_path_is_absolute_and_distinct_for_each_service() {
        let release = super::lock_path("dev.mizu.gameplay-timestamps").unwrap();
        let development = super::lock_path("dev.mizu.gameplay-timestamps.development").unwrap();
        assert!(release.is_absolute());
        assert_ne!(release, development);
        assert_eq!(
            release,
            super::lock_path("dev.mizu.gameplay-timestamps").unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn path_child_helper() {
        if std::env::var_os("GAMEPLAY_CREDENTIAL_PATH_CHILD").is_some() {
            println!(
                "STATE_PATH={}",
                super::lock_path("test-service").unwrap().display()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn path_does_not_depend_on_process_home_or_xdg_config() {
        fn path(home: &str, config: &str) -> String {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "credentials::tests::path_child_helper",
                    "--nocapture",
                ])
                .env("GAMEPLAY_CREDENTIAL_PATH_CHILD", "1")
                .env("HOME", home)
                .env("XDG_CONFIG_HOME", config)
                .output()
                .unwrap();
            assert!(result.status.success());
            let output = String::from_utf8(result.stdout).unwrap();
            output
                .lines()
                .find_map(|line| {
                    line.split_once("STATE_PATH=")
                        .map(|(_, path)| path.to_owned())
                })
                .unwrap()
        }
        assert_eq!(
            path("/first-home", "/first-config"),
            path("/other-home", "/other-config")
        );
    }
}
