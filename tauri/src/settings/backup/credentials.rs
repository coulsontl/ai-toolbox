//! System credential store access for the optional backup encryption password.
//!
//! The password never enters AppSettings, backups, logs, or the frontend. Only the
//! on/off flag lives in settings; the secret itself is stored under a fixed service +
//! account in the OS credential store (Windows Credential Manager, macOS Keychain,
//! Linux Secret Service). Reads/writes are blocking OS calls, so async callers wrap
//! them in `spawn_blocking`.

#[cfg(feature = "desktop")]
use keyring::Entry;
use std::sync::Mutex;

#[cfg(feature = "desktop")]
const SERVICE: &str = "AI Toolbox";
#[cfg(feature = "desktop")]
const ACCOUNT: &str = "backup-encryption";
#[cfg(not(feature = "desktop"))]
const HEADLESS_CREDENTIAL_KEY: &str = "backup:encryption";
static PASSWORD_STORE_LOCK: Mutex<()> = Mutex::new(());

/// One password store boundary for production and isolated save/rollback tests.
pub(crate) trait PasswordStore {
    fn read_password(&self) -> Result<Option<String>, String>;
    fn store_password(&self, password: &str) -> Result<(), String>;
    fn delete_password(&self) -> Result<(), String>;
}

struct SystemPasswordStore;

/// Serialize the complete password/settings update with ordinary password reads.
/// An automatic backup must not observe a password before its settings commit.
pub(crate) fn with_password_store<T>(
    operation: impl FnOnce(&dyn PasswordStore) -> Result<T, String>,
) -> Result<T, String> {
    let _guard = PASSWORD_STORE_LOCK.lock().map_err(|_| {
        backup_error(
            "CREDENTIAL_STORE",
            "settings.backupSettings.encryption.errors.credentialStore",
            "backup password store is unavailable",
        )
    })?;
    operation(&SystemPasswordStore)
}

#[cfg(feature = "desktop")]
fn entry() -> Result<Entry, String> {
    Entry::new(SERVICE, ACCOUNT).map_err(|error| {
        backup_error(
            "CREDENTIAL_STORE",
            "settings.backupSettings.encryption.errors.credentialStore",
            &error.to_string(),
        )
    })
}

/// Read the stored password. `Ok(None)` means no password has been set on this machine.
pub fn read_password() -> Result<Option<String>, String> {
    with_password_store(|store| store.read_password())
}

#[cfg(feature = "desktop")]
impl PasswordStore for SystemPasswordStore {
    fn read_password(&self) -> Result<Option<String>, String> {
        match entry()?.get_password() {
            Ok(password) => Ok(Some(password)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(backup_error(
                "CREDENTIAL_STORE",
                "settings.backupSettings.encryption.errors.credentialStore",
                &error.to_string(),
            )),
        }
    }

    /// Store or replace the password. An empty password is rejected — clearing happens by
    /// disabling the encryption switch, not by storing an empty secret.
    fn store_password(&self, password: &str) -> Result<(), String> {
        if password.is_empty() {
            return Err(backup_error(
                "CREDENTIAL_STORE",
                "settings.backupSettings.encryption.errors.passwordEmpty",
                "empty backup encryption password",
            ));
        }
        entry()?.set_password(password).map_err(|error| {
            backup_error(
                "CREDENTIAL_STORE",
                "settings.backupSettings.encryption.errors.credentialStore",
                &error.to_string(),
            )
        })
    }

    /// Remove the stored password entirely (used when rolling back a failed save that
    /// had no previous credential).
    fn delete_password(&self) -> Result<(), String> {
        entry()?.delete_credential().or_else(|error| match error {
            // Already gone is fine for rollback purposes.
            keyring::Error::NoEntry => Ok(()),
            other => Err(backup_error(
                "CREDENTIAL_STORE",
                "settings.backupSettings.encryption.errors.credentialStore",
                &other.to_string(),
            )),
        })
    }
}

#[cfg(not(feature = "desktop"))]
fn headless_store_error(error: impl std::fmt::Display) -> String {
    backup_error(
        "CREDENTIAL_STORE",
        "settings.backupSettings.encryption.errors.credentialStore",
        &error.to_string(),
    )
}

/// Headless deployments have no OS keyring; the backup password lives in the
/// encrypted file credential store under the configured data directory.
#[cfg(not(feature = "desktop"))]
impl PasswordStore for SystemPasswordStore {
    fn read_password(&self) -> Result<Option<String>, String> {
        crate::host::file_credential_store()
            .get(HEADLESS_CREDENTIAL_KEY)
            .map_err(headless_store_error)
    }

    fn store_password(&self, password: &str) -> Result<(), String> {
        if password.is_empty() {
            return Err(backup_error(
                "CREDENTIAL_STORE",
                "settings.backupSettings.encryption.errors.passwordEmpty",
                "empty backup encryption password",
            ));
        }
        crate::host::file_credential_store()
            .set(HEADLESS_CREDENTIAL_KEY, password)
            .map_err(headless_store_error)
    }

    fn delete_password(&self) -> Result<(), String> {
        crate::host::file_credential_store()
            .delete(HEADLESS_CREDENTIAL_KEY)
            .map_err(headless_store_error)
    }
}

/// Build the JSON error payload shared by backup commands. `detail` never contains
/// passwords or tokens; it is a short technical reason for logs and the UI.
pub fn backup_error(error_type: &str, suggestion_key: &str, detail: &str) -> String {
    serde_json::json!({
        "type": error_type,
        "message": detail,
        "suggestion": suggestion_key,
    })
    .to_string()
}
