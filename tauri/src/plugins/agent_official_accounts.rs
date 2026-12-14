//! Generic managed official accounts for plugin CLI agents.
//!
//! Two drivers share one DTO and one set of commands:
//!
//! - **Declarative file snapshots** (`officialAccounts.storage.kind == "file"`):
//!   the live credential file's raw bytes are copied verbatim into per-account
//!   snapshots stored in `cli_config`, and switching writes the snapshot back
//!   byte-for-byte. Display metadata may come from the plugin's optional
//!   `inspectAccount({ raw })`, but display parsing never drives the byte
//!   transfer.
//! - **Antigravity bridge** (`officialAccounts.tool == "antigravity"`): the
//!   plugin host owns the `agy` credential-store driver in
//!   [`crate::plugins::antigravity_accounts`] and converts its records to the
//!   generic DTO. Antigravity App and CLI share one scope. Tokens only ever
//!   leave the backend through the clipboard command.
//!
//! All commands are registered in `plugins::invoke_handler`, never in
//! `lib.rs` (Windows 1 MiB main-thread stack).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use crate::host::Emitter;

use crate::coding::db_new_id;
use crate::coding::local_bridge::LOCAL_CONFIG_ID;
use crate::coding::proxy_gateway::ProxyGatewayState;
use crate::coding::proxy_gateway::cli_proxy::agent as agent_proxy;
use crate::db::helpers::{
    db_delete, db_get, db_list, db_patch_where_bool, db_put, db_transaction,
    db_update_applied_status,
};
use crate::db::schema::{
    Cli, CliConfigKind, DbTable, JsonFieldPath, OrderDirection, OrderField, OrderSpec, ScopedTable,
    TableScope,
};
use crate::db::SqliteDbState;
use crate::plugins::agent_commands::{find_agent, gateway_paths};
use crate::plugins::agent_rt::sandbox;
use crate::plugins::agent_rt::{self, AgentManifest, store};
use crate::plugins::PluginManagerState;

/// One quota window as reported by the official `agy usage` output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentOfficialQuotaBucketDto {
    pub id: String,
    pub label: String,
    pub family: String,
    pub window: String,
    pub remaining_percent: i32,
    pub reset_at: Option<String>,
}

impl AgentOfficialQuotaBucketDto {
    fn from_antigravity(
        bucket: crate::plugins::antigravity_accounts::AntigravityQuotaBucket,
    ) -> Self {
        Self {
            id: bucket.id,
            label: bucket.label,
            family: bucket.family,
            window: bucket.window,
            remaining_percent: bucket.remaining_percent,
            reset_at: bucket.reset_at,
        }
    }
}

/// Frontend account row, independent of any one CLI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentOfficialAccountDto {
    pub id: String,
    pub name: String,
    pub email: Option<String>,
    pub project_id: Option<String>,
    pub plan_type: Option<String>,
    pub note: Option<String>,
    pub is_applied: bool,
    pub is_virtual: bool,
    pub can_refresh: bool,
    pub can_login: bool,
    pub limit_5h_text: Option<String>,
    pub limit_5h_reset_at: Option<String>,
    pub limit_weekly_text: Option<String>,
    pub limit_weekly_reset_at: Option<String>,
    pub limit_short_label: Option<String>,
    pub quota_buckets: Option<Vec<AgentOfficialQuotaBucketDto>>,
    pub last_limits_fetched_at: Option<String>,
    pub last_error: Option<String>,
    pub access_token_preview: Option<String>,
    pub refresh_token_preview: Option<String>,
    pub token_expires_at: Option<String>,
    pub updated_at: Option<String>,
}

/// Result of switching the live credential to an account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentOfficialApplyResultDto {
    pub desktop_running: bool,
    /// A running `agy` / `agy acp` process keeps the old account and can write
    /// it back into the credential store when its token renews.
    pub cli_running: bool,
    /// The Antigravity restart mode was `auto` and removed every running `agy`
    /// process before the credential write.
    pub cli_stopped: bool,
    /// The Antigravity restart mode was `auto`, the desktop app was stopped
    /// before the write and successfully relaunched afterwards.
    pub desktop_restarted: bool,
}

/// Reply to a sign-in start request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentOfficialLoginStartDto {
    pub flow_id: String,
    pub surface: String,
    pub auth_url: Option<String>,
    pub expires_in: u64,
    pub already_signed_in: bool,
}

impl AgentOfficialAccountDto {
    fn from_record(id: String, record: &OfficialAccountSnapshotRecord) -> Self {
        Self {
            id,
            name: record.name.clone(),
            email: record.email.clone(),
            project_id: None,
            plan_type: record.plan_type.clone(),
            note: None,
            is_applied: record.is_applied,
            is_virtual: false,
            can_refresh: true,
            can_login: false,
            limit_5h_text: None,
            limit_5h_reset_at: None,
            limit_weekly_text: None,
            limit_weekly_reset_at: None,
            limit_short_label: None,
            quota_buckets: None,
            last_limits_fetched_at: None,
            last_error: None,
            access_token_preview: None,
            refresh_token_preview: None,
            token_expires_at: None,
            updated_at: record.updated_at.clone(),
        }
    }
}

