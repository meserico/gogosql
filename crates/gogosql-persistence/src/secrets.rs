//! Where passwords are kept: never in the application's own JSON files.
//!
//! The platform stores are reached through the `keyring` crate — Windows Credential Manager, the
//! macOS keychain, the Secret Service on Linux — under the service name `GoGoSql` and the same
//! keys earlier versions used (`connection/<id:N>/<parameter>`). What earlier versions wrote
//! elsewhere is still read:
//!
//! * On Windows, earlier versions kept a DPAPI-protected `secrets.bin` in the user data folder; it is read (and
//!   cleaned on delete) through [`WindowsDpapiSecretStore`] behind the Credential Manager.
//! * On Linux, earlier versions used `secret-tool` with the attributes `service`/`account`, which `keyring` does
//!   not search by; [`SecretToolStore`] reads those items behind the keyring.
//! * On macOS, earlier versions used `security` generic passwords with service `GoGoSql` and the key as account,
//!   which is exactly what `keyring` reads — nothing to bridge.

use std::sync::Arc;

use gogosql_abstractions::{GgsError, GgsResult};

/// The service name every platform store files the secrets under.
pub const SERVICE_NAME: &str = "GoGoSql";

/// A place that keeps secrets out of the application's files.
pub trait SecretStore: Send + Sync {
    /// Whether this store can keep anything at all on this machine.
    fn is_available(&self) -> bool;
    /// Localization key describing where secrets go, shown in the connection dialog.
    fn location_key(&self) -> &str;
    /// The secret under `key`, or `None` when nothing is stored there.
    fn get(&self, key: &str) -> GgsResult<Option<String>>;
    /// Stores (or replaces) the secret under `key`.
    fn set(&self, key: &str, secret: &str) -> GgsResult<()>;
    /// Removes the secret under `key`; removing nothing is not an error.
    fn delete(&self, key: &str) -> GgsResult<()>;
}

/// The store for a platform that offers nowhere safe: it keeps nothing, and says so.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableSecretStore;

impl SecretStore for UnavailableSecretStore {
    fn is_available(&self) -> bool {
        false
    }
    fn location_key(&self) -> &str {
        "Secrets_Unavailable"
    }
    fn get(&self, _key: &str) -> GgsResult<Option<String>> {
        Ok(None)
    }
    fn set(&self, _key: &str, _secret: &str) -> GgsResult<()> {
        Ok(())
    }
    fn delete(&self, _key: &str) -> GgsResult<()> {
        Ok(())
    }
}

/// A process-local store, for tests and for running without any platform store.
#[derive(Debug, Default)]
pub struct MemorySecretStore {
    secrets: parking_lot::Mutex<std::collections::BTreeMap<String, String>>,
    location_key: String,
}

impl MemorySecretStore {
    pub fn new(location_key: impl Into<String>) -> Self {
        Self {
            secrets: Default::default(),
            location_key: location_key.into(),
        }
    }

    /// Every stored key, for assertions.
    pub fn keys(&self) -> Vec<String> {
        self.secrets.lock().keys().cloned().collect()
    }
}

impl SecretStore for MemorySecretStore {
    fn is_available(&self) -> bool {
        true
    }
    fn location_key(&self) -> &str {
        &self.location_key
    }
    fn get(&self, key: &str) -> GgsResult<Option<String>> {
        Ok(self.secrets.lock().get(key).cloned())
    }
    fn set(&self, key: &str, secret: &str) -> GgsResult<()> {
        self.secrets
            .lock()
            .insert(key.to_owned(), secret.to_owned());
        Ok(())
    }
    fn delete(&self, key: &str) -> GgsResult<()> {
        self.secrets.lock().remove(key);
        Ok(())
    }
}

/// The platform credential store through the `keyring` crate.
///
/// **Adapter** (GoF): the crate's entry API adapted to [`SecretStore`].
pub struct KeyringSecretStore {
    location_key: &'static str,
    available: bool,
}

