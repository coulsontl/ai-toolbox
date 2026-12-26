//! Antigravity CLI (`agy`) credential-store bridge.
//!
//! `agy` keeps its single global sign-in in the OS credential store entry
//! `gemini:antigravity`:
//!
//! * **Windows** — Credential Manager, target `gemini:antigravity`, user name
//!   `antigravity`, raw UTF-8 JSON (max 2560 bytes).
//! * **macOS** — Keychain, service `gemini`, account `antigravity`, value is
//!   `go-keyring-base64:` + base64 JSON. `agy` writes it through
//!   `/usr/bin/security`, so doing the same avoids extra authorization prompts.
//! * **Linux** — Secret Service. The CLI (`go-keyring`) uses the `login`
//!   collection while the desktop app uses the default collection, so reads
//!   check `login` first and writes update every existing copy.
//!
//! The OS credential store is the only read source. Two fallback files
//! (`~/.gemini/jetski-standalone-oauth-token` and
//! `<cli_root>/antigravity-oauth-token`) are synced after a verified write, but
//! only when they already exist; they are never created from scratch and never
//! read as the current login.

use std::path::{Path, PathBuf};

use base64::Engine as _;

const GO_KEYRING_BASE64_PREFIX: &str = "go-keyring-base64:";
#[cfg(any(all(feature = "desktop", target_os = "windows"), test))]
const WINDOWS_CREDENTIAL_MAX_BLOB_BYTES: usize = 5 * 512;
pub const DESKTOP_FALLBACK_FILE: &str = "jetski-standalone-oauth-token";
pub const CLI_FALLBACK_TOKEN_FILE: &str = "antigravity-oauth-token";
pub const DESKTOP_CREDENTIAL_SCOPE_FILE: &str = "credential-user-scope";

/// Credential-store target/account name used by `agy`.
#[cfg(any(all(feature = "desktop", target_os = "windows"), test))]
pub const ANTIGRAVITY_CREDENTIAL_TARGET: &str = "gemini:antigravity";
/// Service part of the macOS Keychain `service`/`account` pair.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub const ANTIGRAVITY_CREDENTIAL_SERVICE: &str = "gemini";
/// Account part of the macOS Keychain `service`/`account` pair.
#[cfg(any(feature = "desktop", test))]
pub const ANTIGRAVITY_CREDENTIAL_ACCOUNT: &str = "antigravity";

/// Injectable boundary for account-switch round trips without touching real
/// logins.
pub(crate) trait CredentialStore: Send + Sync {
    fn read(&self) -> Result<Option<String>, String>;

    /// User-initiated switching may unlock the OS credential store; routine
    /// status reads use [`Self::read`].
    fn read_for_switch(&self) -> Result<Option<String>, String> {
        self.read()
    }

    fn replace(&self, snapshot: Option<&str>) -> Result<(), String>;
}

pub(super) struct OsCredentialStore;

impl CredentialStore for OsCredentialStore {
    fn read(&self) -> Result<Option<String>, String> {
        read_credential_text()
    }

    fn read_for_switch(&self) -> Result<Option<String>, String> {
        read_credential_text_for_switch()
    }

    fn replace(&self, snapshot: Option<&str>) -> Result<(), String> {
        match snapshot {
            Some(snapshot) => write_credential_text(snapshot),
            None => delete_credential(),
        }
    }
}

/// Read the credential blob and decode it as UTF-8 text (including the
/// `go-keyring-base64:` wrapper macOS writes). Routine reads never unlock a
/// locked Secret Service collection.
pub fn read_credential_text() -> Result<Option<String>, String> {
    read_credential_text_with(false)
}

/// User-initiated paths (switch / save / quota write-back / copy) may unlock a
/// locked Linux Secret Service collection.
pub fn read_credential_text_for_switch() -> Result<Option<String>, String> {
    read_credential_text_with(true)
}

fn read_credential_text_with(allow_unlock: bool) -> Result<Option<String>, String> {
    let Some(bytes) = platform::read(allow_unlock)? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes)
        .map_err(|error| format!("Antigravity credential is not valid UTF-8: {error}"))?;
    let normalized = normalize_credential_secret(&text)?;
    if normalized.is_empty() {
        Ok(None)
    } else {
        Ok(Some(normalized))
    }
}

/// Overwrite the credential blob with raw UTF-8 bytes, using the platform's
/// `agy`-compatible encoding.
pub fn write_credential_text(contents: &str) -> Result<(), String> {
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    let prepared = fit_windows_credential_payload(contents)?;
    #[cfg(all(feature = "desktop", target_os = "macos"))]
    let prepared = format!(
        "{GO_KEYRING_BASE64_PREFIX}{}",
        base64::engine::general_purpose::STANDARD.encode(contents.as_bytes())
    );
    #[cfg(not(all(
        feature = "desktop",
        any(target_os = "windows", target_os = "macos")
    )))]
    let prepared = contents.to_string();

    platform::write(prepared.as_bytes())
}

