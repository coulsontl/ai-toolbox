//! Antigravity official-account driver owned by the plugin host.
//!
//! The Antigravity App and CLI plugins share one official-account scope
//! (`officialAccountScope = "antigravity"`). Accounts are persisted in the
//! dynamic `cli_config` scope `official_account:<scope>` / kind `oauth_account`.
//!
//! Design rules (zero impersonation):
//!
//! - `agy` keeps its login in the OS credential store entry `gemini:antigravity`
//!   (see [`credential_store`]). Switching rewrites that blob; it never asks
//!   Google for a token and never holds an OAuth client id/secret.
//! - Sign-in always runs the official `agy` CLI (ACP or a terminal) or the
//!   official Antigravity Desktop app; see [`login_flow`].
//! - Quota for *any* stored account is read by running the official `agy` in a
//!   `0700` temporary home with that account's credential; see [`cli_quota`].
//! - Account identity is recognized locally from `id_token` claims / emails
//!   (see [`identity`]); unmanaged logins are never auto-imported.
//! - Before overwriting the credential store, an unmanaged login is stashed
//!   verbatim in `<app_data>/plugins/antigravity-login-stash.json`; a corrupted
//!   stash aborts the switch instead of destroying the saved logins.
//! - `switch_incomplete` is persisted in a `__meta__` row until the write has
//!   been verified and the fallback files / Desktop cache / settings synced, so
//!   a failed switch is retried instead of being mistaken for success.

pub mod cli_locator;
pub mod cli_quota;
pub(super) mod credential_store;
pub mod identity;
pub mod login_flow;
mod stash;

use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::coding::db_new_id;
use crate::db::helpers::{
    db_delete, db_get, db_list, db_patch_fields, db_patch_where_bool, db_put, db_transaction,
    db_update_applied_status,
};
use crate::db::schema::{
    Cli, CliConfigKind, DbTable, JsonFieldPath, OrderDirection, OrderField, OrderSpec, ScopedTable,
    TableScope,
};
use crate::db::SqliteDbState;
use crate::http_client::ProxyMode;

use credential_store::{CredentialStore, OsCredentialStore};
pub use cli_quota::AntigravityQuotaBucket;

/// Shared official-account scope used by both built-in Antigravity agents.
pub const ANTIGRAVITY_ACCOUNT_SCOPE: &str = "antigravity";

const LOCAL_OFFICIAL_ACCOUNT_ID: &str = crate::coding::local_bridge::LOCAL_CONFIG_ID;
/// Internal row that stores per-scope switch bookkeeping; never listed.
const META_ACCOUNT_ID: &str = "__meta__";
const SETTINGS_FILE_NAME: &str = "settings.json";
const OFFICIAL_AUTH_TYPE: &str = "oauth-personal";

/// Serializes credential-store writes across switching, login finalization and
/// quota write-back. Lock order is always this lock, then the login-flow
/// transition lock.
pub(super) static ACCOUNT_OPERATION_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

/// `cli_config` table/scope that stores one Antigravity official account.
pub fn account_table(scope: &str) -> ScopedTable {
    ScopedTable::new(
        DbTable::CliConfig(Cli::Claude, CliConfigKind::Settings).name(),
        TableScope::dynamic_cli_kind(format!("official_account:{scope}"), "oauth_account"),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityOfficialAccount {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub email: Option<String>,
    #[serde(skip_serializing, skip_deserializing, default)]
    pub auth_snapshot: Option<String>,
    pub auth_mode: Option<String>,
    pub account_id: Option<String>,
    pub project_id: Option<String>,
    pub plan_type: Option<String>,
    pub note: Option<String>,
    pub quota_buckets: Option<Vec<AntigravityQuotaBucket>>,
    pub last_refresh: Option<String>,
    pub token_expires_at: Option<i64>,
    pub access_token_preview: Option<String>,
    pub refresh_token_preview: Option<String>,
    pub limit_short_label: Option<String>,
    pub limit_5h_text: Option<String>,
    pub limit_weekly_text: Option<String>,
    pub limit_5h_reset_at: Option<i64>,
    pub limit_weekly_reset_at: Option<i64>,
    pub last_limits_fetched_at: Option<String>,
    pub last_error: Option<String>,
    pub sort_index: Option<i64>,
    pub is_applied: bool,
    pub is_virtual: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Result of switching the live credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyOfficialAccountResult {
    pub desktop_running: bool,
    /// An `agy` / `agy acp` process is running; it keeps the old account and
    /// can write it back into the credential store when its token renews.
    pub cli_running: bool,
    /// The stop hook ran before the credential write and no `agy` process was
    /// left afterwards.
    pub cli_stopped: bool,
    /// The desktop app was stopped before the write and successfully relaunched
    /// afterwards.
    pub desktop_restarted: bool,
}

/// Live Antigravity process state, used by the manual status/restart commands.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityProcessStatus {
    pub cli_running: bool,
    pub desktop_running: bool,
}

/// Outcome of a manual stop/restart of the running Antigravity processes.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityProcessRestartResult {
    pub cli_stopped: bool,
    pub desktop_restarted: bool,
    pub cli_running: bool,
    /// `false` when the desktop app was restarted: the relaunched instance no
    /// longer holds the previous configuration.
    pub desktop_running: bool,
}

/// Persisted account payload. Unknown fields written by older builds are
/// preserved when we only patch individual fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredAccount {
    name: String,
    kind: String,
    email: Option<String>,
    auth_snapshot: Option<String>,
    auth_mode: Option<String>,
    /// Google `sub` when it was known at collection time.
    account_id: Option<String>,
    project_id: Option<String>,
    plan_type: Option<String>,
    note: Option<String>,
    quota_buckets: Option<Vec<AntigravityQuotaBucket>>,
    last_refresh: Option<String>,
    limit_short_label: Option<String>,
    limit_5h_text: Option<String>,
    limit_weekly_text: Option<String>,
    limit_5h_reset_at: Option<i64>,
    limit_weekly_reset_at: Option<i64>,
    last_limits_fetched_at: Option<String>,
    last_error: Option<String>,
    sort_index: Option<i64>,
    is_applied: bool,
    created_at: Option<String>,
    updated_at: Option<String>,
}

impl StoredAccount {
    fn from_value(value: &Value) -> Result<(String, Self), String> {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let account: Self = serde_json::from_value(value.clone())
            .map_err(|error| format!("Invalid Antigravity official account record: {error}"))?;
        Ok((id, account))
    }

    fn to_value(&self) -> Result<Value, String> {
        serde_json::to_value(self)
            .map_err(|error| format!("Failed to encode Antigravity official account: {error}"))
    }