fn from_antigravity_account(
    account: crate::plugins::antigravity_accounts::AntigravityOfficialAccount,
) -> AgentOfficialAccountDto {
    AgentOfficialAccountDto {
        id: account.id,
        name: account.name,
        email: account.email,
        project_id: account.project_id,
        plan_type: account.plan_type,
        note: account.note,
        is_applied: account.is_applied,
        is_virtual: account.is_virtual,
        can_refresh: true,
        can_login: true,
        limit_5h_text: account.limit_5h_text,
        limit_5h_reset_at: account.limit_5h_reset_at.map(|value| value.to_string()),
        limit_weekly_text: account.limit_weekly_text,
        limit_weekly_reset_at: account.limit_weekly_reset_at.map(|value| value.to_string()),
        limit_short_label: account.limit_short_label,
        quota_buckets: account.quota_buckets.map(|buckets| {
            buckets
                .into_iter()
                .map(AgentOfficialQuotaBucketDto::from_antigravity)
                .collect()
        }),
        last_limits_fetched_at: account.last_limits_fetched_at,
        last_error: account.last_error,
        access_token_preview: account.access_token_preview,
        refresh_token_preview: account.refresh_token_preview,
        token_expires_at: account.token_expires_at.map(|value| value.to_string()),
        updated_at: Some(account.updated_at),
    }
}

/// Persisted snapshot row. Keys stay snake_case to match the native records in
/// the same table; the frontend only sees the DTO.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct OfficialAccountSnapshotRecord {
    name: String,
    email: Option<String>,
    plan_type: Option<String>,
    /// Dedupe key supplied by `inspectAccount` (never derived from bytes).
    subject: Option<String>,
    /// Raw credential file bytes, base64 encoded so the round trip is exact.
    content_base64: String,
    is_applied: bool,
    sort_index: Option<i64>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

impl OfficialAccountSnapshotRecord {
    fn from_value(value: Value) -> Result<(String, Self), String> {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let record = serde_json::from_value(value)
            .map_err(|error| format!("Invalid official-account snapshot: {error}"))?;
        Ok((id, record))
    }