/// Delete the credential, treating "already gone" as success.
pub fn delete_credential() -> Result<(), String> {
    platform::delete()
}

/// Decode `go-keyring-base64:` payloads written by Go's keyring on macOS and
/// trim surrounding whitespace.
fn normalize_credential_secret(secret: &str) -> Result<String, String> {
    let trimmed = secret.trim();
    if let Some(encoded) = trimmed.strip_prefix(GO_KEYRING_BASE64_PREFIX) {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .map_err(|error| format!("Antigravity credential base64 decode failed: {error}"))?;
        let text = String::from_utf8(decoded)
            .map_err(|error| format!("Antigravity decoded credential is not valid UTF-8: {error}"))?;
        return Ok(text.trim().to_string());
    }
    Ok(trimmed.to_string())
}

/// Windows Credential Manager enforces a 2560-byte (5 * 512) blob limit. When a
/// full OAuth snapshot (usually because of a large JWT `id_token`) exceeds that
/// limit, drop only the `id_token` and preserve its email as `id_token_email`
/// (`agy` 1.5's own shape). Every other field, including unknown future ones,
/// stays intact. If the result still exceeds the limit, report an error.
#[cfg(any(all(feature = "desktop", target_os = "windows"), test))]
fn fit_windows_credential_payload(contents: &str) -> Result<String, String> {
    if contents.len() <= WINDOWS_CREDENTIAL_MAX_BLOB_BYTES {
        return Ok(contents.to_string());
    }
    let parsed = serde_json::from_str::<serde_json::Value>(contents).map_err(|error| {
        format!("Antigravity credential exceeds the Windows limit and is not JSON: {error}")
    })?;
    let mut slim = parsed.clone();
    if let Some(object) = slim.as_object_mut() {
        if let Some(id_token) = object.get("id_token").and_then(|value| value.as_str()) {
            if !object.contains_key("id_token_email") {
                if let Some(email) = super::identity::identity_from_id_token(id_token)
                    .and_then(|claims| claims.email)
                {
                    object.insert(
                        "id_token_email".to_string(),
                        serde_json::Value::String(email),
                    );
                }
            }
        }
        object.remove("id_token");
    }
    let compact = slim.to_string();
    if compact.len() > WINDOWS_CREDENTIAL_MAX_BLOB_BYTES {
        return Err(format!(
            "Antigravity credential payload ({} bytes) exceeds the Windows Credential Manager limit ({} bytes)",
            compact.len(),
            WINDOWS_CREDENTIAL_MAX_BLOB_BYTES
        ));
    }
    Ok(compact)
}

/// Sync both fallback files when they already exist. `snapshot = None` removes
/// them (only if present). The files are written as compact bare JSON.
pub fn sync_existing_fallback_files(snapshot: Option<&str>) -> Result<(), String> {
    let prepared = match snapshot {
        Some(raw) => Some(prepare_fallback_json(raw)?),
        None => None,
    };
    let home = user_home_dir().ok_or_else(|| "Failed to resolve home directory".to_string())?;
    sync_existing_fallback_file(
        &home.join(".gemini").join(DESKTOP_FALLBACK_FILE),
        prepared.as_deref(),
    )?;
    match super::resolve_antigravity_root_dir() {
        Ok(root) => sync_existing_fallback_file(
            &root.join(CLI_FALLBACK_TOKEN_FILE),
            prepared.as_deref(),
        )?,
        Err(error) => log::debug!("Skipping Antigravity CLI fallback file sync: {error}"),
    }
    Ok(())
}

fn prepare_fallback_json(raw: &str) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_str(raw)
        .map_err(|error| format!("Antigravity credential is not valid JSON: {error}"))?;
    serde_json::to_string(&value)
        .map_err(|error| format!("Failed to encode the Antigravity fallback credential: {error}"))
}

fn sync_existing_fallback_file(path: &Path, prepared: Option<&str>) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "Failed to inspect the Antigravity fallback file '{}': {error}",
                path.display()
            ))
        }
    }
    match prepared {
        Some(contents) => atomic_write_secret(path, contents.as_bytes()),
        None => match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "Failed to remove the Antigravity fallback file '{}': {error}",
                path.display()
            )),
        },
    }
}

fn atomic_write_secret(path: &Path, contents: &[u8]) -> Result<(), String> {
    use std::io::Write as _;

    let parent = path.parent().ok_or_else(|| {
        format!(
            "Antigravity fallback path '{}' has no parent directory",
            path.display()
        )
    })?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|error| {
        format!(
            "Failed to create a temporary Antigravity fallback file in '{}': {error}",
            parent.display()
        )
    })?;
    temporary.write_all(contents).map_err(|error| {
        format!(
            "Failed to write the Antigravity fallback file '{}': {error}",
            path.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|error| {
                format!(
                    "Failed to restrict Antigravity fallback permissions at '{}': {error}",
                    path.display()
                )
            })?;
    }
    temporary.persist(path).map_err(|error| {
        format!(
            "Failed to replace the Antigravity fallback file '{}': {}",
            path.display(),
            error.error
        )
    })?;
    Ok(())
}