    fn snapshot_text(&self) -> Option<&str> {
        self.auth_snapshot
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    fn snapshot_value(&self) -> Option<Value> {
        serde_json::from_str(self.snapshot_text()?).ok()
    }

    fn into_account(self, id: String) -> AntigravityOfficialAccount {
        let snapshot = self.auth_snapshot.clone().unwrap_or_default();
        let parsed_snapshot = serde_json::from_str::<Value>(&snapshot).ok();
        let email = self.email.clone().or_else(|| {
            parsed_snapshot
                .as_ref()
                .and_then(identity::live_email)
        });
        AntigravityOfficialAccount {
            id,
            name: self.name,
            kind: if self.kind.trim().is_empty() {
                "oauth".to_string()
            } else {
                self.kind
            },
            email,
            token_expires_at: token_expires_at_from_snapshot(&snapshot),
            access_token_preview: token_preview_from_snapshot(&snapshot, "/token/access_token")
                .or_else(|| token_preview_from_snapshot(&snapshot, "/access_token")),
            refresh_token_preview: token_preview_from_snapshot(&snapshot, "/token/refresh_token")
                .or_else(|| token_preview_from_snapshot(&snapshot, "/refresh_token")),
            auth_snapshot: Some(snapshot),
            auth_mode: self.auth_mode,
            account_id: self.account_id,
            project_id: self.project_id,
            plan_type: self.plan_type,
            note: self.note,
            quota_buckets: self.quota_buckets,
            last_refresh: self.last_refresh,
            limit_short_label: self.limit_short_label,
            limit_5h_text: self.limit_5h_text,
            limit_weekly_text: self.limit_weekly_text,
            limit_5h_reset_at: self.limit_5h_reset_at,
            limit_weekly_reset_at: self.limit_weekly_reset_at,
            last_limits_fetched_at: self.last_limits_fetched_at,
            last_error: self.last_error,
            sort_index: self.sort_index,
            is_applied: self.is_applied,
            is_virtual: false,
            created_at: self.created_at.unwrap_or_default(),
            updated_at: self.updated_at.unwrap_or_default(),
        }
    }
}

/// What the OS credential store currently holds.
pub(super) enum LiveCredential {
    None,
    /// `agy 1.5` `/logout` leaves metadata without any token.
    LoggedOut,
    /// Readable but not a JSON object (or not JSON at all).
    Unrecognized(String),
    Known { raw: String, credential: Value },
}

pub(super) fn read_live_credential(
    credentials: &impl CredentialStore,
) -> Result<LiveCredential, String> {
    read_live_credential_with(credentials, false)
}

pub(super) fn read_live_credential_with(
    credentials: &impl CredentialStore,
    allow_unlock: bool,
) -> Result<LiveCredential, String> {
    let raw = if allow_unlock {
        credentials.read_for_switch()?
    } else {
        credentials.read()?
    };
    let Some(raw) = raw else {
        return Ok(LiveCredential::None);
    };
    let credential = match serde_json::from_str::<Value>(&raw) {
        Ok(value) if value.is_object() => value,
        _ => return Ok(LiveCredential::Unrecognized(raw)),
    };
    if identity::is_logged_out_metadata(&credential) {
        return Ok(LiveCredential::LoggedOut);
    }
    Ok(LiveCredential::Known { raw, credential })
}

fn is_internal_account_id(id: &str) -> bool {
    id == LOCAL_OFFICIAL_ACCOUNT_ID || id == META_ACCOUNT_ID
}

fn credential_claims(credential: &Value) -> Option<identity::IdentityClaims> {
    identity::identity_claims(credential)
}

fn account_has_sub(account: &StoredAccount, sub: &str) -> bool {
    if account.account_id.as_deref() == Some(sub) {
        return true;
    }
    account
        .snapshot_value()
        .and_then(|value| identity::identity_claims(&value))
        .and_then(|claims| claims.sub)
        .as_deref()
        == Some(sub)
}

fn account_refresh_token(account: &StoredAccount) -> Option<String> {
    account
        .snapshot_value()
        .and_then(|value| identity::refresh_token(&value).map(str::to_string))
}

fn account_access_token(account: &StoredAccount) -> Option<String> {
    account
        .snapshot_value()
        .and_then(|value| identity::access_token(&value).map(str::to_string))
}

/// Match a credential to a managed account in the required order: `sub`,
/// refresh token, email (case-insensitive), access token.
fn find_matching_in(
    accounts: &[(String, StoredAccount)],
    credential: &Value,
) -> Option<String> {
    let claims = credential_claims(credential);
    if let Some(sub) = claims.as_ref().and_then(|claims| claims.sub.as_deref()) {
        if let Some((id, _)) = accounts
            .iter()
            .find(|(id, account)| !is_internal_account_id(id) && account_has_sub(account, sub))
        {
            return Some(id.clone());
        }
    }
    if let Some(refresh) = identity::refresh_token(credential) {
        if let Some((id, _)) = accounts.iter().find(|(id, account)| {
            !is_internal_account_id(id)
                && account_refresh_token(account).as_deref() == Some(refresh)
        }) {
            return Some(id.clone());
        }
    }
    if let Some(email) = identity::live_email(credential) {
        if let Some((id, _)) = accounts.iter().find(|(id, account)| {
            !is_internal_account_id(id)
                && account
                    .email
                    .as_deref()
                    .is_some_and(|stored| stored.eq_ignore_ascii_case(&email))
        }) {
            return Some(id.clone());
        }
    }
    if let Some(access) = identity::access_token(credential) {
        if let Some((id, _)) = accounts.iter().find(|(id, account)| {
            !is_internal_account_id(id)
                && account_access_token(account).as_deref() == Some(access)
        }) {
            return Some(id.clone());
        }
    }
    None
}

pub(super) fn find_matching_account_id(
    db: &SqliteDbState,
    scope: &str,
    credential: &Value,
) -> Result<Option<String>, String> {
    let accounts = list_stored_accounts(db, scope)?;
    Ok(find_matching_in(&accounts, credential))
}

fn stash_key_for_credential(credential: &Value) -> String {
    if let Some(sub) = credential_claims(credential).and_then(|claims| claims.sub) {
        return sub;
    }
    if let Some(email) = identity::live_email(credential) {
        return identity::email_account_id(&email);
    }
    stash::UNRECOGNIZED_KEY.to_string()
}

pub(super) fn stash_unmanaged_login(
    app_data_dir: &Path,
    credential: &Value,
    raw: &str,
) -> Result<(), String> {
    stash::put(
        &stash::stash_path(app_data_dir),
        &stash_key_for_credential(credential),
        raw,
    )
}

pub(super) fn forget_stashed_login(
    app_data_dir: &Path,
    credential: &Value,
    account_id: &str,
) {
    let stash_path = stash::stash_path(app_data_dir);
    let mut keys = vec![stash_key_for_credential(credential)];
    if !keys.iter().any(|key| key == account_id) {
        keys.push(account_id.to_string());
    }
    for key in keys {
        if let Err(error) = stash::forget(&stash_path, &key) {
            log::warn!("Failed to clear the Antigravity login stash for {key}: {error}");
        }
    }
}

/// Refresh the stored snapshot of a *managed* account when `agy` rotated the
/// credential. Returns the matched account id; unmanaged logins stay unclaimed.
pub(super) fn update_managed_live_snapshot(
    db: &SqliteDbState,
    scope: &str,
    credential: &Value,
    raw: &str,
) -> Result<Option<String>, String> {
    let accounts = list_stored_accounts(db, scope)?;
    let Some(id) = find_matching_in(&accounts, credential) else {
        return Ok(None);
    };
    let Some((_, account)) = accounts.iter().find(|(record_id, _)| record_id == &id) else {
        return Ok(None);
    };
    if account.snapshot_value().as_ref() != Some(credential) {
        record_live_credential(db, scope, &id, raw, credential)?;
    }
    Ok(Some(id))
}

fn record_live_credential(
    db: &SqliteDbState,
    scope: &str,
    account_id: &str,
    raw: &str,
    credential: &Value,
) -> Result<(), String> {
    let now = Local::now().to_rfc3339();
    let mut patch: Vec<(&str, Value)> = vec![
        ("auth_snapshot", json!(raw)),
        ("last_refresh", json!(now)),
    ];
    let accounts = list_stored_accounts(db, scope)?;
    if let Some((_, account)) = accounts.iter().find(|(id, _)| id == account_id) {
        if account.email.is_none() {
            if let Some(email) = identity::live_email(credential) {
                patch.push(("email", json!(email)));
            }
        }
        if account.account_id.is_none() {
            if let Some(sub) = credential_claims(credential).and_then(|claims| claims.sub) {
                patch.push(("account_id", json!(sub)));
            }
        }
    }
    db.with_conn(|conn| db_patch_fields(conn, account_table(scope), account_id, &patch))?
        .ok_or_else(|| format!("Antigravity official account not found: {account_id}"))?;
    Ok(())
}

/// Import/refresh the live credential as an applied managed account. Used by
/// explicit save-local and by a completed sign-in flow.
pub(super) fn upsert_live_login(
    db: &SqliteDbState,
    scope: &str,
    raw: &str,
    credential: &Value,
) -> Result<String, String> {
    let accounts = list_stored_accounts(db, scope)?;
    let claims = credential_claims(credential);
    let email = identity::live_email(credential);
    let now = Local::now().to_rfc3339();

    if let Some(id) = find_matching_in(&accounts, credential) {
        let existing = accounts
            .iter()
            .find(|(record_id, _)| record_id == &id)
            .map(|(_, account)| account.clone())
            .ok_or_else(|| format!("Antigravity official account not found: {id}"))?;
        let mut patch: Vec<(&str, Value)> = vec![
            ("auth_snapshot", json!(raw)),
            ("last_refresh", json!(now)),
            ("updated_at", json!(now)),
        ];
        if existing.email.is_none() {
            if let Some(email) = email.as_ref() {
                patch.push(("email", json!(email)));
            }
        }
        if existing.name.trim().is_empty() {
            if let Some(name) = email
                .clone()
                .or_else(|| claims.as_ref().and_then(|claims| claims.name.clone()))
            {
                patch.push(("name", json!(name)));
            }
        }
        if existing.account_id.is_none() {
            if let Some(sub) = claims.as_ref().and_then(|claims| claims.sub.clone()) {
                patch.push(("account_id", json!(sub)));
            }
        }
        db.with_conn_mut(|conn| {
            db_transaction(conn, |tx| {
                db_patch_fields(tx, account_table(scope), &id, &patch).map(|_| ())
            })?;
            db_update_applied_status(conn, account_table(scope), Some(&id), &now)
        })?;
        return Ok(id);
    }

    let plain_id = claims
        .as_ref()
        .and_then(|claims| claims.sub.clone())
        .or_else(|| email.as_deref().map(identity::email_account_id))
        .unwrap_or_else(db_new_id);
    let id = if is_internal_account_id(&plain_id) {
        db_new_id()
    } else {
        plain_id
    };
    let display_name = email
        .clone()
        .or_else(|| claims.as_ref().and_then(|claims| claims.name.clone()))
        .unwrap_or_else(|| "Google Official Account".to_string());
    let content = StoredAccount {
        name: display_name,
        kind: "oauth".to_string(),
        email,
        auth_snapshot: Some(raw.to_string()),
        auth_mode: Some(OFFICIAL_AUTH_TYPE.to_string()),
        account_id: claims.and_then(|claims| claims.sub),
        project_id: None,
        plan_type: None,
        note: None,
        quota_buckets: None,
        last_refresh: Some(now.clone()),
        limit_short_label: None,
        limit_5h_text: None,
        limit_weekly_text: None,
        limit_5h_reset_at: None,
        limit_weekly_reset_at: None,
        last_limits_fetched_at: None,
        last_error: None,
        sort_index: Some(0),
        is_applied: true,
        created_at: Some(now.clone()),
        updated_at: Some(now),
    };
    persist_imported_account(db, scope, &id, &content)?;
    Ok(id)
}

fn account_order() -> Result<OrderSpec, String> {
    Ok(OrderSpec::new(vec![
        OrderField::json_integer("sort_index", OrderDirection::Asc)?,
        OrderField::json_text("created_at", OrderDirection::Asc)?,
    ]))
}

fn list_stored_accounts(
    db: &SqliteDbState,
    scope: &str,
) -> Result<Vec<(String, StoredAccount)>, String> {
    let order = account_order()?;
    let values = db.with_conn(|conn| db_list(conn, account_table(scope), Some(&order)))?;
    values
        .into_iter()
        .map(|value| StoredAccount::from_value(&value))
        .filter(|result| match result {
            Ok((id, _)) => !is_internal_account_id(id),
            Err(_) => true,
        })
        .collect()
}

fn read_stored_account(
    db: &SqliteDbState,
    scope: &str,
    account_id: &str,
) -> Result<Option<StoredAccount>, String> {
    let value = db.with_conn(|conn| db_get(conn, account_table(scope), account_id))?;
    value
        .map(|value| StoredAccount::from_value(&value).map(|(_, account)| account))
        .transpose()
}

pub(super) fn read_account_by_id(
    db: &SqliteDbState,
    scope: &str,
    account_id: &str,
) -> Result<AntigravityOfficialAccount, String> {
    let record = read_stored_account(db, scope, account_id)?
        .ok_or_else(|| format!("Antigravity official account not found: {account_id}"))?;
    Ok(record.into_account(account_id.to_string()))
}

#[allow(dead_code)]
fn read_switch_incomplete(db: &SqliteDbState, scope: &str) -> Result<bool, String> {
    let value = db.with_conn(|conn| db_get(conn, account_table(scope), META_ACCOUNT_ID))?;
    Ok(value
        .and_then(|value| {
            value
                .get("switch_incomplete")
                .and_then(Value::as_bool)
        })
        .unwrap_or(false))
}

fn write_switch_incomplete(
    db: &SqliteDbState,
    scope: &str,
    incomplete: bool,
) -> Result<(), String> {
    db.with_conn(|conn| {
        db_put(
            conn,
            account_table(scope),
            META_ACCOUNT_ID,
            &json!({ "switch_incomplete": incomplete }),
        )
    })
}

fn build_virtual_local_account(
    raw_snapshot: &str,
    credential: &Value,
    is_applied: bool,
) -> AntigravityOfficialAccount {
    let now = Local::now().to_rfc3339();
    let email = identity::live_email(credential);
    AntigravityOfficialAccount {
        id: LOCAL_OFFICIAL_ACCOUNT_ID.to_string(),
        name: email
            .clone()
            .unwrap_or_else(|| LOCAL_OFFICIAL_ACCOUNT_ID.to_string()),
        kind: "local".to_string(),
        email,
        auth_snapshot: Some(raw_snapshot.to_string()),
        auth_mode: Some(OFFICIAL_AUTH_TYPE.to_string()),
        account_id: credential_claims(credential).and_then(|claims| claims.sub),
        project_id: None,
        plan_type: None,
        note: None,
        quota_buckets: None,
        last_refresh: None,
        token_expires_at: token_expires_at_from_snapshot(raw_snapshot),
        access_token_preview: token_preview_from_snapshot(raw_snapshot, "/token/access_token")
            .or_else(|| token_preview_from_snapshot(raw_snapshot, "/access_token")),
        refresh_token_preview: token_preview_from_snapshot(raw_snapshot, "/token/refresh_token")
            .or_else(|| token_preview_from_snapshot(raw_snapshot, "/refresh_token")),
        limit_short_label: None,
        limit_5h_text: None,
        limit_weekly_text: None,
        limit_5h_reset_at: None,
        limit_weekly_reset_at: None,
        last_limits_fetched_at: None,
        last_error: None,
        sort_index: None,
        is_applied,
        is_virtual: true,
        created_at: now.clone(),
        updated_at: now,
    }
}

fn token_preview_from_snapshot(snapshot: &str, pointer: &str) -> Option<String> {
    let parsed = serde_json::from_str::<Value>(snapshot).ok()?;
    parsed
        .pointer(pointer)
        .and_then(Value::as_str)
        .and_then(mask_token_preview)
}

fn mask_token_preview(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let char_count = trimmed.chars().count();
    if char_count <= 12 {
        return Some(trimmed.to_string());
    }
    let head: String = trimmed.chars().take(6).collect();
    let tail: String = trimmed
        .chars()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Some(format!("{head}...{tail}"))
}

fn token_expires_at_from_snapshot(snapshot: &str) -> Option<i64> {
    let parsed = serde_json::from_str::<Value>(snapshot).ok()?;
    parsed
        .pointer("/token/expiry")
        .and_then(Value::as_str)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.timestamp())
        .or_else(|| {
            parsed
                .pointer("/expiry_date")
                .and_then(Value::as_i64)
                .map(|value| value / 1000)
        })
}