    fn to_value(&self) -> Value {
        json!({
            "name": self.name,
            "email": self.email,
            "plan_type": self.plan_type,
            "subject": self.subject,
            "content_base64": self.content_base64,
            "is_applied": self.is_applied,
            "sort_index": self.sort_index,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        })
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AgentOfficialAccountInspect {
    name: Option<String>,
    email: Option<String>,
    plan_type: Option<String>,
    subject: Option<String>,
}

fn trim_optional(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

impl AgentOfficialAccountInspect {
    fn normalized(mut self) -> Self {
        self.name = trim_optional(self.name);
        self.email = trim_optional(self.email);
        self.plan_type = trim_optional(self.plan_type);
        self.subject = trim_optional(self.subject);
        self
    }
}

enum OfficialAccountDriver {
    File(PathBuf),
    Antigravity,
}

/// Resolve the managed-account driver. The declared `mode` is authoritative:
/// `none` rejects every managed operation, and `detect` is read-only, so a
/// package cannot drift into writes by declaring storage without `managed`.
fn resolve_driver(
    agent: &AgentManifest,
    allow_write: bool,
) -> Result<OfficialAccountDriver, String> {
    let capability = &agent.capabilities.official_accounts;
    match capability.mode.as_str() {
        "managed" => {}
        "detect" if allow_write => {
            return Err(format!(
                "Agent CLI '{}' only detects official accounts; managed write operations are disabled",
                agent.id
            ))
        }
        "detect" => {}
        _ => {
            return Err(format!(
                "Agent CLI '{}' does not declare managed official accounts",
                agent.id
            ))
        }
    }
    if let Some(storage) = capability.storage.as_ref() {
        return match storage.kind.as_str() {
            "file" => Ok(OfficialAccountDriver::File(credential_file_path(
                agent, storage,
            )?)),
            "keyring" => Err(format!(
                "Agent CLI '{}' declares keyring official-account storage, which is not supported yet",
                agent.id
            )),
            other => Err(format!(
                "Agent CLI '{}' declares unsupported official-account storage kind '{}'",
                agent.id, other
            )),
        };
    }
    if capability.tool.as_deref() == Some("antigravity") {
        return Ok(OfficialAccountDriver::Antigravity);
    }
    Err(format!(
        "Agent CLI '{}' does not declare managed official accounts",
        agent.id
    ))
}

fn credential_file_path(
    agent: &AgentManifest,
    storage: &agent_rt::AgentOfficialAccountStorage,
) -> Result<PathBuf, String> {
    let raw = storage
        .file
        .as_deref()
        .ok_or_else(|| "officialAccounts.storage.file is required for file storage".to_string())?;
    let path = agent_rt::expand_read_only_path(raw, &agent.home)?;
    agent_rt::validate_writable_path(&path, &agent.home)?;
    Ok(path)
}

fn snapshot_table(scope: &str) -> ScopedTable {
    ScopedTable::new(
        DbTable::CliConfig(Cli::Claude, CliConfigKind::Settings).name(),
        TableScope::dynamic_cli_kind(format!("official_account:{scope}"), "snapshot"),
    )
}

fn snapshot_order() -> Result<OrderSpec, String> {
    Ok(OrderSpec::new(vec![
        OrderField::json_integer("sort_index", OrderDirection::Asc)?,
        OrderField::json_text("created_at", OrderDirection::Asc)?,
    ]))
}

fn list_snapshot_records(
    db: &SqliteDbState,
    agent: &AgentManifest,
) -> Result<Vec<(String, OfficialAccountSnapshotRecord)>, String> {
    let table = snapshot_table(agent.official_account_scope());
    let order = snapshot_order()?;
    let values = db.with_conn(|conn| db_list(conn, table, Some(&order)))?;
    values
        .into_iter()
        .map(OfficialAccountSnapshotRecord::from_value)
        .collect()
}

fn get_snapshot_record(
    db: &SqliteDbState,
    agent: &AgentManifest,
    account_id: &str,
) -> Result<Option<OfficialAccountSnapshotRecord>, String> {
    let value = db.with_conn(|conn| {
        db_get(
            conn,
            snapshot_table(agent.official_account_scope()),
            account_id,
        )
    })?;
    value
        .map(|value| OfficialAccountSnapshotRecord::from_value(value).map(|(_, record)| record))
        .transpose()
}

fn decode_snapshot(record: &OfficialAccountSnapshotRecord) -> Result<Vec<u8>, String> {
    base64::engine::general_purpose::STANDARD
        .decode(record.content_base64.as_bytes())
        .map_err(|error| format!("Stored official-account snapshot is not valid base64: {error}"))
}

fn encode_snapshot(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn inspect_credential(agent: &AgentManifest, bytes: &[u8]) -> Option<AgentOfficialAccountInspect> {
    let raw = std::str::from_utf8(bytes).ok()?;
    match sandbox::call_inspect_account(&agent.entry, &json!({ "raw": raw })) {
        Ok(Some(value)) => serde_json::from_value::<AgentOfficialAccountInspect>(value)
            .ok()
            .map(AgentOfficialAccountInspect::normalized),
        Ok(None) => None,
        Err(_) => {
            // Display metadata is enrichment only; never block a byte-exact
            // save because the plugin's inspector is broken. Do not log the
            // JS exception text: it can echo credential material.
            log::warn!(
                "agent CLI '{}' inspectAccount failed; ignoring display metadata",
                agent.id
            );
            None
        }
    }
}

fn virtual_local_account(
    inspect: Option<&AgentOfficialAccountInspect>,
    is_applied: bool,
    updated_at: Option<String>,
) -> AgentOfficialAccountDto {
    AgentOfficialAccountDto {
        id: LOCAL_CONFIG_ID.to_string(),
        name: inspect
            .and_then(|inspect| inspect.name.clone().or_else(|| inspect.email.clone()))
            .unwrap_or_default(),
        email: inspect.and_then(|inspect| inspect.email.clone()),
        project_id: None,
        plan_type: inspect.and_then(|inspect| inspect.plan_type.clone()),
        note: None,
        is_applied,
        is_virtual: true,
        can_refresh: true,
        // File snapshots have no OAuth flow; the row is adopted through the
        // save-local action instead.
        can_login: false,
        limit_5h_text: None,
        limit_5h_reset_at: None,
        limit_weekly_text: None,
        limit_weekly_reset_at: None,
        limit_short_label: None,
        quota_buckets: None,
        last_limits_fetched_at: None,
        last_error: None,
        access_token_preview: None,
        refresh_token_preview: None,
        token_expires_at: None,
        updated_at,
    }
}

fn list_file_accounts(
    agent: &AgentManifest,
    db: &SqliteDbState,
) -> Result<Vec<AgentOfficialAccountDto>, String> {
    let OfficialAccountDriver::File(credential_path) = resolve_driver(agent, false)? else {
        return Err("Agent CLI does not use file official-account storage".to_string());
    };
    let records = list_snapshot_records(db, agent)?;
    let mut accounts: Vec<AgentOfficialAccountDto> = records
        .iter()
        .map(|(id, record)| AgentOfficialAccountDto::from_record(id.clone(), record))
        .collect();

    match fs::read(&credential_path) {
        Ok(bytes) => {
            let live_is_saved = records.iter().any(|(_, record)| {
                decode_snapshot(record)
                    .map(|snapshot| snapshot == bytes)
                    .unwrap_or(false)
            });
            if !live_is_saved {
                let inspect = inspect_credential(agent, &bytes);
                let is_applied = !records.iter().any(|(_, record)| record.is_applied);
                accounts.push(virtual_local_account(inspect.as_ref(), is_applied, None));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Failed to read the official-account credential file '{}': {error}",
                credential_path.display()
            ))
        }
    }
    Ok(accounts)
}

fn find_matching_snapshot(
    records: &[(String, OfficialAccountSnapshotRecord)],
    inspect: Option<&AgentOfficialAccountInspect>,
    live_bytes: &[u8],
) -> Option<String> {
    if let Some(subject) = inspect.and_then(|inspect| inspect.subject.as_deref()) {
        if let Some((id, _)) = records
            .iter()
            .find(|(_, record)| record.subject.as_deref() == Some(subject))
        {
            return Some(id.clone());
        }
    }
    if let Some(email) = inspect.and_then(|inspect| inspect.email.as_deref()) {
        if let Some((id, _)) = records.iter().find(|(_, record)| {
            record
                .email
                .as_deref()
                .is_some_and(|saved| saved.eq_ignore_ascii_case(email))
        }) {
            return Some(id.clone());
        }
    }
    records
        .iter()
        .find(|(_, record)| {
            decode_snapshot(record)
                .map(|snapshot| snapshot == live_bytes)
                .unwrap_or(false)
        })
        .map(|(id, _)| id.clone())
}

fn save_file_local_account(
    agent: &AgentManifest,
    db: &SqliteDbState,
) -> Result<AgentOfficialAccountDto, String> {
    let OfficialAccountDriver::File(credential_path) = resolve_driver(agent, true)? else {
        return Err("Agent CLI does not use file official-account storage".to_string());
    };
    let live_bytes = fs::read(&credential_path).map_err(|error| {
        format!(
            "No local official-account credential found at '{}': {error}",
            credential_path.display()
        )
    })?;
    let inspect = inspect_credential(agent, &live_bytes);
    let records = list_snapshot_records(db, agent)?;
    let existing_id = find_matching_snapshot(&records, inspect.as_ref(), &live_bytes);
    let existing = existing_id.as_ref().and_then(|id| {
        records
            .iter()
            .find(|(record_id, _)| record_id == id)
            .map(|(_, record)| record)
    });
    let now = Local::now().to_rfc3339();
    let account_id = existing_id.unwrap_or_else(db_new_id);
    let created_at = existing
        .and_then(|record| record.created_at.clone())
        .or_else(|| Some(now.clone()));
    let sort_index = existing.and_then(|record| record.sort_index);

    let record = OfficialAccountSnapshotRecord {
        name: inspect
            .as_ref()
            .and_then(|inspect| inspect.name.clone().or_else(|| inspect.email.clone()))
            .unwrap_or_else(|| "Local account".to_string()),
        email: inspect.as_ref().and_then(|inspect| inspect.email.clone()),
        plan_type: inspect
            .as_ref()
            .and_then(|inspect| inspect.plan_type.clone()),
        subject: inspect.as_ref().and_then(|inspect| inspect.subject.clone()),
        content_base64: encode_snapshot(&live_bytes),
        is_applied: true,
        sort_index,
        created_at,
        updated_at: Some(now.clone()),
    };

    let table = snapshot_table(agent.official_account_scope());
    let applied_path = JsonFieldPath::new("is_applied")?;
    db.with_conn_mut(|conn| {
        db_transaction(conn, |tx| {
            db_patch_where_bool(
                tx,
                table.clone(),
                &applied_path,
                true,
                &[("is_applied", json!(false)), ("updated_at", json!(now))],
            )?;
            db_put(tx, table.clone(), &account_id, &record.to_value())
        })
    })?;

    Ok(AgentOfficialAccountDto::from_record(account_id, &record))
}

fn apply_file_account(
    agent: &AgentManifest,
    db: &SqliteDbState,
    account_id: &str,
) -> Result<(), String> {
    let OfficialAccountDriver::File(credential_path) = resolve_driver(agent, true)? else {
        return Err("Agent CLI does not use file official-account storage".to_string());
    };
    if account_id == LOCAL_CONFIG_ID {
        return Err(
            "The live local account is already applied; save it before switching accounts"
                .to_string(),
        );
    }
    let record = get_snapshot_record(db, agent, account_id)?
        .ok_or_else(|| format!("Official account not found: {account_id}"))?;
    let bytes = decode_snapshot(&record)?;
    write_credential_bytes(&credential_path, &bytes)?;

    let now = Local::now().to_rfc3339();
    db.with_conn_mut(|conn| {
        db_update_applied_status(
            conn,
            snapshot_table(agent.official_account_scope()),
            Some(account_id),
            &now,
        )
    })
}

fn write_credential_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| {
        format!(
            "Credential path '{}' has no parent directory",
            path.display()
        )
    })?;
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "Failed to create credential directory '{}': {error}",
                parent.display()
            )
        })?;
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|error| {
        format!(
            "Failed to create a temporary credential file in '{}': {error}",
            parent.display()
        )
    })?;
    temporary
        .write_all(bytes)
        .map_err(|error| format!("Failed to write the credential snapshot: {error}"))?;
    temporary
        .persist(path)
        .map_err(|error| format!("Failed to replace '{}': {}", path.display(), error.error))?;
    set_credential_permissions(path)
}