/// Antigravity Desktop stores a per-user credential cache next to its user
/// data. Deleting it after a switch makes the desktop pick up the new account.
pub fn clear_desktop_user_scope() -> Result<(), String> {
    if let Some(dir) = desktop_user_data_dir() {
        clear_desktop_user_scope_in(&dir)?;
    }
    Ok(())
}

pub fn clear_desktop_user_scope_in(dir: &Path) -> Result<(), String> {
    let path = dir.join(DESKTOP_CREDENTIAL_SCOPE_FILE);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "Failed to clear the Antigravity Desktop credential cache at '{}': {error}",
            path.display()
        )),
    }
}

/// Unit tests point these at a temporary directory so they never read or
/// rewrite the developer's real fallback files / desktop cache.
#[cfg(test)]
fn test_home_override() -> Option<PathBuf> {
    std::env::var_os("AITOOLBOX_ANTIGRAVITY_TEST_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

#[cfg(not(test))]
fn test_home_override() -> Option<PathBuf> {
    None
}

#[cfg(test)]
fn test_desktop_override() -> Option<PathBuf> {
    std::env::var_os("AITOOLBOX_ANTIGRAVITY_TEST_DESKTOP_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

#[cfg(not(test))]
fn test_desktop_override() -> Option<PathBuf> {
    None
}

fn user_home_dir() -> Option<PathBuf> {
    test_home_override().or_else(dirs::home_dir)
}

fn desktop_user_data_dir() -> Option<PathBuf> {
    if let Some(dir) = test_desktop_override() {
        return Some(dir);
    }
    let home = user_home_dir()?;
    #[cfg(windows)]
    {
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|path| !path.as_os_str().is_empty())
            .or_else(dirs::config_dir)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        Some(appdata.join("Antigravity"))
    }
    #[cfg(target_os = "macos")]
    {
        Some(home.join("Library").join("Application Support").join("Antigravity"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let config_dir = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        Some(config_dir.join("Antigravity"))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = home;
        None
    }
}

// ---- Platform backends ------------------------------------------------------

#[cfg(all(feature = "desktop", target_os = "windows"))]
mod platform {
    use std::ptr;

    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST,
        CRED_PERSIST_ENTERPRISE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    use super::ANTIGRAVITY_CREDENTIAL_TARGET;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn read(_allow_unlock: bool) -> Result<Option<Vec<u8>>, String> {
        read_target(ANTIGRAVITY_CREDENTIAL_TARGET)
    }

    pub(super) fn read_target(target: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(read_target_with_persist(target)?.map(|(blob, _persist)| blob))
    }

    pub(super) fn read_target_with_persist(
        target: &str,
    ) -> Result<Option<(Vec<u8>, CRED_PERSIST)>, String> {
        let wide_target = wide(target);
        let mut credential: *mut CREDENTIALW = ptr::null_mut();
        // SAFETY: `wide_target` is NUL-terminated and lives for the call; on
        // success the system allocates the credential, which is freed below.
        let ok = unsafe { CredReadW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
        if ok == 0 {
            // SAFETY: read immediately after the failing system call.
            let code = unsafe { GetLastError() };
            if code == ERROR_NOT_FOUND {
                return Ok(None);
            }
            return Err(format!(
                "Failed to read the Antigravity CLI credential (Windows error {code})"
            ));
        }
        // SAFETY: CredReadW returned success and `credential` is non-null.
        let value = unsafe {
            let blob = &*credential;
            let bytes = if blob.CredentialBlob.is_null() || blob.CredentialBlobSize == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(blob.CredentialBlob, blob.CredentialBlobSize as usize)
                    .to_vec()
            };
            let persist = blob.Persist;
            CredFree(credential as *const core::ffi::c_void);
            (bytes, persist)
        };
        Ok((!value.0.is_empty()).then_some(value))
    }

    pub(super) fn write(blob: &[u8]) -> Result<(), String> {
        write_target(ANTIGRAVITY_CREDENTIAL_TARGET, blob)
    }

    pub(super) fn write_target(target: &str, blob: &[u8]) -> Result<(), String> {
        if blob.is_empty() || blob.len() > super::WINDOWS_CREDENTIAL_MAX_BLOB_BYTES {
            return Err(
                "Antigravity credential length exceeds the Windows Credential Manager limit"
                    .to_string(),
            );
        }
        // Pre-December builds wrote this target with CRED_PERSIST_ENTERPRISE
        // (the Roaming store). LSASS does not remove that copy when we write
        // LOCAL_MACHINE, and reloads it after a reboot or wake, rolling the
        // account back. Purge it (best effort) before writing the real blob.
        purge_persist_shadow(target, CRED_PERSIST_ENTERPRISE);
        write_target_with_persist(target, blob, CRED_PERSIST_LOCAL_MACHINE)
    }

    pub(super) fn write_target_with_persist(
        target: &str,
        blob: &[u8],
        persist: CRED_PERSIST,
    ) -> Result<(), String> {
        let mut wide_target = wide(target);
        let mut user = wide(super::ANTIGRAVITY_CREDENTIAL_ACCOUNT);
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: wide_target.as_mut_ptr(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_ptr() as *mut u8,
            Persist: persist,
            UserName: user.as_mut_ptr(),
            ..Default::default()
        };
        // SAFETY: every pointer in the struct refers to a live local buffer and
        // CredWriteW only reads them.
        let ok = unsafe { CredWriteW(&credential, 0) };
        if ok == 0 {
            // SAFETY: read immediately after the failing system call.
            let code = unsafe { GetLastError() };
            return Err(format!(
                "Failed to write the Antigravity CLI credential (Windows error {code})"
            ));
        }
        Ok(())
    }

    /// Best-effort removal of the same target stored under another persistence
    /// class. `CredWriteW` selects the backing store, so writing a one-byte
    /// placeholder and deleting it never exposes real credential material.
    fn purge_persist_shadow(target: &str, persist: CRED_PERSIST) {
        if let Err(error) = write_target_with_persist(target, b" ", persist) {
            log::debug!("Skipping Antigravity credential shadow purge ({persist}): {error}");
            return;
        }
        if let Err(error) = delete_target_once(target) {
            log::debug!("Skipping Antigravity credential shadow delete ({persist}): {error}");
        }
    }

    pub(super) fn delete() -> Result<(), String> {
        delete_target(ANTIGRAVITY_CREDENTIAL_TARGET)
    }

    pub(super) fn delete_target(target: &str) -> Result<(), String> {
        delete_target_once(target)?;
        // CredDeleteW removes only the active copy; a stale copy in the other
        // persistence class can survive, so purge both stores.
        purge_persist_shadow(target, CRED_PERSIST_ENTERPRISE);
        purge_persist_shadow(target, CRED_PERSIST_LOCAL_MACHINE);
        Ok(())
    }

    fn delete_target_once(target: &str) -> Result<(), String> {
        let wide_target = wide(target);
        // SAFETY: `wide_target` is NUL-terminated and lives for the call.
        let ok = unsafe { CredDeleteW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            // SAFETY: read immediately after the failing system call.
            let code = unsafe { GetLastError() };
            if code == ERROR_NOT_FOUND {
                return Ok(());
            }
            return Err(format!(
                "Failed to delete the Antigravity CLI credential (Windows error {code})"
            ));
        }
        Ok(())
    }
}

#[cfg(all(feature = "desktop", target_os = "macos"))]
mod platform {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    use super::{ANTIGRAVITY_CREDENTIAL_ACCOUNT, ANTIGRAVITY_CREDENTIAL_SERVICE};

    const SECURITY: &str = "/usr/bin/security";
    /// `security find-generic-password` exit code for `errSecItemNotFound`.
    const NOT_FOUND_EXIT: i32 = 44;
    /// `security -i`'s command line buffer is 4096 bytes; leave headroom.
    const INTERACTIVE_LINE_LIMIT: usize = 4000;

    pub(super) fn read(_allow_unlock: bool) -> Result<Option<Vec<u8>>, String> {
        let output = Command::new(SECURITY)
            .args([
                "find-generic-password",
                "-s",
                ANTIGRAVITY_CREDENTIAL_SERVICE,
                "-a",
                ANTIGRAVITY_CREDENTIAL_ACCOUNT,
                "-w",
            ])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("Failed to read the Antigravity Keychain credential: {error}"))?;
        if output.status.code() == Some(NOT_FOUND_EXIT) {
            return Ok(None);
        }
        if !output.status.success() {
            return Err(format!(
                "Failed to read the Antigravity Keychain credential (security exit code {:?})",
                output.status.code()
            ));
        }
        Ok((!output.stdout.is_empty()).then_some(output.stdout))
    }

    pub(super) fn write(blob: &[u8]) -> Result<(), String> {
        let value = String::from_utf8(blob.to_vec())
            .map_err(|_| "Antigravity credential is not valid UTF-8".to_string())?;
        // The go-keyring format only contains base64 characters; refuse
        // anything else so the interactive command cannot be malformed.
        if value.is_empty()
            || !value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | ':' | '-'))
        {
            return Err(
                "Antigravity credential contains characters that cannot be written to the Keychain"
                    .to_string(),
            );
        }
        let line = format!(
            "add-generic-password -U -s {ANTIGRAVITY_CREDENTIAL_SERVICE} -a {ANTIGRAVITY_CREDENTIAL_ACCOUNT} -w \"{value}\"\n"
        );
        let output = if line.len() <= INTERACTIVE_LINE_LIMIT {
            let mut child = Command::new(SECURITY)
                .arg("-i")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| {
                    format!("Failed to write the Antigravity Keychain credential: {error}")
                })?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(line.as_bytes()).map_err(|error| {
                    format!("Failed to write the Antigravity Keychain credential: {error}")
                })?;
            }
            child.wait_with_output()
        } else {
            log::warn!(
                "Antigravity credential exceeds the security -i buffer; writing through argv"
            );
            Command::new(SECURITY)
                .args([
                    "add-generic-password",
                    "-U",
                    "-s",
                    ANTIGRAVITY_CREDENTIAL_SERVICE,
                    "-a",
                    ANTIGRAVITY_CREDENTIAL_ACCOUNT,
                    "-w",
                    &value,
                ])
                .stdin(Stdio::null())
                .output()
        }
        .map_err(|error| format!("Failed to write the Antigravity Keychain credential: {error}"))?;
        // `security -i` can exit 0 while writing the real error to stderr.
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() || !stderr.trim().is_empty() {
            return Err(format!(
                "Failed to write the Antigravity Keychain credential (security exit code {:?})",
                output.status.code()
            ));
        }
        Ok(())
    }

    pub(super) fn delete() -> Result<(), String> {
        let output = Command::new(SECURITY)
            .args([
                "delete-generic-password",
                "-s",
                ANTIGRAVITY_CREDENTIAL_SERVICE,
                "-a",
                ANTIGRAVITY_CREDENTIAL_ACCOUNT,
            ])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| {
                format!("Failed to delete the Antigravity Keychain credential: {error}")
            })?;
        if output.status.code() == Some(NOT_FOUND_EXIT) {
            return Ok(());
        }
        if !output.status.success() {
            return Err(format!(
                "Failed to delete the Antigravity Keychain credential (security exit code {:?})",
                output.status.code()
            ));
        }
        Ok(())
    }
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
mod platform {
    use std::collections::HashMap;