fn persist_imported_account(
    db: &SqliteDbState,
    scope: &str,
    id: &str,
    content: &StoredAccount,
) -> Result<(), String> {
    let value = content.to_value()?;
    db.with_conn_mut(|conn| {
        db_transaction(conn, |tx| {
            if content.is_applied {
                db_patch_where_bool(
                    tx,
                    account_table(scope),
                    &JsonFieldPath::new("is_applied")?,
                    true,
                    &[("is_applied", json!(false))],
                )?;
            }
            db_put(tx, account_table(scope), id, &value)
        })
    })
}

fn persist_quota_result(
    db: &SqliteDbState,
    scope: &str,
    account_id: &str,
    result: Result<cli_quota::QuotaFetchResult, String>,
) -> Result<cli_quota::QuotaFetchResult, String> {
    let quota = match result {
        Ok(quota) => quota,
        Err(error) => {
            db.with_conn(|conn| {
                db_patch_fields(
                    conn,
                    account_table(scope),
                    account_id,
                    &[("last_error", json!(error))],
                )
            })?;
            return Err(error);
        }
    };
    let now_str = Local::now().to_rfc3339();
    let buckets = serde_json::to_value(&quota.buckets)
        .map_err(|error| format!("Failed to encode Antigravity quota buckets: {error}"))?;
    let mut fields: Vec<(&str, Value)> = vec![
        ("quota_buckets", buckets),
        (
            "limit_short_label",
            quota
                .limit_short_label
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "limit_5h_text",
            quota
                .limit_5h_text
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "limit_5h_reset_at",
            quota
                .limit_5h_reset_at
                .map(|value| Value::Number(value.into()))
                .unwrap_or(Value::Null),
        ),
        (
            "limit_weekly_text",
            quota
                .limit_weekly_text
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "limit_weekly_reset_at",
            quota
                .limit_weekly_reset_at
                .map(|value| Value::Number(value.into()))
                .unwrap_or(Value::Null),
        ),
        (
            "last_limits_fetched_at",
            Value::String(quota.last_limits_fetched_at.clone()),
        ),
        ("last_error", Value::Null),
        ("updated_at", Value::String(now_str.clone())),
    ];
    if let Some(renewed) = quota.renewed_snapshot.as_deref() {
        fields.push(("auth_snapshot", Value::String(renewed.to_string())));
        fields.push(("last_refresh", Value::String(now_str)));
    }
    if let Some(discovered_email) = quota.discovered_email.as_deref() {
        if let Ok(Some(existing)) = read_stored_account(db, scope, account_id) {
            if existing.email.as_deref().map(str::trim).filter(|v| !v.is_empty()).is_none() {
                fields.push(("email", Value::String(discovered_email.to_string())));
            }
            let existing_name = existing.name.trim();
            if existing_name.is_empty()
                || existing_name == "Google Official Account"
                || existing_name == "Local OAuth Account"
            {
                fields.push(("name", Value::String(discovered_email.to_string())));
            }
        }
    }
    db.with_conn(|conn| {
        db_patch_fields(conn, account_table(scope), account_id, &fields)?
            .ok_or_else(|| format!("Antigravity official account not found: {account_id}"))?;
        Ok(())
    })?;
    Ok(quota)
}

fn apply_quota_result_to_account(
    account: &mut AntigravityOfficialAccount,
    quota: &cli_quota::QuotaFetchResult,
) {
    account.quota_buckets = Some(quota.buckets.clone());
    account.limit_short_label = quota.limit_short_label.clone();
    account.limit_5h_text = quota.limit_5h_text.clone();
    account.limit_5h_reset_at = quota.limit_5h_reset_at;
    account.limit_weekly_text = quota.limit_weekly_text.clone();
    account.limit_weekly_reset_at = quota.limit_weekly_reset_at;
    account.last_limits_fetched_at = Some(quota.last_limits_fetched_at.clone());
    account.last_error = None;
}

fn copy_text_to_clipboard(value: &str) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        let mut clipboard = arboard::Clipboard::new()
            .map_err(|error| format!("Failed to access system clipboard: {error}"))?;
        clipboard
            .set_text(value.to_string())
            .map_err(|error| format!("Failed to copy token to clipboard: {error}"))
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = value;
        Err("unsupported_in_headless: system clipboard is not available in headless mode".to_string())
    }
}

pub(super) async fn app_proxy_url(db: &SqliteDbState) -> Option<String> {
    match crate::http_client::get_proxy_from_settings(db).await {
        Ok((ProxyMode::Custom, url)) if !url.trim().is_empty() => Some(url),
        _ => None,
    }
}

fn keychain_matches_snapshot(snapshot: &str) -> Result<bool, String> {
    let Some(current) = credential_store::read_credential_text_for_switch()? else {
        return Ok(false);
    };
    let expected = serde_json::from_str::<Value>(snapshot)
        .ok()
        .and_then(|value| identity::refresh_token(&value).map(str::to_string));
    let actual = serde_json::from_str::<Value>(&current)
        .ok()
        .and_then(|value| identity::refresh_token(&value).map(str::to_string));
    Ok(match expected {
        Some(expected) => actual.as_deref() == Some(expected.as_str()),
        None => current == snapshot,
    })
}

// ---- Public driver API ------------------------------------------------------

pub fn list_official_accounts(
    db: &SqliteDbState,
    scope: &str,
) -> Result<Vec<AntigravityOfficialAccount>, String> {
    list_official_accounts_with_store(db, scope, &OsCredentialStore)
}

/// Make `is_applied` follow the live credential store, the only source of
/// truth. The stored flag can drift when an old `agy` / `agy acp` process
/// renews its token and writes its previous account back into the system
/// credential store. The in-memory rows are rewritten first; the SQLite flag is
/// synced best-effort so a read-only list still returns the live truth.
fn reconcile_applied_with_live(
    db: &SqliteDbState,
    scope: &str,
    records: &mut [(String, StoredAccount)],
    matched_id: Option<&str>,
) {
    let is_consistent = records.iter().all(|(record_id, account)| {
        account.is_applied == (matched_id == Some(record_id.as_str()))
    });
    if is_consistent {
        return;
    }
    for (record_id, account) in records.iter_mut() {
        account.is_applied = matched_id == Some(record_id.as_str());
    }
    let now = Local::now().to_rfc3339();
    if let Err(error) = db.with_conn_mut(|conn| {
        db_update_applied_status(conn, account_table(scope), matched_id, &now)
    }) {
        log::debug!(
            "Failed to sync the Antigravity applied account from the live credential: {error}"
        );
    }
}

fn list_official_accounts_with_store(
    db: &SqliteDbState,
    scope: &str,
    credentials: &impl CredentialStore,
) -> Result<Vec<AntigravityOfficialAccount>, String> {
    let mut records = list_stored_accounts(db, scope)?;
    let mut live_known: Option<(Option<String>, String, Value)> = None;

    match read_live_credential(credentials) {
        Ok(LiveCredential::Known { raw, credential }) => {
            let matched = find_matching_in(&records, &credential);
            if let Some(id) = matched.as_ref() {
                let changed = records
                    .iter()
                    .find(|(record_id, _)| record_id == id)
                    .and_then(|(_, account)| account.snapshot_value())
                    .as_ref()
                    != Some(&credential);
                if changed {
                    if let Err(error) = record_live_credential(db, scope, id, &raw, &credential) {
                        log::debug!("Failed to refresh the Antigravity account snapshot: {error}");
                    } else if let Some((_, account)) =
                        records.iter_mut().find(|(record_id, _)| record_id == id)
                    {
                        account.auth_snapshot = Some(raw.clone());
                    }
                }
            }
            reconcile_applied_with_live(db, scope, &mut records, matched.as_deref());
            live_known = Some((matched, raw, credential));
        }
        Ok(_) => {
            // `None` / `LoggedOut` / `Unrecognized`: no saved account is the
            // live sign-in any more.
            reconcile_applied_with_live(db, scope, &mut records, None);
        }
        Err(error) => {
            // An unreadable store (e.g. a locked Secret Service) falls back to
            // the persisted flags instead of clearing them.
            log::debug!("Failed to read the Antigravity credential store: {error}");
        }
    }

    let mut accounts: Vec<AntigravityOfficialAccount> = records
        .iter()
        .map(|(id, account)| account.clone().into_account(id.clone()))
        .collect();

    if let Some((None, raw, credential)) = live_known {
        // The live login is unmanaged; the reconciliation above cleared every
        // saved flag, so the virtual row is the applied one.
        accounts.push(build_virtual_local_account(&raw, &credential, true));
    }

    Ok(accounts)
}