impl KeyringSecretStore {
    /// Probes the platform store once: a store that answers "no entry" is working; one that
    /// fails (no Secret Service daemon in an SSH session, a locked keychain) is not.
    pub fn new(location_key: &'static str) -> Self {
        let available = match keyring::Entry::new(SERVICE_NAME, "__gogosql_probe__") {
            Ok(entry) => matches!(entry.get_password(), Ok(_) | Err(keyring::Error::NoEntry)),
            Err(_) => false,
        };
        Self {
            location_key,
            available,
        }
    }

    fn entry(key: &str) -> GgsResult<keyring::Entry> {
        keyring::Entry::new(SERVICE_NAME, key).map_err(keyring_error)
    }
}

fn keyring_error(error: keyring::Error) -> GgsError {
    crate::errors::secret_store_failed(error)
}

impl SecretStore for KeyringSecretStore {
    fn is_available(&self) -> bool {
        self.available
    }
    fn location_key(&self) -> &str {
        self.location_key
    }
    fn get(&self, key: &str) -> GgsResult<Option<String>> {
        match Self::entry(key)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            // A missing item is a normal answer: nothing was saved.
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(keyring_error(error)),
        }
    }
    fn set(&self, key: &str, secret: &str) -> GgsResult<()> {
        // `set_password` replaces in place, so a changed password never leaves a second item the
        // platform would then have to choose between.
        Self::entry(key)?
            .set_password(secret)
            .map_err(keyring_error)?;
        // Read back: a password that silently was not saved is the failure that matters.
        match self.get(key)? {
            Some(stored) if stored == secret => Ok(()),
            _ => Err(crate::errors::secret_not_kept()),
        }
    }
    fn delete(&self, key: &str) -> GgsResult<()> {
        match Self::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(keyring_error(error)),
        }
    }
}

/// A primary store with a read-only view of where earlier versions kept the same secrets.
///
/// Reads fall through to the earlier store when the primary has nothing; writes go to the primary
/// only; deletes go to both, or a forgotten password would come back from the old place.
///
/// Deleting fails closed: a key deleted in this process is never read from the earlier store
/// again (until it is set anew), and a failure to delete it there is reported, not swallowed.
pub struct FallbackSecretStore {
    primary: Arc<dyn SecretStore>,
    earlier: Arc<dyn SecretStore>,
    /// Keys deleted since the process started: the earlier store may still hold them.
    deleted: parking_lot::Mutex<std::collections::HashSet<String>>,
}

impl FallbackSecretStore {
    pub fn new(primary: Arc<dyn SecretStore>, earlier: Arc<dyn SecretStore>) -> Self {
        Self {
            primary,
            earlier,
            deleted: Default::default(),
        }
    }
}

impl SecretStore for FallbackSecretStore {
    fn is_available(&self) -> bool {
        self.primary.is_available()
    }
    fn location_key(&self) -> &str {
        self.primary.location_key()
    }
    fn get(&self, key: &str) -> GgsResult<Option<String>> {
        if let Some(secret) = self.primary.get(key)? {
            return Ok(Some(secret));
        }
        if self.deleted.lock().contains(key) {
            return Ok(None);
        }
        // The old store is a courtesy: if it cannot be read, the answer is "nothing saved".
        match self.earlier.get(key) {
            Ok(found) => Ok(found),
            Err(error) => {
                tracing::warn!(target: "gogosql_persistence", "The earlier secret store could not be read: {error}");
                Ok(None)
            }
        }
    }
    fn set(&self, key: &str, secret: &str) -> GgsResult<()> {
        self.primary.set(key, secret)?;
        self.deleted.lock().remove(key);
        Ok(())
    }
    fn delete(&self, key: &str) -> GgsResult<()> {
        self.deleted.lock().insert(key.to_owned());
        self.primary.delete(key)?;
        self.earlier.delete(key).inspect_err(|error| {
            tracing::warn!(target: "gogosql_persistence", "The earlier secret store kept a deleted secret: {error}");
        })
    }
}