#[cfg(unix)]
fn set_credential_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("Failed to restrict credential permissions: {error}"))
}

#[cfg(not(unix))]
fn set_credential_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn delete_file_account(
    agent: &AgentManifest,
    db: &SqliteDbState,
    account_id: &str,
) -> Result<(), String> {
    let OfficialAccountDriver::File(_) = resolve_driver(agent, true)? else {
        return Err("Agent CLI does not use file official-account storage".to_string());
    };
    if account_id == LOCAL_CONFIG_ID {
        return Err("The live local official account cannot be deleted".to_string());
    }
    let record = get_snapshot_record(db, agent, account_id)?
        .ok_or_else(|| format!("Official account not found: {account_id}"))?;
    if record.is_applied {
        return Err("The applied official account cannot be deleted".to_string());
    }
    db.with_conn(|conn| {
        db_delete(
            conn,
            snapshot_table(agent.official_account_scope()),
            account_id,
        )
    })?;
    Ok(())
}

fn refresh_file_account(
    agent: &AgentManifest,
    db: &SqliteDbState,
    account_id: &str,
) -> Result<AgentOfficialAccountDto, String> {
    let OfficialAccountDriver::File(credential_path) = resolve_driver(agent, true)? else {
        return Err("Agent CLI does not use file official-account storage".to_string());
    };
    if account_id == LOCAL_CONFIG_ID {
        let bytes = fs::read(&credential_path).map_err(|error| {
            format!(
                "No local official-account credential found at '{}': {error}",
                credential_path.display()
            )
        })?;
        let inspect = inspect_credential(agent, &bytes);
        let is_applied = !list_snapshot_records(db, agent)?
            .iter()
            .any(|(_, record)| record.is_applied);
        return Ok(virtual_local_account(inspect.as_ref(), is_applied, None));
    }

    let mut record = get_snapshot_record(db, agent, account_id)?
        .ok_or_else(|| format!("Official account not found: {account_id}"))?;
    let bytes = decode_snapshot(&record)?;
    if let Some(inspect) = inspect_credential(agent, &bytes) {
        if let Some(name) = inspect.name.or_else(|| inspect.email.clone()) {
            record.name = name;
        }
        record.email = inspect.email.or(record.email);
        record.plan_type = inspect.plan_type.or(record.plan_type);
        record.subject = inspect.subject.or(record.subject);
    }
    let now = Local::now().to_rfc3339();
    record.updated_at = Some(now);
    db.with_conn(|conn| {
        db_put(
            conn,
            snapshot_table(agent.official_account_scope()),
            account_id,
            &record.to_value(),
        )
    })?;
    Ok(AgentOfficialAccountDto::from_record(
        account_id.to_string(),
        &record,
    ))
}