pub async fn save_local_official_account(
    db: &SqliteDbState,
    scope: &str,
    app_data_dir: &Path,
) -> Result<AntigravityOfficialAccount, String> {
    let _operation = ACCOUNT_OPERATION_LOCK.lock().await;
    login_flow::cancel_pending_for_switch().await;

    match read_live_credential_with(&OsCredentialStore, true)? {
        LiveCredential::None => {
            Err("No Antigravity CLI login found in the OS credential store".to_string())
        }
        LiveCredential::LoggedOut => Err(
            "Antigravity is signed out; sign in through the official CLI or desktop app first"
                .to_string(),
        ),
        LiveCredential::Unrecognized(raw) => {
            stash::put(
                &stash::stash_path(app_data_dir),
                stash::UNRECOGNIZED_KEY,
                &raw,
            )?;
            Err("The Antigravity login format is not recognized; it was saved to the login stash and left untouched".to_string())
        }
        LiveCredential::Known { raw, credential } => {
            let account_id = upsert_live_login(db, scope, &raw, &credential)?;
            forget_stashed_login(app_data_dir, &credential, &account_id);
            credential_store::sync_existing_fallback_files(Some(&raw))?;
            credential_store::clear_desktop_user_scope()?;
            ensure_official_settings_file()?;
            let account = read_account_by_id(db, scope, &account_id)?;
            log::debug!("Saved Antigravity local account {account_id}");
            Ok(account)
        }
    }
}

/// Live Antigravity process state for the plugin page.
pub fn get_process_status() -> AntigravityProcessStatus {
    AntigravityProcessStatus {
        cli_running: cli_locator::is_cli_running(),
        desktop_running: cli_locator::is_desktop_running(),
    }
}

/// Stop every running Antigravity process that would keep serving the previous
/// credential and relaunch the desktop app. Used by the plugin page's manual
/// restart action; account switching runs the same hooks through
/// `apply_official_account_with_store`.
pub fn restart_running_processes() -> Result<AntigravityProcessRestartResult, String> {
    restart_running_processes_with_hooks(
        cli_locator::is_cli_running,
        cli_locator::stop_cli_processes,
        cli_locator::is_desktop_running,
        cli_locator::restart_desktop_app,
    )
}

fn restart_running_processes_with_hooks(
    is_cli_running: impl Fn() -> bool,
    stop_cli: impl Fn() -> bool,
    is_desktop_running: impl Fn() -> bool,
    restart_desktop: impl Fn() -> Result<bool, String>,
) -> Result<AntigravityProcessRestartResult, String> {
    let cli_stop_attempted = if is_cli_running() { stop_cli() } else { false };
    let desktop_restarted = if is_desktop_running() {
        restart_desktop()?
    } else {
        false
    };
    let cli_running = is_cli_running();
    let desktop_running = if desktop_restarted {
        false
    } else {
        is_desktop_running()
    };
    Ok(AntigravityProcessRestartResult {
        cli_stopped: cli_stop_attempted && !cli_running,
        desktop_restarted,
        cli_running,
        desktop_running,
    })
}