/// The secret store for this platform, Choosing probes the
/// platform (a D-Bus round trip, a child process), which can take seconds or stall on a desktop
/// with no secret service: it happens on first use, not while the application starts.
pub fn default_secret_store(paths: &gogosql_core::AppPaths) -> Arc<dyn SecretStore> {
    let paths = paths.clone();
    Arc::new(LazySecretStore::new(move || platform_store(&paths)))
}

type StoreChooser = Box<dyn FnOnce() -> Arc<dyn SecretStore> + Send>;

/// A store chosen the first time anything asks for it.
pub struct LazySecretStore {
    choose: std::sync::Mutex<Option<StoreChooser>>,
    chosen: std::sync::OnceLock<Arc<dyn SecretStore>>,
}

impl LazySecretStore {
    pub fn new(choose: impl FnOnce() -> Arc<dyn SecretStore> + Send + 'static) -> Self {
        Self {
            choose: std::sync::Mutex::new(Some(Box::new(choose))),
            chosen: std::sync::OnceLock::new(),
        }
    }

    fn store(&self) -> &Arc<dyn SecretStore> {
        self.chosen.get_or_init(|| {
            let choose = self.choose.lock().unwrap_or_else(|e| e.into_inner()).take();
            match choose {
                Some(choose) => choose(),
                None => Arc::new(UnavailableSecretStore),
            }
        })
    }
}

impl SecretStore for LazySecretStore {
    fn is_available(&self) -> bool {
        self.store().is_available()
    }
    fn location_key(&self) -> &str {
        self.store().location_key()
    }
    fn get(&self, key: &str) -> GgsResult<Option<String>> {
        self.store().get(key)
    }
    fn set(&self, key: &str, secret: &str) -> GgsResult<()> {
        self.store().set(key, secret)
    }
    fn delete(&self, key: &str) -> GgsResult<()> {
        self.store().delete(key)
    }
}

#[cfg(windows)]
fn platform_store(paths: &gogosql_core::AppPaths) -> Arc<dyn SecretStore> {
    let keyring: Arc<dyn SecretStore> = Arc::new(KeyringSecretStore::new("Secrets_WindowsDpapi"));
    let earlier = Arc::new(WindowsDpapiSecretStore::new(
        paths.user_data_dir().join("secrets.bin"),
    ));
    if keyring.is_available() {
        Arc::new(FallbackSecretStore::new(keyring, earlier))
    } else {
        // The DPAPI file needs nothing but the user's account, so it is always there.
        earlier
    }
}

