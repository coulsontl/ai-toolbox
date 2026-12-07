//! Local-only stash for Codex official logins that are not managed yet.
//!
//! Switching to another official account, or applying a third-party provider,
//! overwrites the single global Codex `auth.json`. A login that was never
//! collected into SQLite (the user signed in with the Codex CLI, or a login was
//! imported after the rewrite) would be lost. Everything that is not a managed
//! official account is copied verbatim here first.
//!
//! The stash lives at `<app_data>/codex-login-stash.json`: it is deliberately
//! **not** stored in SQLite, so it never travels through backup or cloud sync.
//! One entry per identity key (user + ChatGPT workspace; falls back to the
//! refresh token digest when neither is available). Writing the same key
//! replaces its entry.
//!
//! A stash file that cannot be parsed aborts the write: overwriting it would
//! destroy the logins it already holds.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) const STASH_FILENAME: &str = "codex-login-stash.json";
const STASH_VERSION: u32 = 1;

/// `<app_data>/codex-login-stash.json`.
pub(crate) fn default_stash_path() -> PathBuf {
    crate::app_paths::resolved_data_dir().join(STASH_FILENAME)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct CodexLoginStash {
    #[serde(default)]
    pub(crate) version: u32,
    #[serde(default)]
    pub(crate) logins: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct StashJwtClaims {
    #[serde(default)]
    email: Option<String>,
    #[serde(rename = "https://api.openai.com/profile", default)]
    profile: Option<StashJwtProfile>,
    #[serde(rename = "https://api.openai.com/auth", default)]
    auth: Option<StashJwtAuth>,
}

#[derive(Debug, Default, Deserialize)]
struct StashJwtProfile {
    #[serde(default)]
    email: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct StashJwtAuth {
    #[serde(default)]
    chatgpt_user_id: Option<String>,
    #[serde(default)]
    user_id: Option<String>,
}

fn parse_id_token_claims(id_token: &str) -> Option<StashJwtClaims> {
    let payload = id_token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn stash_user_identity(auth: &Value) -> Option<String> {
    let id_token = auth.pointer("/tokens/id_token").and_then(Value::as_str)?;
    let claims = parse_id_token_claims(id_token)?;
    let auth_claims = claims.auth.unwrap_or_default();
    if let Some(user_id) = auth_claims.chatgpt_user_id.or(auth_claims.user_id) {
        let trimmed = user_id.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let email = claims
        .email
        .or_else(|| claims.profile.and_then(|profile| profile.email))?;
    let normalized = email.trim().to_ascii_lowercase();
    (!normalized.is_empty()).then_some(normalized)
}

fn stash_account_id(auth: &Value) -> Option<String> {
    auth.pointer("/tokens/account_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn short_sha256_hex(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        .chars()
        .take(16)
        .collect()
}

/// Identity of a Codex official login.
///
/// The id-token user id or email, combined with the ChatGPT workspace id.
/// Missing one half uses the other; when both are missing the refresh token
/// digest keeps different logins apart. Including the workspace matters:
/// the same person's Plus and Team logins share a user but are separate
/// logins (Codex's own `same_owner` compares user + workspace too).
pub(crate) fn stash_identity_key(auth: &Value) -> String {
    let user = stash_user_identity(auth);
    let account = stash_account_id(auth);
    match (user, account) {
        (Some(user), Some(account)) => format!("{user}|account:{account}"),
        (Some(user), None) => user,
        (None, Some(account)) => format!("account:{account}"),
        (None, None) => {
            let refresh_token = auth
                .pointer("/tokens/refresh_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty());
            match refresh_token {
                Some(refresh_token) => format!("refresh:{}", short_sha256_hex(refresh_token)),
                None => "unknown".to_string(),
            }
        }
    }
}

/// Read the stash. A missing file is an empty stash; an unreadable or
/// malformed file is an error so callers never overwrite data they cannot see.
pub(crate) fn read_stash(path: &Path) -> Result<CodexLoginStash, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CodexLoginStash {
                version: STASH_VERSION,
                ..CodexLoginStash::default()
            })
        }
        Err(error) => return Err(unreadable(path, &error.to_string())),
    };
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|error| unreadable(path, &error.to_string()))?;
    if !value.is_object() {
        return Err(unreadable(path, "the top-level JSON value is not an object"));
    }
    let stash: CodexLoginStash =
        serde_json::from_value(value).map_err(|error| unreadable(path, &error.to_string()))?;
    if stash.version > STASH_VERSION {
        log::warn!(
            "Codex login stash '{}' was written by a newer version ({}); keeping it as-is",
            path.display(),
            stash.version
        );
    }
    Ok(stash)
}

/// Store `auth` under its identity key (same key overwrites).
///
/// The whole stash is re-read first, so a corrupt file refuses the write
/// instead of silently dropping the logins it already holds.
pub(crate) fn stash_put(path: &Path, auth: &Value) -> Result<(), String> {
    let mut stash = read_stash(path)?;
    let key = stash_identity_key(auth);
    stash.logins.insert(key.clone(), auth.clone());
    stash.last = Some(key);
    stash.version = STASH_VERSION;
    write_stash(path, stash)
}

/// The login is managed now: drop its stashed copy.
///
/// Best-effort by design: a missing/corrupt stash and a failed rewrite only
/// log a warning. The caller is already persisting the account, so blocking it
/// on a stale helper file would be worse than leaving the entry behind.
pub(crate) fn stash_forget(path: &Path, auth: &Value) {
    if !path.exists() {
        return;
    }
    let mut stash = match read_stash(path) {
        Ok(stash) => stash,
        Err(error) => {
            log::warn!("{error}");
            return;
        }
    };
    let key = stash_identity_key(auth);
    if stash.logins.remove(&key).is_none() {
        return;
    }
    if stash.last.as_deref() == Some(key.as_str()) {
        stash.last = None;
    }
    if let Err(error) = write_stash(path, stash) {
        log::warn!("Failed to update the Codex login stash: {error}");
    }
}

fn write_stash(path: &Path, mut stash: CodexLoginStash) -> Result<(), String> {
    stash.version = STASH_VERSION;
    let content = serde_json::to_vec_pretty(&stash)
        .map_err(|error| format!("Failed to encode the Codex login stash: {error}"))?;
    let parent = path.parent().ok_or_else(|| {
        format!(
            "Codex login stash path '{}' has no parent directory",
            path.display()
        )
    })?;
    std::fs::create_dir_all(parent).map_err(|error| {
        format!(
            "Failed to create the Codex login stash directory '{}': {error}",
            parent.display()
        )
    })?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|error| {
        format!(
            "Failed to create a temporary Codex login stash in '{}': {error}",
            parent.display()
        )
    })?;
    temporary.write_all(&content).map_err(|error| {
        format!(
            "Failed to write the Codex login stash at '{}': {error}",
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
                    "Failed to restrict Codex login stash permissions at '{}': {error}",
                    path.display()
                )
            })?;
    }
    temporary.persist(path).map_err(|error| {
        format!(
            "Failed to replace the Codex login stash at '{}': {}",
            path.display(),
            error.error
        )
    })?;
    Ok(())
}

