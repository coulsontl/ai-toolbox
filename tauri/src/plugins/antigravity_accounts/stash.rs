//! Temporary home for Antigravity sign-ins that were never collected.
//!
//! Switching accounts or starting a terminal sign-in overwrites the single
//! global `agy` credential. Anything in it that is not a managed account
//! (unknown user, deleted row, unrecognized format) is copied verbatim here
//! first so it is never lost. The stash is invisible to the UI.
//!
//! One entry per identity key (unrecognized raw data uses [`UNRECOGNIZED_KEY`]);
//! writing the same key replaces its entry. A stash file that cannot be parsed
//! aborts the write: overwriting it would destroy the sign-ins it already
//! holds.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const STASH_FILENAME: &str = "antigravity-login-stash.json";
pub const UNRECOGNIZED_KEY: &str = "unrecognized";
const STASH_VERSION: u32 = 1;

/// `<app_data>/plugins/antigravity-login-stash.json`.
pub fn stash_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir
        .join("plugins")
        .join(STASH_FILENAME)
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LoginStash {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    logins: BTreeMap<String, StashedLogin>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StashedLogin {
    raw: String,
    saved_at: i64,
}

/// Store `raw` under `key` (same key overwrites).
pub fn put(path: &Path, key: &str, raw: &str) -> Result<(), String> {
    let mut stash = load(path)?;
    stash.logins.insert(
        key.to_string(),
        StashedLogin {
            raw: raw.to_string(),
            saved_at: chrono::Utc::now().timestamp_millis(),
        },
    );
    save(path, stash)
}

/// The account is now managed: drop its stashed copy. A missing entry or file
/// is not an error.
pub fn forget(path: &Path, key: &str) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let mut stash = load(path)?;
    if stash.logins.remove(key).is_none() {
        return Ok(());
    }
    save(path, stash)
}

#[cfg(test)]
pub(super) fn raw_of(path: &Path, key: &str) -> Option<String> {
    load(path)
        .ok()?
        .logins
        .get(key)
        .map(|login| login.raw.clone())
}

fn load(path: &Path) -> Result<LoginStash, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LoginStash::default())
        }
        Err(error) => return Err(unreadable(path, &error.to_string())),
    };
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|error| unreadable(path, &error.to_string()))?;
    if value.get("logins").is_some() {
        return serde_json::from_value(value).map_err(|error| unreadable(path, &error.to_string()));
    }
    // Older builds stored a single unrecognized login as `{ raw, saved_at }`.
    let Some(raw) = value.get("raw").and_then(Value::as_str) else {
        return Err(unreadable(path, "missing `logins`"));
    };
    let saved_at = value.get("saved_at").and_then(Value::as_i64).unwrap_or(0);
    let mut stash = LoginStash::default();
    stash.logins.insert(
        UNRECOGNIZED_KEY.to_string(),
        StashedLogin {
            raw: raw.to_string(),
            saved_at,
        },
    );
    Ok(stash)
}

fn save(path: &Path, mut stash: LoginStash) -> Result<(), String> {
    stash.version = STASH_VERSION;
    let content = serde_json::to_vec_pretty(&stash)
        .map_err(|error| format!("Failed to encode the Antigravity login stash: {error}"))?;
    let parent = path.parent().ok_or_else(|| {
        format!(
            "Antigravity login stash path '{}' has no parent directory",
            path.display()
        )
    })?;
    std::fs::create_dir_all(parent).map_err(|error| {
        format!(
            "Failed to create the Antigravity login stash directory '{}': {error}",
            parent.display()
        )
    })?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|error| {
        format!(
            "Failed to create a temporary Antigravity login stash in '{}': {error}",
            parent.display()
        )
    })?;
    temporary.write_all(&content).map_err(|error| {
        format!(
            "Failed to write the Antigravity login stash at '{}': {error}",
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
                    "Failed to restrict Antigravity login stash permissions at '{}': {error}",
                    path.display()
                )
            })?;
    }
    temporary.persist(path).map_err(|error| {
        format!(
            "Failed to replace the Antigravity login stash at '{}': {}",
            path.display(),
            error.error
        )
    })?;
    Ok(())
}

fn unreadable(path: &Path, error: &str) -> String {
    format!(
        "The Antigravity login stash {} cannot be parsed ({error}). Writing it now would overwrite the sign-ins it already holds. Repair or move the file away and retry; the OS credential store was not changed.",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_one_raw_login_per_identity_key() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("plugins").join(STASH_FILENAME);
        put(&path, "alice", r#"{"who":"alice"}"#).unwrap();
        put(&path, "bob", r#"{"who":"bob"}"#).unwrap();
        put(&path, "alice", r#"{"who":"alice-new"}"#).unwrap();
        assert_eq!(raw_of(&path, "alice").as_deref(), Some(r#"{"who":"alice-new"}"#));
        assert_eq!(raw_of(&path, "bob").as_deref(), Some(r#"{"who":"bob"}"#));

        let parsed: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(parsed["version"], STASH_VERSION);
        assert!(parsed["logins"]["alice"]["saved_at"].as_i64().is_some());

        forget(&path, "alice").unwrap();
        assert!(raw_of(&path, "alice").is_none());
        assert!(raw_of(&path, "bob").is_some());
        // Forgetting an absent key or a missing file stays a no-op.
        forget(&path, "nobody").unwrap();
        forget(&temp.path().join("absent.json"), "nobody").unwrap();
    }

    #[test]
    fn refuses_to_overwrite_a_corrupted_stash() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(STASH_FILENAME);
        std::fs::write(&path, b"{not json").unwrap();
        let error = put(&path, "alice", r#"{"who":"alice"}"#).unwrap_err();
        assert!(error.contains("cannot be parsed"));
        assert_eq!(std::fs::read(&path).unwrap(), b"{not json");
    }

    #[test]
    fn reads_the_legacy_single_login_shape() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(STASH_FILENAME);
        std::fs::write(
            &path,
            br#"{"raw":"legacy-login","saved_at":123}"#,
        )
        .unwrap();
        assert_eq!(
            raw_of(&path, UNRECOGNIZED_KEY).as_deref(),
            Some("legacy-login")
        );
    }
}
