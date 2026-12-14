//! Per-user Core buckets. Only a marker goes on disk for an authenticated profile.
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use anyhow::{Context, Result, bail};
use rune::credentials::Credentials;
use stremio_core::{constants::PROFILE_STORAGE_KEY, runtime::EnvError};
use tempfile::NamedTempFile;

const SERVICE: &str = "org.stremio-rune.desktop.profile";
const KEYRING: &[u8] = b"keyring-v1";
const LOGOUT_PENDING: &[u8] = b"logout-pending-v1\n";
static STORE: OnceLock<Store> = OnceLock::new();

pub(super) struct Store {
    pub(super) drafts: super::drafts::Journal,
    directory: PathBuf,
    secrets: Credentials,
    _lock: File,
    temporary: Mutex<Option<tempfile::TempDir>>,
}

pub(super) fn initialize(ephemeral: bool) -> Result<()> {
    let temp = ephemeral.then(tempfile::tempdir).transpose()?;
    let base = match &temp {
        Some(temp) => temp.path().to_owned(),
        None => dirs::data_local_dir().context("No local data directory")?,
    };
    let secrets = if ephemeral {
        Credentials::memory()
    } else {
        Credentials::system()
    };
    let mut store = Store::open(&base, secrets)?;
    store.temporary = Mutex::new(temp);
    if STORE.set(store).is_err() {
        bail!("The Stremio Core store is already open");
    }
    Ok(())
}

pub(super) fn store() -> &'static Store {
    STORE
        .get()
        .expect("initialize Core storage before building the model")
}

pub(super) fn finish() {
    // Static stores do not run Drop on process exit.
    if let Some(store) = STORE.get() {
        store
            .temporary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
}

pub(super) fn directory() -> &'static Path {
    &store().directory
}

impl Store {
    fn open(base: &Path, secrets: Credentials) -> Result<Self> {
        let directory = base.join("stremio-rune");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .context("Cannot create the Stremio Rune data directory")?;
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(directory.join("app.lock"))?;
        lock.try_lock()
            .context("Stremio Rune is already running. Close the other window first.")?;
        Ok(Self {
            drafts: Default::default(),
            directory,
            secrets,
            _lock: lock,
            temporary: Mutex::new(None),
        })
    }