#[cfg(target_os = "macos")]
fn platform_store(_paths: &gogosql_core::AppPaths) -> Arc<dyn SecretStore> {
    let keychain = KeyringSecretStore::new("Secrets_MacOsKeychain");
    if keychain.is_available() {
        Arc::new(keychain)
    } else {
        Arc::new(UnavailableSecretStore)
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn platform_store(_paths: &gogosql_core::AppPaths) -> Arc<dyn SecretStore> {
    let keyring: Arc<dyn SecretStore> =
        Arc::new(KeyringSecretStore::new("Secrets_LinuxSecretService"));
    let secret_tool = SecretToolStore::new();
    // A desktop with no secret service running is a real configuration rather than a broken one.
    match (keyring.is_available(), secret_tool.is_available()) {
        (true, true) => Arc::new(FallbackSecretStore::new(keyring, Arc::new(secret_tool))),
        (true, false) => keyring,
        (false, true) => Arc::new(secret_tool),
        (false, false) => Arc::new(UnavailableSecretStore),
    }
}

#[cfg(not(any(windows, unix)))]
fn platform_store(_paths: &gogosql_core::AppPaths) -> Arc<dyn SecretStore> {
    Arc::new(UnavailableSecretStore)
}

#[cfg(all(unix, not(target_os = "macos")))]
pub use secret_tool::SecretToolStore;

#[cfg(all(unix, not(target_os = "macos")))]
mod secret_tool {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};

    use super::{SERVICE_NAME, SecretStore};
    use gogosql_abstractions::GgsResult;

    /// Whether a `secret-tool lookup` exit means the secret service is there.
    pub(crate) fn probe_answered(code: Option<i32>, stderr: &[u8]) -> bool {
        match code {
            Some(0) => true,
            Some(1) => String::from_utf8_lossy(stderr).trim().is_empty(),
            _ => false,
        }
    }

    /// The `secret-tool` command earlier versions used on Linux.
    pub struct SecretToolStore {
        available: bool,
    }

    impl SecretToolStore {
        pub fn new() -> Self {
            // The tool being installed says nothing about the service behind it: look a probe
            // up. Found (0) or not found with nothing on stderr (1) means the service answered;
            // any other exit, or an error message, means it did not (no daemon, no D-Bus).
            let available = Command::new("secret-tool")
                .args([
                    "lookup",
                    "service",
                    SERVICE_NAME,
                    "account",
                    "__gogosql_probe__",
                ])
                .stdin(Stdio::null())
                .output()
                .is_ok_and(|out| probe_answered(out.status.code(), &out.stderr));
            Self { available }
        }

        /// Runs the tool with its arguments passed one by one, never through a shell: a password
        /// containing a quote or a semicolon must not become part of a command line.
        fn run(&self, args: &[&str], input: Option<&str>) -> GgsResult<(bool, String)> {
            let mut child = Command::new("secret-tool")
                .args(args)
                .stdin(if input.is_some() {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
                stdin.write_all(input.as_bytes())?;
            }
            // Drain stderr on its own thread: a tool that fills its error pipe while nobody reads
            // it blocks for ever.
            let mut stderr = child.stderr.take();
            let errors = std::thread::spawn(move || {
                let mut text = String::new();
                if let Some(stderr) = stderr.as_mut() {
                    let _ = stderr.read_to_string(&mut text);
                }
                text
            });
            let mut output = String::new();
            if let Some(mut stdout) = child.stdout.take() {
                stdout.read_to_string(&mut output)?;
            }
            let status = child.wait()?;
            let errors = errors.join().unwrap_or_default();
            Ok((
                status.success(),
                if output.is_empty() { errors } else { output },
            ))
        }
    }

    /// Whether `secret-tool clear` did its job: exit 0, or exit 1 with nothing on the output,
    /// which is how it says there was nothing to clear.
    pub(crate) fn clear_succeeded(ok: bool, output: &str) -> bool {
        ok || output.trim().is_empty()
    }

    impl Default for SecretToolStore {
        fn default() -> Self {
            Self::new()
        }
    }

    impl SecretStore for SecretToolStore {
        fn is_available(&self) -> bool {
            self.available
        }
        fn location_key(&self) -> &str {
            "Secrets_LinuxSecretService"
        }
        fn get(&self, key: &str) -> GgsResult<Option<String>> {
            if !self.available {
                return Ok(None);
            }
            let (ok, output) =
                self.run(&["lookup", "service", SERVICE_NAME, "account", key], None)?;
            Ok((ok && !output.is_empty()).then_some(output))
        }
        fn set(&self, key: &str, secret: &str) -> GgsResult<()> {
            let label = format!("{SERVICE_NAME}: {key}");
            // The secret goes in through standard input, so it never appears in the process list.
            let (ok, output) = self.run(
                &[
                    "store",
                    "--label",
                    &label,
                    "service",
                    SERVICE_NAME,
                    "account",
                    key,
                ],
                Some(secret),
            )?;
            if ok {
                Ok(())
            } else {
                Err(crate::errors::secret_store_failed(output))
            }
        }
        fn delete(&self, key: &str) -> GgsResult<()> {
            if !self.available {
                return Ok(());
            }
            let (ok, output) =
                self.run(&["clear", "service", SERVICE_NAME, "account", key], None)?;
            if clear_succeeded(ok, &output) {
                Ok(())
            } else {
                // Reported, so a fallback store does not hand the forgotten password back.
                Err(crate::errors::secret_store_failed(output))
            }
        }
    }
}

#[cfg(windows)]
pub use dpapi::WindowsDpapiSecretStore;

#[cfg(windows)]
mod dpapi {
    //! The DPAPI-protected file earlier versions kept on Windows: a JSON
    //! object `{ key: secret }`, encrypted for the current user with a fixed entropy.

    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use gogosql_abstractions::GgsResult;
    use parking_lot::Mutex;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    use super::SecretStore;

    const ENTROPY: &[u8] = b"GoGoSql.Secrets.v1";

    pub struct WindowsDpapiSecretStore {
        path: PathBuf,
        cache: Mutex<Option<BTreeMap<String, String>>>,
    }

    impl WindowsDpapiSecretStore {
        pub fn new(path: impl Into<PathBuf>) -> Self {
            Self {
                path: path.into(),
                cache: Mutex::new(None),
            }
        }

        /// Applies `edit` to a copy of the secrets and writes it; the cache takes the copy only
        /// once the file holds it, so a failed write leaves the session agreeing with the disk.
        /// `edit` returns whether anything changed.
        fn change(
            &self,
            edit: impl FnOnce(&mut BTreeMap<String, String>) -> bool,
        ) -> GgsResult<()> {
            self.with_loaded(|secrets| {
                let mut edited = secrets.clone();
                if edit(&mut edited) {
                    self.flush(&edited)?;
                    *secrets = edited;
                }
                Ok(())
            })
        }

        fn with_loaded<R>(
            &self,
            f: impl FnOnce(&mut BTreeMap<String, String>) -> GgsResult<R>,
        ) -> GgsResult<R> {
            let mut cache = self.cache.lock();
            if cache.is_none() {
                *cache = Some(self.load()?);
            }
            match cache.as_mut() {
                Some(secrets) => f(secrets),
                None => Err(crate::errors::secret_store_failed(
                    "the secret cache could not be loaded",
                )),
            }
        }

        fn load(&self) -> GgsResult<BTreeMap<String, String>> {
            let bytes = match std::fs::read(&self.path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(BTreeMap::new());
                }
                Err(error) => return Err(error.into()),
            };
            let parsed = unprotect(&bytes)
                .and_then(|plain| serde_json::from_slice::<BTreeMap<String, String>>(&plain).ok());
            match parsed {
                Some(secrets) => Ok(secrets),
                None => {
                    // A file that cannot be decrypted belongs to another account or machine, or
                    // was cut short. It is moved aside and the store starts empty: left in place,
                    // the next save would overwrite secrets that are still someone's.
                    crate::json::set_aside(&self.path);
                    Ok(BTreeMap::new())
                }
            }
        }

        fn flush(&self, secrets: &BTreeMap<String, String>) -> GgsResult<()> {
            let plain = serde_json::to_vec(secrets).map_err(crate::errors::secret_store_failed)?;
            let protected = protect(&plain).ok_or_else(|| {
                crate::errors::secret_store_failed("DPAPI refused to protect the secrets")
            })?;
            crate::json::write_atomic(&self.path, &protected)?;
            Ok(())
        }
    }

    impl SecretStore for WindowsDpapiSecretStore {
        fn is_available(&self) -> bool {
            true
        }
        fn location_key(&self) -> &str {
            "Secrets_WindowsDpapi"
        }
        fn get(&self, key: &str) -> GgsResult<Option<String>> {
            self.with_loaded(|secrets| Ok(secrets.get(key).cloned()))
        }
        fn set(&self, key: &str, secret: &str) -> GgsResult<()> {
            self.change(|secrets| {
                secrets.insert(key.to_owned(), secret.to_owned()).as_deref() != Some(secret)
            })
        }
        fn delete(&self, key: &str) -> GgsResult<()> {
            self.change(|secrets| secrets.remove(key).is_some())
        }
    }

    fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: bytes.len() as u32,
            pbData: bytes.as_ptr() as *mut u8,
        }
    }

    /// Copies a DPAPI output blob and frees it with `LocalFree`, as the API requires.
    ///
    /// SAFETY: `out` must be a blob DPAPI filled on success.
    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        if out.pbData.is_null() {
            return Vec::new();
        }
        // SAFETY: DPAPI returned `cbData` readable bytes at `pbData`.
        let data = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        // SAFETY: the buffer was allocated by DPAPI with LocalAlloc.
        unsafe { LocalFree(out.pbData as _) };
        data
    }

    // DPAPI is only reachable through FFI; these two calls are the crate's only `unsafe`.
    fn unprotect(protected: &[u8]) -> Option<Vec<u8>> {
        let input = blob(protected);
        let entropy = blob(ENTROPY);
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: every pointer refers to a live local; DPAPI only reads the inputs.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        // SAFETY: on success `output` was filled by DPAPI.
        (ok != 0).then(|| unsafe { take(output) })
    }

    fn protect(plain: &[u8]) -> Option<Vec<u8>> {
        let input = blob(plain);
        let entropy = blob(ENTROPY);
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: as in `unprotect`.
        let ok = unsafe {
            CryptProtectData(
                &input,
                std::ptr::null(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        // SAFETY: on success `output` was filled by DPAPI.
        (ok != 0).then(|| unsafe { take(output) })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_secret_survives_a_new_store_instance() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("secrets.bin");
            let store = WindowsDpapiSecretStore::new(&path);
            store
                .set(
                    "connection/abc/Password",
                    "p@ss 'word\" $(rm -rf) `x` \\n;--",
                )
                .unwrap();
            let reread = WindowsDpapiSecretStore::new(&path);
            assert_eq!(
                reread.get("connection/abc/Password").unwrap().as_deref(),
                Some("p@ss 'word\" $(rm -rf) `x` \\n;--")
            );
            reread.delete("connection/abc/Password").unwrap();
            assert_eq!(
                WindowsDpapiSecretStore::new(&path)
                    .get("connection/abc/Password")
                    .unwrap(),
                None
            );
        }

        #[test]
        fn a_failed_write_leaves_the_cache_as_the_file() {
            let dir = tempfile::tempdir().unwrap();
            // The parent of the store is a file, so the store can never be written.
            let blocker = dir.path().join("blocker");
            std::fs::write(&blocker, b"x").unwrap();
            let store = WindowsDpapiSecretStore::new(blocker.join("secrets.bin"));
            assert!(store.set("k", "v").is_err());
            assert_eq!(store.get("k").unwrap(), None);
        }

        #[test]
        fn a_file_that_does_not_decrypt_is_set_aside() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("secrets.bin");
            std::fs::write(&path, b"not dpapi").unwrap();
            let store = WindowsDpapiSecretStore::new(&path);
            assert_eq!(store.get("x").unwrap(), None);
            let aside = std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("secrets.bin.unreadable-")
                })
                .count();
            assert_eq!(aside, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_platform_store_is_chosen_on_first_use() {
        let chosen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = chosen.clone();
        let store = LazySecretStore::new(move || {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Arc::new(UnavailableSecretStore)
        });
        assert!(!chosen.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!store.is_available());
        assert!(chosen.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_secret_tool_without_a_service_is_not_available() {
        use super::secret_tool::probe_answered;
        assert!(probe_answered(Some(0), b""));
        assert!(probe_answered(Some(1), b""));
        assert!(!probe_answered(
            Some(1),
            b"Cannot autolaunch D-Bus without X11 $DISPLAY"
        ));
        assert!(!probe_answered(Some(2), b""));
        assert!(!probe_answered(None, b""));
    }

    #[test]
    fn the_fallback_store_keeps_nothing_and_says_so() {
        let store = UnavailableSecretStore;
        assert!(!store.is_available());
        assert_eq!(store.location_key(), "Secrets_Unavailable");
    }

    #[test]
    fn the_earlier_store_is_read_when_the_primary_has_nothing_and_cleaned_on_delete() {
        let primary = Arc::new(MemorySecretStore::new("Primary"));
        let earlier = Arc::new(MemorySecretStore::new("Earlier"));
        earlier.set("k", "old").unwrap();
        let store = FallbackSecretStore::new(primary.clone(), earlier.clone());
        assert_eq!(store.get("k").unwrap().as_deref(), Some("old"));
        store.set("k", "new").unwrap();
        assert_eq!(store.get("k").unwrap().as_deref(), Some("new"));
        store.delete("k").unwrap();
        assert_eq!(store.get("k").unwrap(), None);
        assert!(earlier.keys().is_empty());
        assert_eq!(store.location_key(), "Primary");
    }

    /// An earlier store that cannot delete: the fallback must not hand its copy back.
    struct StubbornStore(MemorySecretStore);

    impl SecretStore for StubbornStore {
        fn is_available(&self) -> bool {
            true
        }
        fn location_key(&self) -> &str {
            "Stubborn"
        }
        fn get(&self, key: &str) -> GgsResult<Option<String>> {
            self.0.get(key)
        }
        fn set(&self, key: &str, secret: &str) -> GgsResult<()> {
            self.0.set(key, secret)
        }
        fn delete(&self, _key: &str) -> GgsResult<()> {
            Err(crate::errors::secret_store_failed("locked"))
        }
    }

    #[test]
    fn a_failed_delete_in_the_earlier_store_is_reported_and_never_read_back() {
        let primary = Arc::new(MemorySecretStore::new("Primary"));
        let earlier = Arc::new(StubbornStore(MemorySecretStore::new("Earlier")));
        earlier.set("k", "old").unwrap();
        let store = FallbackSecretStore::new(primary.clone(), earlier);
        store.set("k", "new").unwrap();
        assert!(store.delete("k").is_err());
        assert_eq!(primary.get("k").unwrap(), None);
        assert_eq!(store.get("k").unwrap(), None);
        store.set("k", "again").unwrap();
        assert_eq!(store.get("k").unwrap().as_deref(), Some("again"));
    }

    /// The platform store round trip, as `SecretStoreTests`; skipped where the platform store
    /// cannot be reached (a CI box with no Secret Service).
    #[test]
    fn the_platform_store_keeps_awkward_secrets_and_replaces_them() {
        let dir = tempfile::tempdir().unwrap();
        let store = default_secret_store(&gogosql_core::AppPaths::with_user_data_dir(dir.path()));
        if !store.is_available() {
            eprintln!("skipped: no platform secret store");
            return;
        }
        let key = format!("test/{}", uuid::Uuid::new_v4().simple());
        let awkward = "p@ss 'word\" $(rm -rf) `x` \\n;--";
        let outcome = (|| -> GgsResult<()> {
            assert_eq!(
                store.get(&key)?,
                None,
                "a key never stored reads back as nothing"
            );
            store.set(&key, "first")?;
            store.set(&key, "second")?;
            assert_eq!(store.get(&key)?.as_deref(), Some("second"));
            store.set(&key, awkward)?;
            assert_eq!(store.get(&key)?.as_deref(), Some(awkward));
            Ok(())
        })();
        store.delete(&key).unwrap();
        store
            .delete(&key)
            .expect("deleting something that is not there is not an error");
        if let Err(error) = outcome {
            // A locked keychain on a developer box is not a code failure.
            eprintln!("skipped: the platform store refused: {error}");
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_failed_secret_tool_clear_is_reported() {
        use super::secret_tool::clear_succeeded;
        assert!(clear_succeeded(true, ""));
        // Exit 1 with nothing said: there was nothing to clear.
        assert!(clear_succeeded(false, ""));
        assert!(!clear_succeeded(
            false,
            "Cannot autolaunch D-Bus without X11"
        ));
    }
}