fn emit_config_changed(app: &crate::host::AppHandle) {
    let _ = app.emit("config-changed", "window");
}

/// Official accounts and the gateway are mutually exclusive for packages that
/// declare `conflictWithGateway`. Switching back to an official account must
/// undo the takeover and drop the applied provider; otherwise Antigravity keeps
/// reading the gateway configuration despite the new login.
fn clear_gateway_conflict_takeover(
    manager: &PluginManagerState,
    gateway_state: &ProxyGatewayState,
    agent: &AgentManifest,
) -> Result<(), String> {
    if !agent.capabilities.official_accounts.conflict_with_gateway {
        return Ok(());
    }
    // `restore_agent` is idempotent: without a manifest it reports
    // `not_taken_over` and leaves the files alone.
    agent_proxy::restore_agent(&gateway_paths(manager), agent)?;
    store::set_applied_agent_provider_in_scope(manager.db(), &agent.provider_scope(), None)?;
    let _ = gateway_state.clear_provider_cache();
    Ok(())
}

// ---- Commands ---------------------------------------------------------------

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_list(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<Vec<AgentOfficialAccountDto>, String> {
    let agent = find_agent(&manager, &agent_id)?;
    match resolve_driver(&agent, false)? {
        OfficialAccountDriver::File(_) => list_file_accounts(&agent, manager.db()),
        OfficialAccountDriver::Antigravity => {
            let accounts = crate::plugins::antigravity_accounts::list_official_accounts(
                manager.db(),
                &agent.official_account_scope(),
            )?;
            Ok(accounts.into_iter().map(from_antigravity_account).collect())
        }
    }
}

fn file_login_unsupported(agent: &AgentManifest, action: &str) -> String {
    format!(
        "Agent CLI '{}' signs in through its own client; sign in there and save the local account (unsupported: {action})",
        agent.id
    )
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_save_local(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<AgentOfficialAccountDto, String> {
    let agent = find_agent(&manager, &agent_id)?;
    let account = match resolve_driver(&agent, true)? {
        OfficialAccountDriver::File(_) => save_file_local_account(&agent, manager.db())?,
        OfficialAccountDriver::Antigravity => from_antigravity_account(
            crate::plugins::antigravity_accounts::save_local_official_account(
                manager.db(),
                &agent.official_account_scope(),
                manager.paths().app_data_dir(),
            )
            .await?,
        ),
    };
    emit_config_changed(&app);
    Ok(account)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_apply(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    gateway_state: crate::host::State<'_, ProxyGatewayState>,
    agent_id: String,
    account_id: String,
) -> Result<AgentOfficialApplyResultDto, String> {
    let agent = find_agent(&manager, &agent_id)?;
    let result = match resolve_driver(&agent, true)? {
        OfficialAccountDriver::File(_) => {
            apply_file_account(&agent, manager.db(), &account_id)?;
            AgentOfficialApplyResultDto {
                desktop_running: false,
                cli_running: false,
                cli_stopped: false,
                desktop_restarted: false,
            }
        }
        OfficialAccountDriver::Antigravity => {
            let result = crate::plugins::antigravity_accounts::apply_official_account(
                manager.db(),
                &agent.official_account_scope(),
                manager.paths().app_data_dir(),
                &account_id,
            )
            .await?;
            AgentOfficialApplyResultDto {
                desktop_running: result.desktop_running,
                cli_running: result.cli_running,
                cli_stopped: result.cli_stopped,
                desktop_restarted: result.desktop_restarted,
            }
        }
    };
    clear_gateway_conflict_takeover(&manager, &gateway_state, &agent)?;
    emit_config_changed(&app);
    Ok(result)
}

fn require_antigravity_driver(agent: &AgentManifest, allow_write: bool) -> Result<(), String> {
    match resolve_driver(agent, allow_write)? {
        OfficialAccountDriver::Antigravity => Ok(()),
        OfficialAccountDriver::File(_) => Err(format!(
            "Agent CLI '{}' does not use the Antigravity official-account driver",
            agent.id
        )),
    }
}

/// Live Antigravity process status for the plugin page's restart affordance.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_antigravity_process_status(
    agent_id: String,
    manager: crate::host::State<'_, PluginManagerState>,
) -> Result<crate::plugins::antigravity_accounts::AntigravityProcessStatus, String> {
    let agent = find_agent(&manager, &agent_id)?;
    require_antigravity_driver(&agent, false)?;
    // Both probes spawn `tasklist` / `pgrep`; keep the async runtime free.
    tokio::task::spawn_blocking(crate::plugins::antigravity_accounts::get_process_status)
        .await
        .map_err(|error| format!("Failed to query Antigravity process status: {error}"))
}

/// Stop the running `agy` / desktop processes and relaunch the desktop app so
/// they pick up the credential that was just written.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_antigravity_restart_processes(
    agent_id: String,
    manager: crate::host::State<'_, PluginManagerState>,
) -> Result<crate::plugins::antigravity_accounts::AntigravityProcessRestartResult, String> {
    let agent = find_agent(&manager, &agent_id)?;
    require_antigravity_driver(&agent, true)?;
    // The stop path polls for process exit (up to ~8s on Windows).
    tokio::task::spawn_blocking(crate::plugins::antigravity_accounts::restart_running_processes)
        .await
        .map_err(|error| format!("Failed to restart Antigravity processes: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_delete(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    account_id: String,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    match resolve_driver(&agent, true)? {
        OfficialAccountDriver::File(_) => {
            delete_file_account(&agent, manager.db(), &account_id)?;
        }
        OfficialAccountDriver::Antigravity => {
            crate::plugins::antigravity_accounts::delete_official_account(
                manager.db(),
                &agent.official_account_scope(),
                &account_id,
            )?;
        }
    }
    emit_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_refresh(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    account_id: String,
    force: Option<bool>,
) -> Result<AgentOfficialAccountDto, String> {
    let agent = find_agent(&manager, &agent_id)?;
    match resolve_driver(&agent, true)? {
        OfficialAccountDriver::File(_) => refresh_file_account(&agent, manager.db(), &account_id),
        OfficialAccountDriver::Antigravity => {
            Ok(from_antigravity_account(
                crate::plugins::antigravity_accounts::refresh_official_account_limits(
                    manager.db(),
                    &agent.official_account_scope(),
                    &account_id,
                    force.unwrap_or(false),
                )
                .await?,
            ))
        }
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_login_start(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<AgentOfficialLoginStartDto, String> {
    let agent = find_agent(&manager, &agent_id)?;
    match resolve_driver(&agent, true)? {
        OfficialAccountDriver::File(_) => Err(file_login_unsupported(&agent, "login_start")),
        OfficialAccountDriver::Antigravity => {
            let start = crate::plugins::antigravity_accounts::login_flow::start_login(
                manager.db(),
                &agent.official_account_scope(),
                manager.paths().app_data_dir(),
            )
            .await?;
            Ok(AgentOfficialLoginStartDto {
                flow_id: start.flow_id,
                surface: start.surface.to_string(),
                auth_url: start.auth_url,
                expires_in: start.expires_in,
                already_signed_in: start.already_signed_in,
            })
        }
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_login_poll(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    flow_id: String,
) -> Result<Option<AgentOfficialAccountDto>, String> {
    let agent = find_agent(&manager, &agent_id)?;
    let account = match resolve_driver(&agent, true)? {
        OfficialAccountDriver::File(_) => return Err(file_login_unsupported(&agent, "login_poll")),
        OfficialAccountDriver::Antigravity => crate::plugins::antigravity_accounts::login_flow::poll_login(
            manager.db(),
            &agent.official_account_scope(),
            manager.paths().app_data_dir(),
            &flow_id,
        )
        .await?
        .map(from_antigravity_account),
    };
    if account.is_some() {
        emit_config_changed(&app);
    }
    Ok(account)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_login_submit(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    flow_id: String,
    value: String,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    match resolve_driver(&agent, true)? {
        OfficialAccountDriver::File(_) => Err(file_login_unsupported(&agent, "login_submit")),
        OfficialAccountDriver::Antigravity => {
            crate::plugins::antigravity_accounts::login_flow::submit_paste(&flow_id, &value).await
        }
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_login_cancel(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    flow_id: String,
) -> Result<bool, String> {
    let agent = find_agent(&manager, &agent_id)?;
    match resolve_driver(&agent, true)? {
        OfficialAccountDriver::File(_) => Err(file_login_unsupported(&agent, "login_cancel")),
        OfficialAccountDriver::Antigravity => {
            crate::plugins::antigravity_accounts::login_flow::cancel_login(&flow_id).await
        }
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_login_reopen(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    flow_id: String,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    match resolve_driver(&agent, true)? {
        OfficialAccountDriver::File(_) => Err(file_login_unsupported(&agent, "login_reopen")),
        OfficialAccountDriver::Antigravity => {
            crate::plugins::antigravity_accounts::login_flow::reopen_login(&app, &flow_id).await
        }
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_login_detect_clipboard(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    flow_id: String,
) -> Result<Option<String>, String> {
    let agent = find_agent(&manager, &agent_id)?;
    match resolve_driver(&agent, true)? {
        OfficialAccountDriver::File(_) => {
            Err(file_login_unsupported(&agent, "login_detect_clipboard"))
        }
        OfficialAccountDriver::Antigravity => {
            crate::plugins::antigravity_accounts::login_flow::detect_clipboard_for_flow(&flow_id)
        }
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_update_meta(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    account_id: String,
    note: Option<String>,
    plan_type: Option<String>,
) -> Result<AgentOfficialAccountDto, String> {
    let agent = find_agent(&manager, &agent_id)?;
    let account = match resolve_driver(&agent, true)? {
        OfficialAccountDriver::File(_) => Err(format!(
            "Agent CLI '{}' snapshots have no editable note or plan; only the live local metadata is inspected",
            agent.id
        ))?,
        OfficialAccountDriver::Antigravity => from_antigravity_account(
            crate::plugins::antigravity_accounts::update_official_account_meta(
                manager.db(),
                &agent.official_account_scope(),
                &account_id,
                note,
                plan_type,
            )?,
        ),
    };
    emit_config_changed(&app);
    Ok(account)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_official_accounts_copy_token(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    account_id: String,
    token_kind: String,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    match resolve_driver(&agent, false)? {
        OfficialAccountDriver::File(_) => Err(format!(
            "Token copy is not supported for agent CLI '{}'",
            agent.id
        )),
        OfficialAccountDriver::Antigravity => {
            crate::plugins::antigravity_accounts::copy_official_account_token(
                manager.db(),
                &agent.official_account_scope(),
                &account_id,
                &token_kind,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::agent_rt::AgentSource;

    const INSPECT_JS: &str = r#"
        export function inspectAccount({ raw }) {
          if (String(raw).includes("one")) {
            return {
              name: "Alice",
              email: "alice@example.com",
              planType: "PRO",
              subject: "alice",
            };
          }
          return {
            name: "Bob",
            email: "bob@example.com",
            planType: "ULTRA",
            subject: "bob",
          };
        }
    "#;

    fn fixture_agent(home: &Path, entry_source: &str) -> AgentManifest {
        let package = home.join("package");
        fs::create_dir_all(&package).unwrap();
        let entry = package.join("agent.js");
        fs::write(&entry, entry_source).unwrap();
        let value = json!({
            "id": "demo",
            "name": "Demo",
            "config": "~/.demo/config.json",
            "capabilities": {
                "officialAccounts": {
                    "mode": "managed",
                    "storage": { "kind": "file", "file": "~/.demo/creds.json" }
                }
            }
        });
        agent_rt::manifest_from_agent_value(
            &package,
            &entry,
            &value,
            home,
            AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .expect("agent manifest")
    }

    fn write_credential(home: &Path, content: &[u8]) {
        let path = home.join(".demo/creds.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn file_snapshot_lifecycle_is_byte_exact() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let agent = fixture_agent(home, INSPECT_JS);
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let credential_path = home.join(".demo/creds.json");

        let first_bytes = br#"{"token":"one"}"#;
        write_credential(home, first_bytes);

        // The unsaved live login appears as a virtual row.
        let listed = list_file_accounts(&agent, &db).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].is_virtual);
        // File storage adopts the live login through save-local, not OAuth.
        assert!(!listed[0].can_login);
        assert!(listed[0].can_refresh);
        assert!(listed[0].is_applied);
        assert_eq!(listed[0].name, "Alice");
        assert_eq!(listed[0].email.as_deref(), Some("alice@example.com"));

        // Saving adopts it and marks it applied.
        let saved = save_file_local_account(&agent, &db).unwrap();
        assert!(!saved.is_virtual);
        assert!(saved.is_applied);
        assert_eq!(saved.plan_type.as_deref(), Some("PRO"));
        assert_eq!(fs::read(&credential_path).unwrap(), first_bytes);

        let listed = list_file_accounts(&agent, &db).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].is_virtual);
        assert!(listed[0].is_applied);

        // Re-saving the same identity dedupes instead of adding a row.
        let saved_again = save_file_local_account(&agent, &db).unwrap();
        assert_eq!(saved_again.id, saved.id);
        assert_eq!(list_snapshot_records(&db, &agent).unwrap().len(), 1);
    }

    #[test]
    fn switching_writes_the_snapshot_back_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let agent = fixture_agent(home, INSPECT_JS);
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let credential_path = home.join(".demo/creds.json");

        write_credential(home, br#"{"token":"one"}"#);
        let first = save_file_local_account(&agent, &db).unwrap();

        write_credential(home, br#"{"token":"two"}"#);
        let second = save_file_local_account(&agent, &db).unwrap();
        assert_ne!(first.id, second.id);
        assert!(second.is_applied);
        assert_eq!(fs::read(&credential_path).unwrap(), br#"{"token":"two"}"#);

        apply_file_account(&agent, &db, &first.id).unwrap();
        assert_eq!(fs::read(&credential_path).unwrap(), br#"{"token":"one"}"#);

        let rows = list_file_accounts(&agent, &db).unwrap();
        let first_row = rows.iter().find(|row| row.id == first.id).unwrap();
        let second_row = rows.iter().find(|row| row.id == second.id).unwrap();
        assert!(first_row.is_applied);
        assert!(!second_row.is_applied);

        // The applied account is protected; the inactive one deletes.
        assert!(delete_file_account(&agent, &db, &first.id).is_err());
        delete_file_account(&agent, &db, &second.id).unwrap();
        assert!(get_snapshot_record(&db, &agent, &second.id)
            .unwrap()
            .is_none());
    }

    // `conflictWithGateway` packages must stop using the gateway as soon as
    // the user switches back to an official account.
    fn gateway_conflict_agent(home: &Path, conflict_with_gateway: bool) -> AgentManifest {
        let package = home.join("gateway-package");
        fs::create_dir_all(&package).unwrap();
        let entry = package.join("agent.js");
        fs::write(&entry, "export const agent = {}").unwrap();
        let value = json!({
            "id": "demo",
            "name": "Demo",
            "config": "~/.demo/config.json",
            "capabilities": {
                "officialAccounts": {
                    "mode": "managed",
                    "tool": "antigravity",
                    "conflictWithGateway": conflict_with_gateway,
                }
            }
        });
        agent_rt::manifest_from_agent_value(
            &package,
            &entry,
            &value,
            home,
            AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .expect("agent manifest")
    }

    fn applied_demo_provider(db: &SqliteDbState, agent: &AgentManifest) {
        let provider = crate::plugins::agent_rt::store::upsert_plugin_provider_in_scope(
            db,
            &agent.provider_scope(),
            "demo-plugin",
            "Demo",
            "https://api.example.com/v1",
            vec![crate::plugins::agent_rt::store::AgentModelRecord {
                id: "m1".to_string(),
                name: "M1".to_string(),
                ..Default::default()
            }],
        )
        .unwrap();
        crate::plugins::agent_rt::store::set_applied_agent_provider_in_scope(
            db,
            &agent.provider_scope(),
            Some(&provider.id),
        )
        .unwrap();
    }

    #[test]
    fn switching_official_accounts_clears_the_gateway_conflict_takeover() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let agent = gateway_conflict_agent(&home, true);
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db.clone(), temp.path().join("app-data"));
        let gateway_state = ProxyGatewayState::default();
        applied_demo_provider(&db, &agent);

        clear_gateway_conflict_takeover(&manager, &gateway_state, &agent)
            .expect("clear gateway takeover");

        assert!(
            crate::plugins::agent_rt::store::applied_agent_provider_in_scope(
                &db,
                &agent.provider_scope()
            )
            .unwrap()
            .is_none(),
            "the applied provider must be cleared"
        );
    }

    #[test]
    fn non_conflicting_agents_keep_their_applied_provider() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let agent = gateway_conflict_agent(&home, false);
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db.clone(), temp.path().join("app-data"));
        let gateway_state = ProxyGatewayState::default();
        applied_demo_provider(&db, &agent);

        clear_gateway_conflict_takeover(&manager, &gateway_state, &agent)
            .expect("non-conflicting agent");

        assert!(
            crate::plugins::agent_rt::store::applied_agent_provider_in_scope(
                &db,
                &agent.provider_scope()
            )
            .unwrap()
            .is_some(),
            "providers must survive for non-conflicting agents"
        );
    }

    #[cfg(unix)]
    #[test]
    fn applying_a_snapshot_sets_restrictive_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let agent = fixture_agent(home, INSPECT_JS);
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let credential_path = home.join(".demo/creds.json");

        write_credential(home, br#"{"token":"one"}"#);
        let saved = save_file_local_account(&agent, &db).unwrap();
        apply_file_account(&agent, &db, &saved.id).unwrap();
        let mode = fs::metadata(&credential_path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