    fn path(&self, key: &str) -> Result<PathBuf, EnvError> {
        if key.is_empty() || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return Err(EnvError::StorageUnavailable);
        }
        Ok(self.directory.join(format!("{key}.json")))
    }

    pub(super) fn read(&self, key: &str) -> Result<Option<Vec<u8>>, EnvError> {
        let bytes = match fs::read(self.path(key)?) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(EnvError::StorageReadError(error.to_string())),
        };
        if key == PROFILE_STORAGE_KEY
            && let Some(guest) = bytes.strip_prefix(LOGOUT_PENDING)
        {
            let guest = (!guest.is_empty()).then_some(guest);
            self.finish_logout(&self.path(key)?, guest)?;
            return Ok(guest.map(<[u8]>::to_vec));
        }
        if key == PROFILE_STORAGE_KEY && bytes == KEYRING {
            let account = self.secrets.read(SERVICE).map_err(|_| {
                EnvError::StorageReadError(
                    "Unlock the Linux keyring and reopen Stremio Rune.".into(),
                )
            })?;
            let account=account.ok_or_else(||EnvError::StorageReadError(
                "Your profile is missing from the Linux keyring. Check that the correct keyring is unlocked and try again.".into()))?;
            return Ok(Some(account.secret().to_vec()));
        }
        Ok(Some(bytes))
    }

    pub(super) fn write(&self, key: &str, bytes: Option<&[u8]>) -> Result<(), EnvError> {
        let path = self.path(key)?;
        let profile = key == PROFILE_STORAGE_KEY;
        let stored = if profile
            && let Some(data) = bytes
            && {
                let value = serde_json::from_slice::<serde_json::Value>(data)?;
                !value["auth"].is_null() || !value["masterKey"].is_null()
            } {
            self.secrets.write(SERVICE, "Stremio", data).map_err(|_| {
                EnvError::StorageWriteError(
                    "Cannot save sign-in. Unlock your Linux keyring or enable Secret Service."
                        .into(),
                )
            })?;
            Some(KEYRING)
        } else {
            bytes
        };

        if profile && stored != Some(KEYRING) {
            // Local changes can contain configured URLs. They must never
            // reach either the plain guest file or a logout marker.
            if let Some(data) = stored
                && serde_json::from_slice::<serde_json::Value>(data)?
                    .get("runePendingAddons")
                    .is_some()
            {
                return Err(EnvError::StorageWriteError(
                    "Cannot store account drafts as guest data".into(),
                ));
            }
            let previous = match fs::read(&path) {
                Ok(data) => data,
                Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(EnvError::StorageReadError(e.to_string())),
            };
            if previous == KEYRING || previous.starts_with(LOGOUT_PENDING) {
                // Never restore an old login after logout. Persist the guest state
                // with a retry marker before asking the keyring to remove it.
                let pending = [LOGOUT_PENDING, stored.unwrap_or_default()].concat();
                self.store_file(&path, Some(&pending))?;
                return self.finish_logout(&path, stored);
            }
        }
        self.store_file(&path, stored)
    }

    fn finish_logout(&self, path: &Path, guest: Option<&[u8]>) -> Result<(), EnvError> {
        self.secrets.delete(SERVICE).map_err(|_| {
            EnvError::StorageWriteError(
                "Unlock your Linux keyring and retry to finish clearing the saved profile.".into(),
            )
        })?;
        self.store_file(path, guest)
    }

    fn store_file(&self, path: &Path, stored: Option<&[u8]>) -> Result<(), EnvError> {
        let error = |e: io::Error| EnvError::StorageWriteError(e.to_string());
        if let Some(data) = stored {
            let mut temp = NamedTempFile::new_in(&self.directory).map_err(error)?;
            temp.write_all(data).map_err(error)?;
            temp.as_file().sync_all().map_err(error)?;
            temp.persist(path).map_err(|e| error(e.error))?;
        } else if let Err(e) = fs::remove_file(path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(error(e));
        }
        if path.file_name().is_some_and(|name| name == "profile.json") {
            File::open(&self.directory)
                .and_then(|dir| dir.sync_all())
                .map_err(error)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn missing_keyring_entry_never_silently_resets_the_signed_in_profile() {
        let base = tempfile::tempdir().unwrap();
        let store = Store::open(base.path(), Credentials::memory()).unwrap();
        let file = store.path(PROFILE_STORAGE_KEY).unwrap();
        std::fs::write(&file, KEYRING).unwrap();
        assert!(matches!(
            store.read(PROFILE_STORAGE_KEY),
            Err(EnvError::StorageReadError(_))
        ));
        assert_eq!(std::fs::read(file).unwrap(), KEYRING);
    }

    #[test]
    fn signed_in_profile_never_reaches_disk_and_logout_clears_the_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Credentials::memory()).unwrap();
        let profile = br#"{"auth":{"key":"testing"},"addons":[]}"#;
        store.write("profile", Some(profile)).unwrap();
        assert_eq!(fs::read(store.path("profile").unwrap()).unwrap(), KEYRING);
        assert_eq!(store.read("profile").unwrap().unwrap(), profile);
        store.write("profile", Some(br#"{"auth":null}"#)).unwrap();
        assert!(store.secrets.read(SERVICE).unwrap().is_none());
        assert_eq!(store.read("profile").unwrap().unwrap(), br#"{"auth":null}"#);
    }

    #[test]
    fn interrupted_logout_retries_deletion_and_never_restores_the_old_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Credentials::memory()).unwrap();
        for guest in [Some(br#"{"auth":null}"#.as_slice()), None] {
            store
                .write(PROFILE_STORAGE_KEY, Some(br#"{"auth":{"key":"sample"}}"#))
                .unwrap();
            let path = store.path(PROFILE_STORAGE_KEY).unwrap();
            fs::write(&path, [LOGOUT_PENDING, guest.unwrap_or_default()].concat()).unwrap();
            assert!(store.secrets.read(SERVICE).unwrap().is_some());
            assert_eq!(store.read(PROFILE_STORAGE_KEY).unwrap().as_deref(), guest);
            assert!(store.secrets.read(SERVICE).unwrap().is_none());
            assert_eq!(fs::read(path).ok().as_deref(), guest);
        }
    }

    // tests/keyring.sh starts fresh processes on a disposable bus.
    #[test]
    #[ignore = "requires the isolated Linux Secret Service from tests/keyring.sh"]
    fn private_secret_service() {
        let root =
            PathBuf::from(std::env::var_os("RUNE_TEST_BUS_ROOT").expect("use tests/keyring.sh"));
        assert!(root.starts_with(std::env::temp_dir()));
        let phase = std::env::var("RUNE_TEST_PHASE");
        let bus = if phase.as_deref() == Ok("offline") {
            "offline-bus"
        } else {
            "bus"
        };
        assert_eq!(
            std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
            format!("unix:path={}/{bus}", root.display())
        );
        assert_eq!(dirs::data_local_dir().unwrap(), root.join("data"));
        let keyring = Credentials::system();
        assert!(keyring.is_persistent());
        let store = Store::open(&root.join("data"), keyring).unwrap();
        let data=serde_json::to_vec(&serde_json::json!({"auth":{"key":"synthetic"},"addons":[],"metadata":"x".repeat(128*1024)})).unwrap();
        match phase.as_deref() {
            Ok("offline") => {
                assert!(
                    store
                        .write(PROFILE_STORAGE_KEY, Some(br#"{"auth":null}"#))
                        .is_err()
                );
                let bytes = fs::read(store.path(PROFILE_STORAGE_KEY).unwrap()).unwrap();
                assert_eq!(
                    bytes.strip_prefix(LOGOUT_PENDING),
                    Some(br#"{"auth":null}"#.as_slice())
                );
                assert!(store.read(PROFILE_STORAGE_KEY).is_err());
            }
            Ok("recover") => {
                assert!(store.secrets.read(SERVICE).unwrap().is_some());
                assert_eq!(
                    store.read(PROFILE_STORAGE_KEY).unwrap().unwrap(),
                    br#"{"auth":null}"#
                );
                assert!(store.secrets.read(SERVICE).unwrap().is_none());
            }
            Ok("save") => {
                assert!(store.secrets.read(SERVICE).unwrap().is_none());
                store
                    .write(PROFILE_STORAGE_KEY, Some(br#"{"auth":{"key":"before"}}"#))
                    .unwrap();
                store.write(PROFILE_STORAGE_KEY, Some(&data)).unwrap();
                assert_eq!(
                    fs::read(store.path(PROFILE_STORAGE_KEY).unwrap()).unwrap(),
                    KEYRING
                );
            }
            Ok("restore") => {
                assert_eq!(
                    store
                        .read(PROFILE_STORAGE_KEY)
                        .unwrap()
                        .as_deref()
                        .map(|b| b == data),
                    Some(true)
                );
                store
                    .write(PROFILE_STORAGE_KEY, Some(br#"{"auth":null}"#))
                    .unwrap();
            }
            Ok("guest") => {
                assert!(store.secrets.read(SERVICE).unwrap().is_none());
                assert_eq!(
                    store.read(PROFILE_STORAGE_KEY).unwrap().unwrap(),
                    br#"{"auth":null}"#
                );
            }
            _ => panic!("invalid test phase"),
        }
    }

    #[test]
    fn state_is_private_atomic_and_locked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Credentials::memory()).unwrap();
        assert!(Store::open(dir.path(), Credentials::memory()).is_err());
        assert!(store.read("../outside").is_err());
        store.write("library", Some(b"old")).unwrap();
        store.write("library", Some(b"new")).unwrap();
        let file = store.path("library").unwrap();
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(fs::read(file).unwrap(), b"new");
        store.write("library", None).unwrap();
        assert!(store.read("library").unwrap().is_none());
    }
}