fn unreadable(path: &Path, error: &str) -> String {
    format!(
        "The Codex login stash '{}' cannot be parsed ({error}). Writing it now would overwrite the logins it already holds. Repair or move the file away and retry; auth.json was not changed.",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id_token(user: &str, email: &str) -> String {
        let payload = json!({
            "email": email,
            "https://api.openai.com/auth": {
                "chatgpt_user_id": user,
                "chatgpt_account_id": "ignored-by-the-stash-key"
            }
        });
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).expect("serialize JWT payload"));
        format!("e30.{encoded}.sig")
    }

    fn login(user: &str, account: &str, refresh_token: &str) -> Value {
        json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "id_token": id_token(user, &format!("{user}@example.com")),
                "access_token": "access-token",
                "refresh_token": refresh_token,
                "account_id": account
            }
        })
    }

    #[test]
    fn stores_one_login_per_user_and_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(STASH_FILENAME);
        let plus = login("same-user", "ws-plus", "refresh-plus");
        let team = login("same-user", "ws-team", "refresh-team");

        stash_put(&path, &plus).unwrap();
        stash_put(&path, &team).unwrap();

        let stash = read_stash(&path).unwrap();
        assert_eq!(stash.version, STASH_VERSION);
        assert_eq!(stash.logins.len(), 2, "Plus and Team are separate logins");
        assert_eq!(stash_identity_key(&plus), "same-user|account:ws-plus");
        assert_eq!(
            stash.logins.get(&stash_identity_key(&plus)),
            Some(&plus),
            "the Plus login is not overwritten by the Team login"
        );
        assert_eq!(
            stash.last.as_deref(),
            Some("same-user|account:ws-team"),
            "the newest write is remembered"
        );

        stash_forget(&path, &plus);
        let stash = read_stash(&path).unwrap();
        assert_eq!(stash.logins.len(), 1);
        assert_eq!(stash.last.as_deref(), Some("same-user|account:ws-team"));

        stash_forget(&path, &team);
        let stash = read_stash(&path).unwrap();
        assert!(stash.logins.is_empty());
        assert_eq!(stash.last, None);
    }

    #[test]
    fn corrupt_stash_refuses_reads_and_writes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(STASH_FILENAME);
        std::fs::write(&path, b"{not json").unwrap();

        let error = read_stash(&path).unwrap_err();
        assert!(error.contains("cannot be parsed"), "{error}");
        let error = stash_put(&path, &login("user", "account", "refresh")).unwrap_err();
        assert!(error.contains("cannot be parsed"), "{error}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"{not json",
            "a failed write must leave the stash untouched"
        );

        std::fs::write(&path, b"[]").unwrap();
        assert!(read_stash(&path)
            .unwrap_err()
            .contains("cannot be parsed"));

        std::fs::write(&path, br#"{"version":"one"}"#).unwrap();
        assert!(read_stash(&path)
            .unwrap_err()
            .contains("cannot be parsed"));
    }

    #[test]
    fn missing_stash_reads_as_empty_and_forget_is_a_no_op() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(STASH_FILENAME);

        let stash = read_stash(&path).unwrap();
        assert_eq!(stash.version, STASH_VERSION);
        assert!(stash.logins.is_empty());
        assert_eq!(stash.last, None);

        stash_forget(&path, &login("user", "account", "refresh"));
        assert!(!path.exists(), "forgetting must not create the stash");
    }

    #[test]
    fn identity_falls_back_to_account_then_refresh_token_digest() {
        let account_only = json!({"tokens": {"account_id": "account"}});
        assert_eq!(stash_identity_key(&account_only), "account:account");

        let no_identity = json!({"tokens": {"refresh_token": "refresh-one"}});
        let other = json!({"tokens": {"refresh_token": "refresh-two"}});
        assert!(stash_identity_key(&no_identity).starts_with("refresh:"));
        assert_ne!(
            stash_identity_key(&no_identity),
            stash_identity_key(&other),
            "different unidentifiable logins must not share a key"
        );

        let email_only = json!({
            "tokens": {
                "id_token": id_token("", "User@Example.com"),
                "refresh_token": "refresh"
            }
        });
        // An empty chatgpt_user_id falls back to the normalized email.
        assert_eq!(stash_identity_key(&email_only), "user@example.com");
    }

    #[cfg(unix)]
    #[test]
    fn stash_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(STASH_FILENAME);
        stash_put(&path, &login("user", "account", "refresh")).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