    use secret_service::{
        blocking::{Collection, Item, SecretService},
        EncryptionType, Error,
    };

    const LOGIN_COLLECTION: &str = "/org/freedesktop/secrets/collection/login";
    const CONTENT_TYPE: &str = "text/plain; charset=utf-8";

    use super::{ANTIGRAVITY_CREDENTIAL_ACCOUNT, ANTIGRAVITY_CREDENTIAL_SERVICE};

    /// `agy` (go-keyring) prefers the `login` collection while the desktop app
    /// uses the default collection. Handle both, de-duplicated.
    fn candidate_collections<'a>(
        secrets: &'a SecretService<'a>,
    ) -> Result<Vec<Collection<'a>>, Error> {
        let mut collections = Vec::with_capacity(2);
        if let Some(login) = secrets
            .get_all_collections()?
            .into_iter()
            .find(|collection| collection.collection_path.as_str() == LOGIN_COLLECTION)
        {
            collections.push(login);
        }
        match secrets.get_default_collection() {
            Ok(default) => {
                let duplicate = collections.iter().any(|existing| {
                    existing.collection_path.as_str() == default.collection_path.as_str()
                });
                if !duplicate {
                    collections.push(default);
                }
            }
            Err(_) if !collections.is_empty() => {}
            Err(error) => return Err(error),
        }
        Ok(collections)
    }

    fn unlock_collection(collection: &Collection<'_>, allow_unlock: bool) -> Result<(), Error> {
        if collection.is_locked()? {
            if !allow_unlock {
                return Err(Error::Locked);
            }
            collection.unlock()?;
        }
        Ok(())
    }

    fn attributes<'a>() -> HashMap<&'a str, &'a str> {
        HashMap::from([
            ("service", ANTIGRAVITY_CREDENTIAL_SERVICE),
            ("username", ANTIGRAVITY_CREDENTIAL_ACCOUNT),
        ])
    }

    fn ensure_unlocked(item: &Item<'_>, allow_unlock: bool) -> Result<(), Error> {
        if item.is_locked()? {
            if !allow_unlock {
                return Err(Error::Locked);
            }
            item.unlock()?;
        }
        Ok(())
    }

    pub(super) fn read(allow_unlock: bool) -> Result<Option<Vec<u8>>, String> {
        let read_secret = || {
            let secrets = SecretService::connect(EncryptionType::Dh)?;
            let collections = candidate_collections(&secrets)?;
            let attrs = attributes();
            let mut locked = false;
            for collection in collections {
                match unlock_collection(&collection, allow_unlock) {
                    Ok(()) => {}
                    Err(Error::Locked) => {
                        locked = true;
                        continue;
                    }
                    Err(error) => return Err(error),
                }
                if let Some(item) = collection.search_items(attrs.clone())?.into_iter().next() {
                    ensure_unlocked(&item, allow_unlock)?;
                    return item.get_secret().map(Some);
                }
            }
            if locked {
                Err(Error::Locked)
            } else {
                Ok(None)
            }
        };
        read_secret().map_err(|error: Error| secret_service_error("read", &error))
    }

    pub(super) fn write(blob: &[u8]) -> Result<(), String> {
        let write_secret = || {
            let secrets = SecretService::connect(EncryptionType::Dh)?;
            let collections = candidate_collections(&secrets)?;
            let attrs = attributes();
            let label = format!(
                "Password for '{ANTIGRAVITY_CREDENTIAL_ACCOUNT}' on '{ANTIGRAVITY_CREDENTIAL_SERVICE}'"
            );
            for collection in &collections {
                unlock_collection(collection, true)?;
                let items = collection.search_items(attrs.clone())?;
                if let Some((first, duplicates)) = items.split_first() {
                    ensure_unlocked(first, true)?;
                    first.set_secret(blob, CONTENT_TYPE)?;
                    // Remove stale duplicates sharing the same attributes.
                    for duplicate in duplicates {
                        if let Err(error) = duplicate.delete() {
                            log::debug!(
                                "Skipping Antigravity Secret Service duplicate removal: {error}"
                            );
                        }
                    }
                } else {
                    // `agy` (go-keyring) reads the `login` collection while the
                    // desktop app reads the default one. Create the entry in
                    // this collection so both sides always hold the credential.
                    collection.create_item(&label, attrs.clone(), blob, true, CONTENT_TYPE)?;
                }
            }
            Ok(())
        };
        write_secret().map_err(|error: Error| secret_service_error("write", &error))
    }

    pub(super) fn delete() -> Result<(), String> {
        let delete_secret = || {
            let secrets = SecretService::connect(EncryptionType::Dh)?;
            let collections = candidate_collections(&secrets)?;
            let attrs = attributes();
            for collection in &collections {
                unlock_collection(collection, true)?;
                for item in collection.search_items(attrs.clone())? {
                    item.delete()?;
                }
            }
            Ok(())
        };
        delete_secret().map_err(|error: Error| secret_service_error("delete", &error))
    }

    fn secret_service_error(operation: &str, error: &Error) -> String {
        format!("Failed to {operation} the Antigravity login (Linux Secret Service): {error}")
    }
}