pub async fn apply_official_account(
    db: &SqliteDbState,
    scope: &str,
    app_data_dir: &Path,
    account_id: &str,
) -> Result<ApplyOfficialAccountResult, String> {
    let _operation = ACCOUNT_OPERATION_LOCK.lock().await;
    login_flow::cancel_pending_for_switch().await;
    let restart_mode = crate::settings::store::load_settings_from_sqlite_state(db)
        .map(|settings| settings.antigravity_process_restart_mode)
        .unwrap_or_else(|_| crate::settings::types::default_antigravity_process_restart_mode());
    let auto_restart = restart_mode == "auto";
    apply_official_account_with_store(
        db,
        scope,
        app_data_dir,
        account_id,
        &OsCredentialStore,
        auto_restart,
        cli_locator::stop_cli_processes,
        cli_locator::is_cli_running,
        cli_locator::stop_desktop_processes,
        cli_locator::launch_desktop_app,
        cli_locator::is_desktop_running,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn apply_official_account_with_store(
    db: &SqliteDbState,
    scope: &str,
    app_data_dir: &Path,
    account_id: &str,
    credentials: &impl CredentialStore,
    auto_restart: bool,
    stop_cli: impl Fn() -> bool,
    is_cli_running: impl Fn() -> bool,
    stop_desktop: impl Fn() -> Result<bool, String>,
    launch_desktop: impl Fn() -> Result<(), String>,
    is_desktop_running: impl Fn() -> bool,
) -> Result<ApplyOfficialAccountResult, String> {
    if is_internal_account_id(account_id) {
        return Err(
            "The live Antigravity login is already active; save it before switching accounts"
                .to_string(),
        );
    }
    let target = read_stored_account(db, scope, account_id)?
        .ok_or_else(|| format!("Antigravity official account not found: {account_id}"))?;
    let stored_snapshot = target
        .snapshot_text()
        .ok_or_else(|| "Official account has no authentication snapshot".to_string())?
        .to_string();
    // Recover whatever the credential store holds before overwriting it.
    let mut already_current = false;
    let mut live_snapshot: Option<String> = None;
    match read_live_credential_with(credentials, true)? {
        LiveCredential::None | LiveCredential::LoggedOut => {}
        LiveCredential::Unrecognized(raw) => {
            stash::put(
                &stash::stash_path(app_data_dir),
                stash::UNRECOGNIZED_KEY,
                &raw,
            )?;
        }
        LiveCredential::Known { raw, credential } => {
            let matched = update_managed_live_snapshot(db, scope, &credential, &raw)?;
            if matched.is_none() {
                stash_unmanaged_login(app_data_dir, &credential, &raw)?;
            }
            already_current = matched.as_deref() == Some(account_id);
            if already_current {
                live_snapshot = Some(raw);
            }
        }
    }

    let mut cli_stop_attempted = false;
    let mut desktop_stopped = false;
    let effective_snapshot = if already_current {
        match live_snapshot {
            Some(snapshot) => snapshot,
            None => stored_snapshot.clone(),
        }
    } else {
        // The old processes keep their startup account and can overwrite the
        // new credential when their token renews; stop them before the write in
        // `auto` mode. A failed desktop stop must not block the switch: the new
        // credential is still correct for the next launch.
        if auto_restart {
            cli_stop_attempted = stop_cli();
            match stop_desktop() {
                Ok(stopped) => desktop_stopped = stopped,
                Err(error) => {
                    log::warn!(
                        "Failed to stop Antigravity Desktop before switching accounts: {error}"
                    );
                }
            }
        }
        // Persist the intent before touching the store; a failed switch keeps
        // this flag so a retry cannot be mistaken for success.
        write_switch_incomplete(db, scope, true)?;
        credentials.replace(Some(&stored_snapshot))?;
        let expected = serde_json::from_str::<Value>(&stored_snapshot)
            .ok()
            .and_then(|value| identity::refresh_token(&value).map(str::to_string));
        let mut verified = None;
        for _ in 0..2 {
            if let Ok(LiveCredential::Known { raw, credential }) = read_live_credential(credentials)
            {
                let matches = match expected.as_deref() {
                    Some(expected) => identity::refresh_token(&credential) == Some(expected),
                    None => true,
                };
                if matches {
                    verified = Some(raw);
                    break;
                }
            }
        }
        verified.ok_or_else(|| {
            "The keychain write completed, but agy's current account could not be verified. Retry the switch."
                .to_string()
        })?
    };

    finalize_switch(db, scope, &effective_snapshot, account_id)?;
    let mut desktop_restarted = false;
    if desktop_stopped {
        match launch_desktop() {
            Ok(()) => desktop_restarted = true,
            Err(error) => {
                log::warn!("Failed to relaunch Antigravity Desktop after switching accounts: {error}");
            }
        }
    }
    let cli_running = is_cli_running();
    let desktop_running = if desktop_restarted {
        false
    } else {
        is_desktop_running()
    };
    Ok(ApplyOfficialAccountResult {
        desktop_running,
        cli_running,
        cli_stopped: cli_stop_attempted && !cli_running,
        desktop_restarted,
    })
}

fn finalize_switch(
    db: &SqliteDbState,
    scope: &str,
    snapshot: &str,
    account_id: &str,
) -> Result<(), String> {
    // Mark the switch as unfinished until every follow-up step succeeds; a
    // later call will re-run the idempotent steps even if the keychain already
    // holds the target account.
    write_switch_incomplete(db, scope, true)?;
    credential_store::sync_existing_fallback_files(Some(snapshot))?;
    credential_store::clear_desktop_user_scope()?;
    ensure_official_settings_file()?;
    let now = Local::now().to_rfc3339();
    db.with_conn_mut(|conn| {
        db_update_applied_status(conn, account_table(scope), Some(account_id), &now)?;
        db_put(
            conn,
            account_table(scope),
            META_ACCOUNT_ID,
            &json!({ "switch_incomplete": false }),
        )
    })
}

pub fn delete_official_account(
    db: &SqliteDbState,
    scope: &str,
    account_id: &str,
) -> Result<(), String> {
    if is_internal_account_id(account_id) {
        return Err("The Antigravity local account cannot be deleted".to_string());
    }
    let account = read_stored_account(db, scope, account_id)?
        .ok_or_else(|| format!("Antigravity official account not found: {account_id}"))?;
    if account.is_applied {
        return Err("The applied Antigravity official account cannot be deleted".to_string());
    }
    // Also protect a login that `agy`/the desktop app signed into outside this
    // manager: the row may still say inactive while the credential store holds
    // it. Routine reads never prompt to unlock the Secret Service.
    if let Ok(LiveCredential::Known { credential, .. }) =
        read_live_credential_with(&OsCredentialStore, false)
    {
        let accounts = list_stored_accounts(db, scope)?;
        if find_matching_in(&accounts, &credential).as_deref() == Some(account_id) {
            return Err(
                "The account is currently signed in to Antigravity; switch away before deleting it"
                    .to_string(),
            );
        }
    }
    db.with_conn(|conn| db_delete(conn, account_table(scope), account_id).map(|_| ()))?;
    Ok(())
}

pub async fn refresh_official_account_limits(
    db: &SqliteDbState,
    scope: &str,
    account_id: &str,
    force: bool,
) -> Result<AntigravityOfficialAccount, String> {
    let (snapshot, email, is_applied, is_local) = if account_id == LOCAL_OFFICIAL_ACCOUNT_ID {
        match read_live_credential_with(&OsCredentialStore, true)? {
            LiveCredential::Known { raw, credential } => {
                let is_applied = !list_stored_accounts(db, scope)?
                    .iter()
                    .any(|(_, account)| account.is_applied);
                (raw, identity::live_email(&credential), is_applied, true)
            }
            _ => {
                return Err(
                    "No Antigravity CLI login found in the OS credential store".to_string()
                )
            }
        }
    } else {
        let account = read_stored_account(db, scope, account_id)?
            .ok_or_else(|| format!("Antigravity official account not found: {account_id}"))?;
        let snapshot = account
            .snapshot_text()
            .ok_or_else(|| "Official account has no authentication snapshot".to_string())?
            .to_string();
        (snapshot, account.email.clone(), account.is_applied, false)
    };

    let proxy_url = app_proxy_url(db).await;
    let quota =
        cli_quota::fetch_quota(account_id, &snapshot, email.as_deref(), proxy_url.as_deref(), force)
            .await;

    let _operation = ACCOUNT_OPERATION_LOCK.lock().await;

    if is_local {
        let quota = quota?;
        if !keychain_matches_snapshot(&snapshot)? {
            return Err(
                "The live Antigravity account changed while its quota was being read; refresh again"
                    .to_string(),
            );
        }
        if let Some(renewed) = quota.renewed_snapshot.as_deref() {
            credential_store::write_credential_text(renewed)?;
            credential_store::sync_existing_fallback_files(Some(renewed))?;
        }
        let current_raw =
            credential_store::read_credential_text_for_switch()?.unwrap_or(snapshot);
        let credential = serde_json::from_str::<Value>(&current_raw).unwrap_or_else(|_| json!({}));
        let mut account = build_virtual_local_account(&current_raw, &credential, is_applied);
        apply_quota_result_to_account(&mut account, &quota);
        return Ok(account);
    }

    let quota = persist_quota_result(db, scope, account_id, quota)?;
    if is_applied {
        if let Some(renewed) = quota.renewed_snapshot.as_deref() {
            if keychain_matches_snapshot(&snapshot)? {
                credential_store::write_credential_text(renewed)?;
                credential_store::sync_existing_fallback_files(Some(renewed))?;
            }
        }
    }
    read_account_by_id(db, scope, account_id)
}

pub fn update_official_account_meta(
    db: &SqliteDbState,
    scope: &str,
    account_id: &str,
    note: Option<String>,
    plan_type: Option<String>,
) -> Result<AntigravityOfficialAccount, String> {
    if is_internal_account_id(account_id) {
        return Err("The Antigravity local account has no editable metadata".to_string());
    }
    // The UI always sends both fields; `null` / an empty string clears a field.
    let note = note.unwrap_or_default();
    let note = note.trim();
    let plan_type = plan_type.unwrap_or_default();
    let plan_type = plan_type.trim();
    let patch = [
        (
            "note",
            if note.is_empty() {
                Value::Null
            } else {
                Value::String(note.to_string())
            },
        ),
        (
            "plan_type",
            if plan_type.is_empty() {
                Value::Null
            } else {
                Value::String(plan_type.to_string())
            },
        ),
    ];
    db.with_conn(|conn| db_patch_fields(conn, account_table(scope), account_id, &patch))?
        .ok_or_else(|| format!("Antigravity official account not found: {account_id}"))?;
    read_account_by_id(db, scope, account_id)
}

pub fn copy_official_account_token(
    db: &SqliteDbState,
    scope: &str,
    account_id: &str,
    token_kind: &str,
) -> Result<(), String> {
    let snapshot = if account_id == LOCAL_OFFICIAL_ACCOUNT_ID {
        credential_store::read_credential_text_for_switch()?.ok_or_else(|| {
            "No Antigravity CLI login found in the OS credential store".to_string()
        })?
    } else {
        read_stored_account(db, scope, account_id)?
            .ok_or_else(|| format!("Account not found: {account_id}"))?
            .snapshot_text()
            .map(str::to_string)
            .ok_or_else(|| "Official account has no authentication snapshot".to_string())?
    };

    let parsed = serde_json::from_str::<Value>(&snapshot)
        .map_err(|error| format!("Failed to parse account snapshot: {error}"))?;
    let token = match token_kind {
        "refresh" => parsed
            .pointer("/token/refresh_token")
            .or_else(|| parsed.pointer("/refresh_token"))
            .and_then(Value::as_str),
        _ => parsed
            .pointer("/token/access_token")
            .or_else(|| parsed.pointer("/access_token"))
            .and_then(Value::as_str),
    };
    let token = token
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| format!("No {token_kind} token available in account snapshot"))?;
    copy_text_to_clipboard(token)
}

pub fn abandon_pending_logins_blocking() {
    login_flow::abandon_pending_logins_blocking();
}

pub const ANTIGRAVITY_CLI_HOME_ENV_KEY: &str = "ANTIGRAVITY_CLI_HOME";

/// Resolve the `agy` root the same way the CLI plugin does: env override >
/// shell profile > `~/.gemini/antigravity-cli`.
pub fn resolve_antigravity_root_dir() -> Result<PathBuf, String> {
    if let Some(env_root_dir) = std::env::var(ANTIGRAVITY_CLI_HOME_ENV_KEY)
        .ok()
        .and_then(|value| antigravity_root_dir_from_home_override(&value))
    {
        return Ok(env_root_dir);
    }
    if let Some(shell_root_dir) =
        crate::coding::open_code::shell_env::get_env_from_shell_config(
            ANTIGRAVITY_CLI_HOME_ENV_KEY,
        )
        .and_then(|home_dir| antigravity_root_dir_from_home_override(&home_dir))
    {
        return Ok(shell_root_dir);
    }
    let home = dirs::home_dir().ok_or_else(|| "Failed to resolve home directory".to_string())?;
    Ok(home.join(".gemini").join("antigravity-cli"))
}

fn antigravity_root_dir_from_home_override(home_dir: &str) -> Option<PathBuf> {
    let trimmed = home_dir.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = PathBuf::from(trimmed);
    if candidate.file_name().and_then(|name| name.to_str()) == Some("antigravity-cli") {
        Some(candidate)
    } else {
        Some(candidate.join(".gemini").join("antigravity-cli"))
    }
}

fn cli_root_dir() -> Result<PathBuf, String> {
    resolve_antigravity_root_dir()
}

/// Minimal official-OAuth cleanup for `agy`'s own settings file:
/// `security.auth.selectedType = "oauth-personal"` and no stale top-level
/// `modelProvider`.
pub(super) fn ensure_official_settings_file() -> Result<(), String> {
    let path = cli_root_dir()?.join(SETTINGS_FILE_NAME);
    if !path.exists() {
        return Ok(());
    }
    let contents = std::fs::read_to_string(&path).map_err(|error| {
        format!(
            "Failed to read Antigravity settings file at {}: {error}",
            path.display()
        )
    })?;
    let mut value: Value = serde_json::from_str(&contents).map_err(|error| {
        format!(
            "Invalid Antigravity settings JSON at {}: {error}",
            path.display()
        )
    })?;
    if !value.is_object() {
        value = json!({});
    }
    {
        let object = value.as_object_mut().expect("object checked above");
        let security = object.entry("security").or_insert_with(|| json!({}));
        if !security.is_object() {
            *security = json!({});
        }
        let security_object = security.as_object_mut().expect("object checked above");
        let auth = security_object.entry("auth").or_insert_with(|| json!({}));
        if !auth.is_object() {
            *auth = json!({});
        }
        auth.as_object_mut()
            .expect("object checked above")
            .insert("selectedType".to_string(), json!(OFFICIAL_AUTH_TYPE));
    }
    if let Some(object) = value.as_object_mut() {
        object.remove("modelProvider");
    }
    let serialized = serde_json::to_string_pretty(&value)
        .map_err(|error| format!("Failed to format Antigravity settings JSON: {error}"))?;
    std::fs::write(&path, serialized).map_err(|error| {
        format!(
            "Failed to write Antigravity settings file at {}: {error}",
            path.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    #[derive(Default)]
    struct MemoryCredentials {
        value: Mutex<Option<String>>,
        writes: AtomicUsize,
        fail_read: AtomicBool,
        ignore_writes: AtomicBool,
    }

    impl CredentialStore for MemoryCredentials {
        fn read(&self) -> Result<Option<String>, String> {
            if self.fail_read.load(Ordering::SeqCst) {
                return Err("test credential read failure".to_string());
            }
            Ok(self.value.lock().unwrap().clone())
        }

        fn replace(&self, snapshot: Option<&str>) -> Result<(), String> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            if self.ignore_writes.load(Ordering::SeqCst) {
                return Ok(());
            }
            *self.value.lock().unwrap() = snapshot.map(str::to_string);
            Ok(())
        }
    }

    fn login_snapshot(account: &str) -> String {
        json!({"auth_method": "consumer", "runtime_owned": {"keep": true}, "token": {
            "access_token": format!("{account}-access"),
            "refresh_token": format!("{account}-refresh"),
            "id_token": format!("{account}-id"),
            "expiry": "2099-01-01T00:00:00Z"
        }})
        .to_string()
    }

    fn jwt_with_email(email: &str) -> String {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
        let payload =
            URL_SAFE_NO_PAD.encode(json!({"sub": format!("sub-{email}"), "email": email}).to_string());
        format!("{header}.{payload}.sig")
    }

    fn set_test_roots(temp: &std::path::Path) {
        let cli_root = temp.join(".gemini").join("antigravity-cli");
        std::fs::create_dir_all(&cli_root).unwrap();
        std::env::set_var(ANTIGRAVITY_CLI_HOME_ENV_KEY, &cli_root);
        std::env::set_var("AITOOLBOX_ANTIGRAVITY_TEST_HOME", temp);
        std::env::set_var(
            "AITOOLBOX_ANTIGRAVITY_TEST_DESKTOP_DIR",
            temp.join("Antigravity"),
        );
    }

    fn install_test_settings(root: &std::path::Path, contents: &str) {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join(SETTINGS_FILE_NAME), contents).unwrap();
    }

    fn stored_account(applied: bool) -> StoredAccount {
        StoredAccount {
            name: "Account".to_string(),
            kind: "oauth".to_string(),
            auth_snapshot: Some("{}".to_string()),
            is_applied: applied,
            limit_weekly_text: Some("50% remaining".to_string()),
            project_id: Some("saved-project".to_string()),
            last_limits_fetched_at: Some("previous-quota-time".to_string()),
            note: Some("keep note".to_string()),
            created_at: Some("created".to_string()),
            updated_at: Some("updated".to_string()),
            ..StoredAccount::default()
        }
    }

    fn switch_fixture() -> (
        SqliteDbState,
        tempfile::TempDir,
        std::path::PathBuf,
        MemoryCredentials,
    ) {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let temp = tempfile::tempdir().unwrap();
        set_test_roots(temp.path());
        let root = temp.path().join(".gemini").join("antigravity-cli");
        install_test_settings(
            &root,
            r#"{"security":{"auth":{"selectedType":"oauth-personal"}},"modelProvider":"stale"}"#,
        );
        for id in ["B", "C"] {
            let mut content = stored_account(false);
            content.auth_snapshot = Some(login_snapshot(id));
            persist_imported_account(&db, ANTIGRAVITY_ACCOUNT_SCOPE, id, &content).unwrap();
        }
        (db, temp, root, MemoryCredentials::default())
    }

    fn app_data(temp: &std::path::Path) -> std::path::PathBuf {
        temp.join("app-data")
    }

    fn read_account(db: &SqliteDbState, id: &str) -> StoredAccount {
        read_stored_account(db, ANTIGRAVITY_ACCOUNT_SCOPE, id)
            .unwrap()
            .unwrap_or_else(|| panic!("account {id}"))
    }

    #[tokio::test]
    async fn switching_stashes_an_unmanaged_login_and_verifies_the_write() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, _root, credentials) = switch_fixture();
        let original = login_snapshot("default-A");
        credentials.replace(Some(&original)).unwrap();

        let result = apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            false,
            || false,
            || false,
            || Ok(false),
            || Ok(()),
            || false,
        )
        .await
        .unwrap();
        assert!(!result.desktop_running);
        assert!(!result.cli_running);
        assert!(!result.cli_stopped);
        assert_eq!(credentials.read().unwrap(), Some(login_snapshot("B")));
        assert!(read_account(&db, "B").is_applied);
        assert!(!read_account(&db, "C").is_applied);
        assert!(!read_switch_incomplete(&db, ANTIGRAVITY_ACCOUNT_SCOPE).unwrap());

        let stash_path = stash::stash_path(&app_data(temp.path()));
        assert_eq!(
            stash::raw_of(&stash_path, stash::UNRECOGNIZED_KEY).as_deref(),
            Some(original.as_str())
        );
    }

    #[tokio::test]
    async fn prompt_mode_reports_running_processes_without_stopping_them() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, _root, credentials) = switch_fixture();
        credentials.replace(Some(&login_snapshot("default-A"))).unwrap();
        let stop_cli_called = AtomicBool::new(false);
        let stop_desktop_called = AtomicBool::new(false);
        let launch_called = AtomicBool::new(false);

        let result = apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            false,
            || {
                stop_cli_called.store(true, Ordering::SeqCst);
                true
            },
            || true,
            || {
                stop_desktop_called.store(true, Ordering::SeqCst);
                Ok(true)
            },
            || {
                launch_called.store(true, Ordering::SeqCst);
                Ok(())
            },
            || true,
        )
        .await
        .unwrap();

        // `prompt` / `off` never touch either process; the live state is passed
        // through so the UI can offer a manual restart.
        assert!(!stop_cli_called.load(Ordering::SeqCst));
        assert!(!stop_desktop_called.load(Ordering::SeqCst));
        assert!(!launch_called.load(Ordering::SeqCst));
        assert!(result.cli_running);
        assert!(!result.cli_stopped);
        assert!(result.desktop_running);
        assert!(!result.desktop_restarted);
        assert_eq!(credentials.read().unwrap(), Some(login_snapshot("B")));
    }

    #[tokio::test]
    async fn stopping_runs_before_the_credential_write_and_reports_success() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, _root, credentials) = switch_fixture();
        credentials.replace(Some(&login_snapshot("default-A"))).unwrap();
        credentials.writes.store(0, Ordering::SeqCst);
        let stop_called = AtomicBool::new(false);
        let writes_when_stopped = AtomicUsize::new(usize::MAX);

        let result = apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            true,
            || {
                stop_called.store(true, Ordering::SeqCst);
                writes_when_stopped.store(
                    credentials.writes.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
                true
            },
            || false,
            || Ok(false),
            || Ok(()),
            || false,
        )
        .await
        .unwrap();

        assert!(stop_called.load(Ordering::SeqCst));
        assert_eq!(
            writes_when_stopped.load(Ordering::SeqCst),
            0,
            "the stop hook must run before the credential store is written"
        );
        assert!(credentials.writes.load(Ordering::SeqCst) > 0);
        assert_eq!(credentials.read().unwrap(), Some(login_snapshot("B")));
        assert!(!result.cli_running);
        assert!(result.cli_stopped);
        assert!(!result.desktop_restarted);
    }

    #[tokio::test]
    async fn leftovers_after_stopping_keep_the_cli_warning() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, _root, credentials) = switch_fixture();
        credentials.replace(Some(&login_snapshot("default-A"))).unwrap();
        let stop_called = AtomicBool::new(false);

        let result = apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            true,
            || {
                stop_called.store(true, Ordering::SeqCst);
                true
            },
            || true,
            || Ok(false),
            || Ok(()),
            || false,
        )
        .await
        .unwrap();

        assert!(stop_called.load(Ordering::SeqCst));
        assert!(result.cli_running);
        assert!(!result.cli_stopped);
        // A leftover process must not roll back a completed switch.
        assert_eq!(credentials.read().unwrap(), Some(login_snapshot("B")));
        assert!(read_account(&db, "B").is_applied);
    }

    #[tokio::test]
    async fn an_already_current_account_does_not_stop_or_restart_processes() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, _root, credentials) = switch_fixture();
        credentials.replace(Some(&login_snapshot("B"))).unwrap();
        let stop_cli_called = AtomicBool::new(false);
        let stop_desktop_called = AtomicBool::new(false);
        let launch_called = AtomicBool::new(false);

        let result = apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            true,
            || {
                stop_cli_called.store(true, Ordering::SeqCst);
                true
            },
            || true,
            || {
                stop_desktop_called.store(true, Ordering::SeqCst);
                Ok(true)
            },
            || {
                launch_called.store(true, Ordering::SeqCst);
                Ok(())
            },
            || true,
        )
        .await
        .unwrap();

        // Repeatedly clicking the current account must never interrupt it,
        // even in `auto` mode.
        assert!(!stop_cli_called.load(Ordering::SeqCst));
        assert!(!stop_desktop_called.load(Ordering::SeqCst));
        assert!(!launch_called.load(Ordering::SeqCst));
        assert!(result.cli_running);
        assert!(!result.cli_stopped);
        assert!(result.desktop_running);
        assert!(!result.desktop_restarted);
    }

    #[tokio::test]
    async fn auto_restart_stops_processes_before_the_write_and_relaunches_the_desktop_after() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, _root, credentials) = switch_fixture();
        credentials.replace(Some(&login_snapshot("default-A"))).unwrap();
        credentials.writes.store(0, Ordering::SeqCst);
        let events = Mutex::new(Vec::new());
        let writes_when_stopped = AtomicUsize::new(usize::MAX);
        let writes_when_launched = AtomicUsize::new(usize::MAX);

        let result = apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            true,
            || {
                events.lock().unwrap().push("stop_cli");
                writes_when_stopped.store(
                    credentials.writes.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
                true
            },
            || false,
            || {
                events.lock().unwrap().push("stop_desktop");
                writes_when_stopped.store(
                    credentials.writes.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
                Ok(true)
            },
            || {
                events.lock().unwrap().push("launch_desktop");
                writes_when_launched.store(
                    credentials.writes.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
                Ok(())
            },
            || false,
        )
        .await
        .unwrap();

        assert_eq!(
            events.lock().unwrap().as_slice(),
            &["stop_cli", "stop_desktop", "launch_desktop"]
        );
        assert_eq!(
            writes_when_stopped.load(Ordering::SeqCst),
            0,
            "both stops must run before the credential store is written"
        );
        assert!(
            writes_when_launched.load(Ordering::SeqCst) > 0,
            "the desktop relaunch must run after the credential write"
        );
        assert_eq!(credentials.read().unwrap(), Some(login_snapshot("B")));
        assert!(read_account(&db, "B").is_applied);
        assert!(result.cli_stopped);
        assert!(!result.cli_running);
        assert!(result.desktop_restarted);
        // A relaunched desktop no longer holds the previous configuration.
        assert!(!result.desktop_running);
    }

    #[tokio::test]
    async fn a_failed_desktop_stop_does_not_block_the_switch() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, _root, credentials) = switch_fixture();
        credentials.replace(Some(&login_snapshot("default-A"))).unwrap();
        let launch_called = AtomicBool::new(false);

        let result = apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            true,
            || false,
            || false,
            || Err("desktop stop failed".to_string()),
            || {
                launch_called.store(true, Ordering::SeqCst);
                Ok(())
            },
            || true,
        )
        .await
        .unwrap();

        // A process that could not be stopped must not be relaunched; the
        // switch itself still succeeds.
        assert!(!launch_called.load(Ordering::SeqCst));
        assert!(!result.desktop_restarted);
        assert!(result.desktop_running);
        assert!(!result.cli_stopped);
        assert_eq!(credentials.read().unwrap(), Some(login_snapshot("B")));
        assert!(read_account(&db, "B").is_applied);
        assert!(!read_switch_incomplete(&db, ANTIGRAVITY_ACCOUNT_SCOPE).unwrap());
    }

    #[tokio::test]
    async fn a_failed_desktop_relaunch_keeps_the_switch_and_reports_the_closed_app() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, _root, credentials) = switch_fixture();
        credentials.replace(Some(&login_snapshot("default-A"))).unwrap();

        let result = apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            true,
            || false,
            || false,
            || Ok(true),
            || Err("launch failed".to_string()),
            || false,
        )
        .await
        .unwrap();

        assert!(!result.desktop_restarted);
        assert!(!result.desktop_running);
        assert_eq!(credentials.read().unwrap(), Some(login_snapshot("B")));
        assert!(read_account(&db, "B").is_applied);
        assert!(!read_switch_incomplete(&db, ANTIGRAVITY_ACCOUNT_SCOPE).unwrap());
    }

    #[test]
    fn restart_running_processes_covers_every_process_combination() {
        // Nothing running: no hook is called and everything stays quiet.
        let stop_called = std::cell::Cell::new(false);
        let restart_called = std::cell::Cell::new(false);
        let status = restart_running_processes_with_hooks(
            || false,
            || {
                stop_called.set(true);
                false
            },
            || false,
            || {
                restart_called.set(true);
                Ok(true)
            },
        )
        .unwrap();
        assert!(!stop_called.get());
        assert!(!restart_called.get());
        assert!(!status.cli_stopped);
        assert!(!status.desktop_restarted);
        assert!(!status.cli_running);
        assert!(!status.desktop_running);

        // Only the CLI: it is stopped and reported as such.
        let cli_running = std::cell::Cell::new(true);
        let status = restart_running_processes_with_hooks(
            || cli_running.get(),
            || {
                cli_running.set(false);
                true
            },
            || false,
            || Ok(true),
        )
        .unwrap();
        assert!(status.cli_stopped);
        assert!(!status.desktop_restarted);
        assert!(!status.cli_running);
        assert!(!status.desktop_running);

        // Only the desktop: restarted, so it is reported as no longer holding
        // the previous configuration even if the probe still says otherwise.
        let status = restart_running_processes_with_hooks(|| false, || false, || true, || Ok(true))
            .unwrap();
        assert!(!status.cli_stopped);
        assert!(status.desktop_restarted);
        assert!(!status.cli_running);
        assert!(!status.desktop_running);

        // Both: the CLI is stopped first, then the desktop is restarted.
        let cli_running = std::cell::Cell::new(true);
        let order = Mutex::new(Vec::new());
        let status = restart_running_processes_with_hooks(
            || cli_running.get(),
            || {
                order.lock().unwrap().push("stop_cli");
                cli_running.set(false);
                true
            },
            || true,
            || {
                order.lock().unwrap().push("restart_desktop");
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(
            order.lock().unwrap().as_slice(),
            &["stop_cli", "restart_desktop"]
        );
        assert!(status.cli_stopped);
        assert!(!status.cli_running);
        assert!(status.desktop_restarted);
        assert!(!status.desktop_running);
    }

    #[test]
    fn a_desktop_restart_failure_is_reported_to_the_caller() {
        let cli_running = std::cell::Cell::new(true);
        let stop_called = std::cell::Cell::new(false);
        let error = restart_running_processes_with_hooks(
            || cli_running.get(),
            || {
                stop_called.set(true);
                cli_running.set(false);
                true
            },
            || true,
            || Err("restart failed".to_string()),
        )
        .unwrap_err();

        assert_eq!(error, "restart failed");
        assert!(stop_called.get(), "the CLI stop runs before the desktop restart");
    }

    #[tokio::test]
    async fn switching_updates_the_current_managed_account_when_agy_rotated_it() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, _root, credentials) = switch_fixture();
        let mut managed = stored_account(true);
        managed.auth_snapshot = Some(login_snapshot("A"));
        managed.email = Some("alice@example.com".to_string());
        persist_imported_account(&db, ANTIGRAVITY_ACCOUNT_SCOPE, "A", &managed).unwrap();
        // agy refreshed the access token in the keychain; the refresh token is
        // unchanged, so identity matching still finds account A.
        let rotated = json!({
            "auth_method": "consumer",
            "token": {
                "access_token": "A-access-rotated",
                "refresh_token": "A-refresh",
                "id_token": "A-id",
                "expiry": "2099-01-02T00:00:00Z"
            }
        })
        .to_string();
        credentials.replace(Some(&rotated)).unwrap();

        apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            false,
            || false,
            || false,
            || Ok(false),
            || Ok(()),
            || false,
        )
        .await
        .unwrap();
        assert_eq!(
            read_account(&db, "A").auth_snapshot.as_deref(),
            Some(rotated.as_str())
        );
        assert!(!read_account(&db, "A").is_applied);
        assert!(read_account(&db, "B").is_applied);
    }

    #[tokio::test]
    async fn switch_verification_failure_keeps_the_incomplete_flag() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, _root, credentials) = switch_fixture();
        let original = login_snapshot("default-A");
        credentials.replace(Some(&original)).unwrap();
        credentials.ignore_writes.store(true, Ordering::SeqCst);

        let error = apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            false,
            || false,
            || false,
            || Ok(false),
            || Ok(()),
            || false,
        )
        .await
        .unwrap_err();
        assert!(error.contains("could not be verified"));
        assert_eq!(credentials.read().unwrap(), Some(original));
        assert!(!read_account(&db, "B").is_applied);
        assert!(read_switch_incomplete(&db, ANTIGRAVITY_ACCOUNT_SCOPE).unwrap());
    }

    #[tokio::test]
    async fn failed_finalize_is_retried_even_when_the_keychain_already_matches() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, root, credentials) = switch_fixture();
        credentials.replace(Some(&login_snapshot("default-A"))).unwrap();
        // A directory at the settings-file path makes the real settings write fail.
        std::fs::remove_file(root.join(SETTINGS_FILE_NAME)).unwrap();
        std::fs::create_dir(root.join(SETTINGS_FILE_NAME)).unwrap();

        assert!(apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            false,
            || false,
            || false,
            || Ok(false),
            || Ok(()),
            || false,
        )
        .await
        .is_err());
        assert_eq!(credentials.read().unwrap(), Some(login_snapshot("B")));
        assert!(!read_account(&db, "B").is_applied);
        assert!(read_switch_incomplete(&db, ANTIGRAVITY_ACCOUNT_SCOPE).unwrap());

        // Repair the settings file and retry: the keychain already holds B, but
        // the incomplete flag forces the finalize steps to run again.
        std::fs::remove_dir(root.join(SETTINGS_FILE_NAME)).unwrap();
        install_test_settings(
            &root,
            r#"{"security":{"auth":{"selectedType":"oauth-personal"}}}"#,
        );
        apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            false,
            || false,
            || false,
            || Ok(false),
            || Ok(()),
            || false,
        )
        .await
        .unwrap();
        assert!(read_account(&db, "B").is_applied);
        assert!(!read_switch_incomplete(&db, ANTIGRAVITY_ACCOUNT_SCOPE).unwrap());
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join(SETTINGS_FILE_NAME)).unwrap())
                .unwrap();
        assert_eq!(
            settings.pointer("/security/auth/selectedType"),
            Some(&json!("oauth-personal"))
        );
    }

    #[tokio::test]
    async fn a_corrupted_stash_aborts_the_switch_before_touching_the_store() {
        let _env = crate::coding::test_env::lock();
        let (db, temp, _root, credentials) = switch_fixture();
        let original = login_snapshot("default-A");
        credentials.replace(Some(&original)).unwrap();
        let stash_path = stash::stash_path(&app_data(temp.path()));
        std::fs::create_dir_all(stash_path.parent().unwrap()).unwrap();
        std::fs::write(&stash_path, b"{not json").unwrap();

        let error = apply_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            "B",
            &credentials,
            false,
            || false,
            || false,
            || Ok(false),
            || Ok(()),
            || false,
        )
        .await
        .unwrap_err();
        assert!(error.contains("cannot be parsed"));
        assert_eq!(credentials.read().unwrap(), Some(original));
        assert!(!read_account(&db, "B").is_applied);
        assert!(!read_switch_incomplete(&db, ANTIGRAVITY_ACCOUNT_SCOPE).unwrap());
    }

    #[test]
    fn list_refreshes_managed_snapshots_and_only_shows_valid_unmanaged_logins() {
        let _env = crate::coding::test_env::lock();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let temp = tempfile::tempdir().unwrap();
        set_test_roots(temp.path());
        let credentials = MemoryCredentials::default();

        let mut managed = stored_account(true);
        managed.email = Some("alice@example.com".to_string());
        managed.auth_snapshot = Some(login_snapshot("A"));
        persist_imported_account(&db, ANTIGRAVITY_ACCOUNT_SCOPE, "A", &managed).unwrap();
        // Internal rows must never leak into the list.
        db.with_conn(|conn| {
            db_put(
                conn,
                account_table(ANTIGRAVITY_ACCOUNT_SCOPE),
                META_ACCOUNT_ID,
                &json!({"switch_incomplete": true}),
            )?;
            db_put(
                conn,
                account_table(ANTIGRAVITY_ACCOUNT_SCOPE),
                LOCAL_OFFICIAL_ACCOUNT_ID,
                &json!({"kind": "local", "auth_snapshot": ""}),
            )
        })
        .unwrap();

        let rotated = json!({
            "auth_method": "consumer",
            "token": {"access_token": "A-access-rotated", "refresh_token": "A-refresh",
                      "id_token": "A-id", "expiry": "2099-01-02T00:00:00Z"}
        })
        .to_string();
        credentials.replace(Some(&rotated)).unwrap();
        let accounts =
            list_official_accounts_with_store(&db, ANTIGRAVITY_ACCOUNT_SCOPE, &credentials)
                .unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].id, "A");
        assert_eq!(
            read_account(&db, "A").auth_snapshot.as_deref(),
            Some(rotated.as_str())
        );

        // An unmanaged login appears as the virtual local row. `agy` stores the
        // id_token at the top level and the tokens under `/token`.
        credentials
            .replace(Some(&json!({
                "id_token": jwt_with_email("bob@example.com"),
                "token": {
                    "access_token": "local-access-123456",
                    "refresh_token": "local-refresh-123456",
                    "expiry": "2099-01-01T00:00:00Z"
                }
            })
            .to_string()))
            .unwrap();
        let accounts =
            list_official_accounts_with_store(&db, ANTIGRAVITY_ACCOUNT_SCOPE, &credentials)
                .unwrap();
        assert_eq!(accounts.len(), 2);
        let local = accounts
            .iter()
            .find(|account| account.is_virtual)
            .unwrap();
        assert_eq!(local.id, LOCAL_OFFICIAL_ACCOUNT_ID);
        assert_eq!(local.email.as_deref(), Some("bob@example.com"));
        // The unmanaged live login is the applied one; the saved account is not.
        assert!(local.is_applied);
        let saved = accounts.iter().find(|account| account.id == "A").unwrap();
        assert!(!saved.is_applied);
        assert!(!read_account(&db, "A").is_applied);

        // `agy /logout` metadata is not a login; no virtual row, and no saved
        // account remains applied.
        credentials
            .replace(Some(&json!({"writer_id": "1.5.2", "auth_method": "consumer"}).to_string()))
            .unwrap();
        let accounts =
            list_official_accounts_with_store(&db, ANTIGRAVITY_ACCOUNT_SCOPE, &credentials)
                .unwrap();
        assert_eq!(accounts.len(), 1);
        assert!(!accounts[0].is_virtual);
        assert!(!accounts[0].is_applied);
    }

    #[test]
    fn list_follows_a_keychain_that_drifted_to_another_saved_account() {
        let _env = crate::coding::test_env::lock();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let temp = tempfile::tempdir().unwrap();
        set_test_roots(temp.path());
        let credentials = MemoryCredentials::default();

        let mut a = stored_account(true);
        a.auth_snapshot = Some(login_snapshot("A"));
        persist_imported_account(&db, ANTIGRAVITY_ACCOUNT_SCOPE, "A", &a).unwrap();
        let mut b = stored_account(false);
        b.auth_snapshot = Some(login_snapshot("B"));
        persist_imported_account(&db, ANTIGRAVITY_ACCOUNT_SCOPE, "B", &b).unwrap();

        // An old `agy acp` process renewed its token and wrote account B back
        // over the just-switched account A.
        credentials.replace(Some(&login_snapshot("B"))).unwrap();

        let accounts =
            list_official_accounts_with_store(&db, ANTIGRAVITY_ACCOUNT_SCOPE, &credentials)
                .unwrap();
        let applied: Vec<&str> = accounts
            .iter()
            .filter(|account| account.is_applied)
            .map(|account| account.id.as_str())
            .collect();
        assert_eq!(applied, vec!["B"]);
        // The live truth is synced back to SQLite, not just returned.
        assert!(!read_account(&db, "A").is_applied);
        assert!(read_account(&db, "B").is_applied);
    }

    #[test]
    fn list_keeps_the_persisted_applied_flag_when_the_store_is_unreadable() {
        let _env = crate::coding::test_env::lock();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let temp = tempfile::tempdir().unwrap();
        set_test_roots(temp.path());
        let credentials = MemoryCredentials::default();

        let mut a = stored_account(true);
        a.auth_snapshot = Some(login_snapshot("A"));
        persist_imported_account(&db, ANTIGRAVITY_ACCOUNT_SCOPE, "A", &a).unwrap();
        // A locked Secret Service / Keychain cannot be read at all.
        credentials.fail_read.store(true, Ordering::SeqCst);

        let accounts =
            list_official_accounts_with_store(&db, ANTIGRAVITY_ACCOUNT_SCOPE, &credentials)
                .unwrap();
        assert_eq!(accounts.len(), 1);
        assert!(accounts[0].is_applied);
        assert!(read_account(&db, "A").is_applied);
    }

    #[tokio::test]
    async fn save_local_imports_the_live_login_without_any_network_request() {
        let _env = crate::coding::test_env::lock();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let temp = tempfile::tempdir().unwrap();
        set_test_roots(temp.path());
        let credentials = MemoryCredentials::default();
        // agy 1.5 stores only `id_token_email` for the identity, with the
        // tokens under `/token`.
        credentials
            .replace(Some(&json!({
                "auth_method": "consumer",
                "id_token_email": "alice@example.com",
                "token": {
                    "access_token": "alice-access",
                    "refresh_token": "alice-refresh",
                    "expiry": "2099-01-01T00:00:00Z"
                }
            })
            .to_string()))
            .unwrap();

        let account = save_local_official_account_with_store(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            &app_data(temp.path()),
            &credentials,
        )
        .await
        .unwrap();
        assert_eq!(account.email.as_deref(), Some("alice@example.com"));
        assert!(account.is_applied);
        assert_eq!(account.id, "email:alice@example.com");
        assert!(read_account(&db, &account.id).is_applied);
    }

    async fn save_local_official_account_with_store(
        db: &SqliteDbState,
        scope: &str,
        app_data_dir: &Path,
        credentials: &MemoryCredentials,
    ) -> Result<AntigravityOfficialAccount, String> {
        // Test-only twin of the public command that injects the credential store.
        match read_live_credential_with(credentials, true)? {
            LiveCredential::Known { raw, credential } => {
                let id = upsert_live_login(db, scope, &raw, &credential)?;
                forget_stashed_login(app_data_dir, &credential, &id);
                credential_store::sync_existing_fallback_files(Some(&raw))?;
                credential_store::clear_desktop_user_scope()?;
                ensure_official_settings_file()?;
                read_account_by_id(db, scope, &id)
            }
            LiveCredential::None => {
                Err("No Antigravity CLI login found in the OS credential store".to_string())
            }
            LiveCredential::LoggedOut => Err("signed out".to_string()),
            LiveCredential::Unrecognized(_) => Err("unrecognized".to_string()),
        }
    }

    #[test]
    fn note_and_plan_updates_trim_and_clear_values_but_never_touch_internal_rows() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        persist_imported_account(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            "account",
            &stored_account(true),
        )
        .unwrap();
        let account = update_official_account_meta(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            "account",
            Some("  personal account  ".to_string()),
            Some("  PRO ".to_string()),
        )
        .unwrap();
        assert_eq!(account.note.as_deref(), Some("personal account"));
        assert_eq!(account.plan_type.as_deref(), Some("PRO"));

        let account = update_official_account_meta(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            "account",
            Some("   ".to_string()),
            Some(String::new()),
        )
        .unwrap();
        assert!(account.note.is_none());
        assert!(account.plan_type.is_none());

        // UI `null` clears as well (the command always sends both fields).
        let account = update_official_account_meta(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            "account",
            None,
            None,
        )
        .unwrap();
        assert!(account.note.is_none());
        assert!(account.plan_type.is_none());

        assert!(update_official_account_meta(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            LOCAL_OFFICIAL_ACCOUNT_ID,
            Some("x".to_string()),
            None,
        )
        .is_err());
    }

    #[test]
    fn deleting_protects_applied_and_internal_accounts() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        persist_imported_account(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            "applied",
            &stored_account(true),
        )
        .unwrap();
        persist_imported_account(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            "inactive",
            &stored_account(false),
        )
        .unwrap();
        assert!(delete_official_account(&db, ANTIGRAVITY_ACCOUNT_SCOPE, "applied").is_err());
        assert!(
            delete_official_account(&db, ANTIGRAVITY_ACCOUNT_SCOPE, LOCAL_OFFICIAL_ACCOUNT_ID)
                .is_err()
        );
        delete_official_account(&db, ANTIGRAVITY_ACCOUNT_SCOPE, "inactive").unwrap();
        assert!(read_stored_account(&db, ANTIGRAVITY_ACCOUNT_SCOPE, "inactive")
            .unwrap()
            .is_none());
    }

    #[test]
    fn persist_quota_result_preserves_notes_and_previous_values_on_failure() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        persist_imported_account(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            "account",
            &stored_account(false),
        )
        .unwrap();
        assert!(persist_quota_result(
            &db,
            ANTIGRAVITY_ACCOUNT_SCOPE,
            "account",
            Err("HTTP 403".to_string())
        )
        .is_err());
        let account = read_account(&db, "account");
        assert_eq!(account.note.as_deref(), Some("keep note"));
        assert_eq!(account.limit_weekly_text.as_deref(), Some("50% remaining"));
        assert_eq!(
            account.last_limits_fetched_at.as_deref(),
            Some("previous-quota-time")
        );
        assert_eq!(account.last_error.as_deref(), Some("HTTP 403"));

        let quota = cli_quota::QuotaFetchResult {
            buckets: vec![AntigravityQuotaBucket {
                id: "gemini-5h".to_string(),
                label: "Gemini".to_string(),
                family: "gemini".to_string(),
                window: "5h".to_string(),
                remaining_percent: 85,
                reset_at: Some("2026-11-23T15:00:00Z".to_string()),
            }],
            limit_5h_text: Some("Gemini 85%".to_string()),
            limit_5h_reset_at: Some(1_800_000_000),
            limit_weekly_text: None,
            limit_weekly_reset_at: None,
            limit_short_label: Some("5h: Gemini 85%".to_string()),
            last_limits_fetched_at: "2026-11-23T10:00:00Z".to_string(),
            renewed_snapshot: Some(login_snapshot("renewed")),
            discovered_email: Some("discovered@example.com".to_string()),
        };
        persist_quota_result(&db, ANTIGRAVITY_ACCOUNT_SCOPE, "account", Ok(quota)).unwrap();
        let account = read_account(&db, "account");
        assert!(account.last_error.is_none());
        assert_eq!(account.limit_5h_text.as_deref(), Some("Gemini 85%"));
        assert_eq!(account.note.as_deref(), Some("keep note"));
        assert_eq!(
            account.quota_buckets.as_ref().map(Vec::len),
            Some(1)
        );
        assert_eq!(
            account.auth_snapshot.as_deref(),
            Some(login_snapshot("renewed").as_str())
        );
    }

    #[test]
    fn settings_cleanup_preserves_unknown_fields_and_removes_model_provider() {
        let _env = crate::coding::test_env::lock();
        let temp = tempfile::tempdir().unwrap();
        set_test_roots(temp.path());
        let root = temp.path().join("antigravity-cli");
        install_test_settings(
            &root,
            r#"{"unknown":1,"modelProvider":"gemini","security":{"auth":{"selectedType":"custom"},"other":2}}"#,
        );
        std::env::set_var(ANTIGRAVITY_CLI_HOME_ENV_KEY, &root);
        ensure_official_settings_file().unwrap();
        let parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join(SETTINGS_FILE_NAME)).unwrap())
                .unwrap();
        assert_eq!(parsed["unknown"], 1);
        assert_eq!(parsed["security"]["other"], 2);
        assert_eq!(
            parsed.pointer("/security/auth/selectedType"),
            Some(&json!("oauth-personal"))
        );
        assert!(parsed.get("modelProvider").is_none());
    }

    #[test]
    fn matching_order_prefers_sub_then_refresh_then_email_then_access() {
        let mut by_sub = stored_account(false);
        by_sub.account_id = Some("sub-1".to_string());
        let mut by_refresh = stored_account(false);
        by_refresh.auth_snapshot = Some(
            json!({"token": {"refresh_token": "refresh-2"}}).to_string(),
        );
        let mut by_email = stored_account(false);
        by_email.email = Some("Email@Example.com".to_string());
        let mut by_access = stored_account(false);
        by_access.auth_snapshot = Some(
            json!({"token": {"access_token": "access-4"}}).to_string(),
        );
        let accounts = vec![
            ("sub".to_string(), by_sub),
            ("refresh".to_string(), by_refresh),
            ("email".to_string(), by_email),
            ("access".to_string(), by_access),
        ];

        let sub_token = {
            use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
            let payload = URL_SAFE_NO_PAD.encode(json!({"sub": "sub-1"}).to_string());
            format!("e30.{payload}.sig")
        };
        let with_both = json!({
            "id_token": sub_token,
            "token": {"refresh_token": "refresh-2", "access_token": "access-4"}
        });
        assert_eq!(
            find_matching_in(&accounts, &with_both).as_deref(),
            Some("sub")
        );
        assert_eq!(
            find_matching_in(&accounts, &json!({"token": {"refresh_token": "refresh-2"}}))
                .as_deref(),
            Some("refresh")
        );
        assert_eq!(
            find_matching_in(&accounts, &json!({"email": "email@example.com"})).as_deref(),
            Some("email")
        );
        assert_eq!(
            find_matching_in(&accounts, &json!({"token": {"access_token": "access-4"}}))
                .as_deref(),
            Some("access")
        );
    }
}