#[cfg(all(
    feature = "desktop",
    not(any(target_os = "windows", target_os = "macos", target_os = "linux"))
))]
mod platform {
    const UNSUPPORTED: &str =
        "Antigravity account switching is only supported on Windows, macOS and Linux";

    pub(super) fn read(_allow_unlock: bool) -> Result<Option<Vec<u8>>, String> {
        Err(UNSUPPORTED.to_string())
    }

    pub(super) fn write(_blob: &[u8]) -> Result<(), String> {
        Err(UNSUPPORTED.to_string())
    }

    pub(super) fn delete() -> Result<(), String> {
        Err(UNSUPPORTED.to_string())
    }
}

/// Headless deployments store the single Antigravity OAuth snapshot in the
/// encrypted file credential store instead of an OS keyring / Secret Service.
#[cfg(not(feature = "desktop"))]
mod platform {
    const HEADLESS_CREDENTIAL_KEY: &str = "antigravity:oauth";

    pub(super) fn read(_allow_unlock: bool) -> Result<Option<Vec<u8>>, String> {
        crate::host::file_credential_store()
            .get(HEADLESS_CREDENTIAL_KEY)
            .map(|secret| secret.map(String::into_bytes))
    }

    pub(super) fn write(blob: &[u8]) -> Result<(), String> {
        let contents = std::str::from_utf8(blob)
            .map_err(|error| format!("Antigravity credential is not valid UTF-8: {error}"))?;
        crate::host::file_credential_store().set(HEADLESS_CREDENTIAL_KEY, contents)
    }

    pub(super) fn delete() -> Result<(), String> {
        crate::host::file_credential_store().delete(HEADLESS_CREDENTIAL_KEY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn credential_names_match_agy_layout() {
        assert_eq!(ANTIGRAVITY_CREDENTIAL_TARGET, "gemini:antigravity");
        assert_eq!(ANTIGRAVITY_CREDENTIAL_SERVICE, "gemini");
        assert_eq!(ANTIGRAVITY_CREDENTIAL_ACCOUNT, "antigravity");
    }

    #[test]
    fn normalize_decodes_go_keyring_base64_and_keeps_plain_json() {
        let raw = r#"{"auth_method":"consumer","token":{"access_token":"abc"}}"#;
        assert_eq!(normalize_credential_secret(raw).unwrap(), raw);
        let encoded = format!(
            "{GO_KEYRING_BASE64_PREFIX}{}",
            base64::engine::general_purpose::STANDARD.encode(raw.as_bytes())
        );
        assert_eq!(normalize_credential_secret(&encoded).unwrap(), raw);
    }

    fn fake_id_token(email: &str, padding: usize) -> String {
        let claims = json!({"sub": "1", "email": email, "pad": "x".repeat(padding)});
        format!(
            "h.{}.s",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(claims.to_string())
        )
    }

    #[test]
    fn windows_payload_drops_only_an_oversized_id_token_and_keeps_unknown_fields() {
        let payload = json!({
            "auth_method": "consumer",
            "writer_id": "1.5.2",
            "future_field": {"keep": true},
            "token": {
                "access_token": "acc-123",
                "refresh_token": "ref-456",
                "token_type": "Bearer",
                "expiry": "2099-01-01T00:00:00Z",
                "unknown_token_field": 7
            },
            "id_token": fake_id_token("alice@example.com", 3000)
        })
        .to_string();
        assert!(payload.len() > WINDOWS_CREDENTIAL_MAX_BLOB_BYTES);
        let compacted = fit_windows_credential_payload(&payload).unwrap();
        assert!(compacted.len() <= WINDOWS_CREDENTIAL_MAX_BLOB_BYTES);
        let parsed: Value = serde_json::from_str(&compacted).unwrap();
        assert_eq!(parsed["auth_method"], "consumer");
        assert_eq!(parsed["writer_id"], "1.5.2");
        assert_eq!(parsed["future_field"]["keep"], true);
        assert_eq!(parsed["token"]["unknown_token_field"], 7);
        assert_eq!(parsed["token"]["access_token"], "acc-123");
        assert_eq!(parsed["token"]["refresh_token"], "ref-456");
        assert_eq!(parsed["id_token_email"], "alice@example.com");
        assert!(parsed.get("id_token").is_none());
    }

    #[test]
    fn windows_payload_keeps_an_existing_id_token_email() {
        let payload = json!({
            "token": {"refresh_token": "ref-456"},
            "id_token_email": "existing@example.com",
            "id_token": fake_id_token("token@example.com", 3000)
        })
        .to_string();
        let parsed: Value =
            serde_json::from_str(&fit_windows_credential_payload(&payload).unwrap()).unwrap();
        assert_eq!(parsed["id_token_email"], "existing@example.com");
        assert!(parsed.get("id_token").is_none());
    }

    #[test]
    fn windows_payload_rejects_credentials_that_stay_too_large() {
        let payload = json!({"token": {"refresh_token": "x".repeat(3000)}}).to_string();
        assert!(fit_windows_credential_payload(&payload).is_err());
    }

    #[test]
    fn fallback_files_are_only_rewritten_when_they_exist() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(DESKTOP_FALLBACK_FILE);

        // A missing fallback file is never created.
        sync_existing_fallback_file(&path, Some(r#"{"token":{"refresh_token":"r"}}"#)).unwrap();
        assert!(!path.exists());

        std::fs::write(&path, b"old").unwrap();
        sync_existing_fallback_file(&path, Some(r#"{"token":{"refresh_token":"r"}}"#)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"token":{"refresh_token":"r"}}"#
        );

        sync_existing_fallback_file(&path, None).unwrap();
        assert!(!path.exists());
        // Removing an already-missing file is fine.
        sync_existing_fallback_file(&path, None).unwrap();
    }

    #[test]
    fn desktop_scope_cleanup_removes_the_cache_and_ignores_missing() {
        let temp = tempfile::tempdir().unwrap();
        let scope = temp.path().join(DESKTOP_CREDENTIAL_SCOPE_FILE);
        clear_desktop_user_scope_in(temp.path()).unwrap();
        std::fs::write(&scope, "scope-value").unwrap();
        assert!(scope.exists());
        clear_desktop_user_scope_in(temp.path()).unwrap();
        assert!(!scope.exists());
    }
}

/// Real Windows Credential Manager checks for the legacy
/// `CRED_PERSIST_ENTERPRISE` shadow that the old `keyring-core` based builds
/// left in the Roaming store. Every test uses a unique, process-scoped target
/// and a Drop guard; the real `gemini:antigravity` entry is never touched.
#[cfg(all(test, feature = "desktop", target_os = "windows"))]
mod windows_credential_store_tests {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_ENTERPRISE, CRED_PERSIST_LOCAL_MACHINE,
    };

    use super::platform;

    /// The snapshot assertions compare whole credential directories, so the
    /// tests must not create or delete entries at the same time.
    static CREDENTIAL_DIR_LOCK: Mutex<()> = Mutex::new(());

    /// Removes the test target from both persistence stores when the test ends,
    /// even if an assertion fails mid-way.
    struct CredentialCleanup {
        target: String,
    }

    impl Drop for CredentialCleanup {
        fn drop(&mut self) {
            let _ = platform::delete_target(&self.target);
        }
    }

    fn unique_target(test_name: &str) -> String {
        format!(
            "ai-toolbox:test-antigravity-persist-shadow-{}-{test_name}",
            std::process::id()
        )
    }

    fn credentials_dir(env_var: &str) -> PathBuf {
        PathBuf::from(std::env::var_os(env_var).expect("credential env var must be set"))
            .join("Microsoft")
            .join("Credentials")
    }

    /// Credential file names are hash-based, so compare directory snapshots
    /// before and after an operation instead of guessing the target's hash.
    fn snapshot(dir: &Path) -> BTreeSet<String> {
        match std::fs::read_dir(dir) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
            Err(error) => panic!("failed to list '{}': {error}", dir.display()),
        }
    }

    #[test]
    fn windows_write_purges_legacy_enterprise_shadow() {
        let _serial = CREDENTIAL_DIR_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let target = unique_target("write");
        let _cleanup = CredentialCleanup {
            target: target.clone(),
        };
        let roaming_dir = credentials_dir("APPDATA");
        let local_dir = credentials_dir("LOCALAPPDATA");
        let roaming_before = snapshot(&roaming_dir);
        let local_before = snapshot(&local_dir);

        // Reproduce the legacy layout: the same target saved in both stores,
        // with the Roaming copy written last so LSASS serves it after a reload.
        platform::write_target_with_persist(
            &target,
            b"legacy-local",
            CRED_PERSIST_LOCAL_MACHINE,
        )
        .expect("seed LOCAL_MACHINE credential");
        platform::write_target_with_persist(
            &target,
            b"legacy-enterprise",
            CRED_PERSIST_ENTERPRISE,
        )
        .expect("seed ENTERPRISE credential");
        assert_eq!(
            snapshot(&roaming_dir).len(),
            roaming_before.len() + 1,
            "the ENTERPRISE seed must create a Roaming credential file"
        );

        platform::write_target(&target, b"fresh-payload").expect("write fresh credential");

        let (blob, persist) = platform::read_target_with_persist(&target)
            .expect("read back credential")
            .expect("credential must exist");
        assert_eq!(blob, b"fresh-payload".to_vec());
        assert_eq!(persist, CRED_PERSIST_LOCAL_MACHINE);
        assert_eq!(
            snapshot(&roaming_dir),
            roaming_before,
            "no Roaming shadow file may survive the write"
        );
        assert!(
            snapshot(&local_dir)
                .difference(&local_before)
                .next()
                .is_some(),
            "the LOCAL_MACHINE credential file must be created"
        );
    }

    #[test]
    fn windows_delete_purges_both_local_and_enterprise_shadows() {
        let _serial = CREDENTIAL_DIR_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let local_active_target = unique_target("delete-local-active");
        let enterprise_active_target = unique_target("delete-enterprise-active");
        let _local_cleanup = CredentialCleanup {
            target: local_active_target.clone(),
        };
        let _enterprise_cleanup = CredentialCleanup {
            target: enterprise_active_target.clone(),
        };
        let roaming_dir = credentials_dir("APPDATA");
        let local_dir = credentials_dir("LOCALAPPDATA");
        let roaming_before = snapshot(&roaming_dir);
        let local_before = snapshot(&local_dir);

        // Active copy is LOCAL_MACHINE: seed Roaming first, then Local.
        platform::write_target_with_persist(
            &local_active_target,
            b"legacy-enterprise",
            CRED_PERSIST_ENTERPRISE,
        )
        .expect("seed ENTERPRISE credential");
        platform::write_target_with_persist(
            &local_active_target,
            b"active-local",
            CRED_PERSIST_LOCAL_MACHINE,
        )
        .expect("seed LOCAL_MACHINE credential");
        assert_eq!(
            platform::read_target(&local_active_target).expect("read seeded credential"),
            Some(b"active-local".to_vec())
        );
        platform::delete_target(&local_active_target).expect("delete credential");
        assert_eq!(
            platform::read_target(&local_active_target).expect("read deleted credential"),
            None
        );

        // Active copy is ENTERPRISE (the post-reload state behind the account
        // rollback): seed Local first, then Roaming.
        platform::write_target_with_persist(
            &enterprise_active_target,
            b"legacy-local",
            CRED_PERSIST_LOCAL_MACHINE,
        )
        .expect("seed LOCAL_MACHINE credential");
        platform::write_target_with_persist(
            &enterprise_active_target,
            b"active-enterprise",
            CRED_PERSIST_ENTERPRISE,
        )
        .expect("seed ENTERPRISE credential");
        assert_eq!(
            platform::read_target(&enterprise_active_target).expect("read seeded credential"),
            Some(b"active-enterprise".to_vec())
        );
        platform::delete_target(&enterprise_active_target).expect("delete credential");
        assert_eq!(
            platform::read_target(&enterprise_active_target).expect("read deleted credential"),
            None
        );

        assert_eq!(
            snapshot(&roaming_dir),
            roaming_before,
            "no Roaming credential file may survive the delete"
        );
        assert_eq!(
            snapshot(&local_dir),
            local_before,
            "no Local credential file may survive the delete"
        );
    }
}
