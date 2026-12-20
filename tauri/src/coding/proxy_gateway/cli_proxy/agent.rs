//! Generic takeover / restore for plugin CLI agents.
//!
//! Built-in CLIs have hand-written patches in `cli_proxy/mod.rs`. A plugin CLI
//! only declares files and returns a `set` / `delete` map from `connect`, so
//! this module owns the shared mechanics: path-validated backups, dotted-path
//! patches in JSON / JSONC / TOML / YAML / ENV, a manifest for exact restore,
//! drift detection and a second-takeover path that reuses the first backup.
//!
//! Restoring patches the managed fields back to their pre-takeover values and
//! leaves every other field the app wrote in the meantime untouched. A file
//! created by the takeover is deleted.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::plugins::agent_rt::{
    sandbox, AgentFileSpec, AgentManifest, AgentProbe,
};

use super::super::paths::ProxyGatewayPaths;

const MANIFEST_SCHEMA_VERSION: u32 = 1;
const MANAGED_BY: &str = "ai-toolbox-agent-cli";
const CONNECT_FAILED_MESSAGE: &str = "The agent plugin connect() call failed";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProxyFileRecord {
    pub id: String,
    pub format: String,
    /// Absolute path at takeover time. Restore uses it verbatim.
    pub path: String,
    pub existed: bool,
    pub backup_rel_path: String,
    #[serde(default)]
    pub backup_sha256: Option<String>,
    #[serde(default)]
    pub backup_size: Option<u64>,
    /// Dotted fields this takeover owns.
    #[serde(default)]
    pub managed_fields: Vec<String>,
    /// Fields the takeover deleted; restore puts them back from the backup.
    #[serde(default)]
    pub deleted_fields: Vec<String>,
    /// Values written by the takeover, for drift detection.
    #[serde(default)]
    pub expected: BTreeMap<String, Value>,
    /// Whether the takeover created this file.
    #[serde(default)]
    pub created: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProxyManifest {
    pub schema_version: u32,
    pub managed_by: String,
    pub agent_id: String,
    pub agent_name: String,
    pub enabled: bool,
    pub base_origin: String,
    pub model: String,
    /// Usage group declared by the agent package (`gateway.usageGroup`).
    /// Observability attributes requests to it instead of the opaque
    /// `agent:<id>` bucket.
    #[serde(default)]
    pub usage_group: Option<String>,
    /// Whether this agent supports provider failover. Recorded at engage time
    /// so the gateway can select providers without parsing the plugin package
    /// on every request.
    #[serde(default)]
    pub supports_failover: bool,
    /// Directory/manifest key this takeover lives under. Unset means the
    /// legacy `agentId` key. Two agents may share one takeover scope.
    #[serde(default)]
    pub takeover_scope: Option<String>,
    /// Provider scope the gateway must read for this agent. Unset means the
    /// legacy `agent:<id>` scope.
    #[serde(default)]
    pub provider_scope: Option<String>,
    /// The configuration talks to an upstream provider directly instead of
    /// the local gateway (`single_active` / `multi_catalog`).
    #[serde(default)]
    pub direct: bool,
    pub created_at: String,
    pub updated_at: String,
    pub files: Vec<AgentProxyFileRecord>,
}

impl AgentProxyManifest {
    fn new(agent_id: &str, agent_name: &str, base_origin: &str, model: &str) -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            schema_version: MANIFEST_SCHEMA_VERSION,
            managed_by: MANAGED_BY.to_string(),
            agent_id: agent_id.to_string(),
            agent_name: agent_name.to_string(),
            enabled: true,
            base_origin: base_origin.to_string(),
            model: model.to_string(),
            usage_group: None,
            supports_failover: false,
            takeover_scope: None,
            provider_scope: None,
            direct: false,
            created_at: now.clone(),
            updated_at: now,
            files: Vec::new(),
        }
    }
}

/// Manifest facts the gateway needs without re-parsing the package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentManifestRuntimeMetadata {
    pub usage_group: Option<String>,
    pub supports_failover: bool,
    pub provider_scope: Option<String>,
    pub direct: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentTakeoverState {
    NotTakenOver,
    TakeoverApplied,
    GatewayStopped,
    OutdatedOrigin,
    Drifted,
    RestoreUnavailable,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTakeoverFileStatus {
    pub id: String,
    pub path: String,
    pub format: String,
    pub exists: bool,
    pub backup_available: bool,
    pub drifted: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTakeoverStatus {
    pub agent_id: String,
    pub state: AgentTakeoverState,
    pub can_restore_direct: bool,
    /// The active takeover writes the upstream provider endpoint instead of
    /// the local gateway (`single_active` direct mode).
    #[serde(default)]
    pub direct: bool,
    /// Whether the proxy gateway was running when this status was built.
    /// Informational only: a direct takeover never depends on it.
    #[serde(default)]
    pub gateway_running: bool,
    pub base_origin: Option<String>,
    pub model: Option<String>,
    pub files: Vec<AgentTakeoverFileStatus>,
    pub message: Option<String>,
}

impl AgentTakeoverStatus {
    fn not_taken_over(agent_id: &str) -> Self {
        Self {
            agent_id: agent_id.to_string(),
            state: AgentTakeoverState::NotTakenOver,
            can_restore_direct: false,
            direct: false,
            gateway_running: false,
            base_origin: None,
            model: None,
            files: Vec::new(),
            message: None,
        }
    }

    pub fn blocks_gateway_stop(&self) -> bool {
        // A direct takeover points at the upstream provider, so stopping the
        // local gateway cannot break it.
        if self.direct {
            return false;
        }
        self.can_restore_direct
            || matches!(
                self.state,
                AgentTakeoverState::TakeoverApplied
                    | AgentTakeoverState::GatewayStopped
                    | AgentTakeoverState::OutdatedOrigin
                    | AgentTakeoverState::Drifted
                    | AgentTakeoverState::RestoreUnavailable
            )
    }
}

/// One file as `connect()` would leave it. A preview never writes to disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfigPreview {
    pub file_id: String,
    /// Manifest spelling (`~/.gemini/config/config.json`).
    pub path: String,
    pub format: String,
    pub content: String,
    pub exists: bool,
}

/// The agent's primary config file with gateway-managed fields hidden. The
/// common-config editor only ever sees this view and can never write a managed
/// field back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCommonConfig {
    pub file_id: String,
    /// Manifest spelling (`~/.gemini/config/config.json`).
    pub path: String,
    pub format: String,
    pub value: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct FilePatch {
    set: BTreeMap<String, Value>,
    delete: BTreeSet<String>,
}

/// Runtime metadata the gateway needs without parsing the agent package.
///
/// `scope` is the agent's takeover scope (`agent.takeover_scope()`).
pub fn manifest_runtime_metadata(
    paths: &ProxyGatewayPaths,
    scope: &str,
) -> Option<AgentManifestRuntimeMetadata> {
    let manifest = read_manifest(paths, scope).ok().flatten()?;
    Some(AgentManifestRuntimeMetadata {
        usage_group: manifest.usage_group,
        supports_failover: manifest.supports_failover,
        provider_scope: manifest.provider_scope,
        direct: manifest.direct,
    })
}

pub fn manifest_path(paths: &ProxyGatewayPaths, scope: &str) -> PathBuf {
    paths.agent_cli_dir(scope).join("manifest.json")
}

fn backup_dir(paths: &ProxyGatewayPaths, scope: &str) -> PathBuf {
    paths.agent_cli_dir(scope).join("backups")
}

/// Whether any plugin-agent takeover manifest is enabled.
///
/// The directory name is the sanitized agent id; the manifest itself is the
/// source of truth, so a stray directory without one is ignored.
pub fn has_active_takeover(paths: &ProxyGatewayPaths) -> bool {
    !blocking_agent_takeovers(paths).is_empty()
}

fn read_manifest(
    paths: &ProxyGatewayPaths,
    scope: &str,
) -> Result<Option<AgentProxyManifest>, String> {
    let path = manifest_path(paths, scope);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "Failed to read agent manifest '{}': {error}",
                path.display()
            ))
        }
    };
    let manifest: AgentProxyManifest = serde_json::from_slice(&bytes).map_err(|error| {
        format!("Invalid agent manifest '{}': {error}", path.display())
    })?;
    if manifest.managed_by != MANAGED_BY {
        return Err(format!(
            "Agent manifest '{}' is not owned by AI Toolbox",
            path.display()
        ));
    }
    Ok(Some(manifest))
}

fn write_manifest(
    paths: &ProxyGatewayPaths,
    manifest: &AgentProxyManifest,
) -> Result<(), String> {
    let scope = manifest
        .takeover_scope
        .as_deref()
        .unwrap_or(&manifest.agent_id);
    let path = manifest_path(paths, scope);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create '{}': {error}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(manifest)
        .map_err(|error| format!("Failed to serialize agent manifest: {error}"))?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, json)
        .map_err(|error| format!("Failed to write '{}': {error}", temporary.display()))?;
    fs::rename(&temporary, &path)
        .map_err(|error| format!("Failed to install '{}': {error}", path.display()))
}

fn atomic_write(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create '{}': {error}", parent.display()))?;
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    let temporary = path.with_extension(format!("{extension}.tmp"));
    fs::write(&temporary, content)
        .map_err(|error| format!("Failed to write '{}': {error}", temporary.display()))?;
    fs::rename(&temporary, path)
        .map_err(|error| format!("Failed to install '{}': {error}", path.display()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn read_file_if_exists(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Failed to read '{}': {error}", path.display())),
    }
}

/// Parse one config file into a JSON object for `connect` input and patches.
fn parse_config(format: &str, content: &str) -> Result<Value, String> {
    if content.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    match format {
        "toml" => {
            let value: toml::Value = toml::from_str(content)
                .map_err(|error| format!("TOML parse error: {error}"))?;
            serde_json::to_value(value)
                .map_err(|error| format!("Failed to convert TOML to JSON: {error}"))
        }
        "yaml" => serde_yaml::from_str(content)
            .map_err(|error| format!("YAML parse error: {error}")),
        "env" => Ok(Value::Object(
            parse_env_content(content)
                .into_iter()
                .map(|(key, value)| (key, Value::String(value)))
                .collect(),
        )),
        _ => json5::from_str(content).map_err(|error| format!("JSON parse error: {error}")),
    }
}

fn parse_env_content(content: &str) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        values.insert(key.to_string(), unquote_env_value(value.trim()));
    }
    values
}

fn unquote_env_value(value: &str) -> String {
    let value = value.trim();
    if value.len() >= 2 {
        let quoted = (value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\''));
        if quoted {
            return value[1..value.len() - 1].to_string();
        }
    }
    value.to_string()
}

fn serialize_env_value(value: &Value) -> String {
    match value {
        Value::String(text) => {
            if text.is_empty()
                || text
                    .chars()
                    .any(|character| character.is_whitespace() || character == '#' || character == '"')
            {
                format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
            } else {
                text.clone()
            }
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn env_key_of_line(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (key, _) = trimmed.split_once('=')?;
    let key = key.trim();
    (!key.is_empty()).then(|| key.to_string())
}

/// Reject newline injection into `.env`-style files. A key or quoted value
/// containing a line break would serialize as an extra `KEY=value` line and
/// let a plugin write fields it never declared.
fn validate_env_patch(patch: &FilePatch) -> Result<(), String> {
    for key in patch.set.keys().chain(patch.delete.iter()) {
        if key.contains(['\n', '\r']) {
            return Err("ENV keys must not contain newline characters".to_string());
        }
        if key.trim().is_empty() {
            return Err("ENV keys must not be empty".to_string());
        }
    }
    for value in patch.set.values() {
        if let Value::String(text) = value {
            if text.contains(['\n', '\r']) {
                return Err("ENV values must not contain newline characters".to_string());
            }
        }
    }
    Ok(())
}

fn apply_env_patch(content: &str, patch: &FilePatch) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut written: BTreeSet<String> = BTreeSet::new();
    for line in content.lines() {
        let key = env_key_of_line(line);
        if let Some(key) = key {
            if patch.delete.contains(&key) {
                continue;
            }
            if let Some(value) = patch.set.get(&key) {
                lines.push(format!("{key}={}", serialize_env_value(value)));
                written.insert(key);
                continue;
            }
        }
        lines.push(line.to_string());
    }
    for (key, value) in &patch.set {
        if !written.contains(key) {
            lines.push(format!("{key}={}", serialize_env_value(value)));
        }
    }
    let mut output = lines.join("\n");
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output
}

fn set_json_dotted(root: &mut Value, path: &str, value: Value) -> Result<(), String> {
    let segments = dotted_segments(path)?;
    let mut current = root;
    for segment in &segments[..segments.len() - 1] {
        if !current.is_object() {
            *current = Value::Object(Map::new());
        }
        current = current
            .as_object_mut()
            .expect("object ensured")
            .entry((*segment).to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    if !current.is_object() {
        *current = Value::Object(Map::new());
    }
    current
        .as_object_mut()
        .expect("object ensured")
        .insert(
            segments.last().expect("non-empty").to_string(),
            value,
        );
    Ok(())
}

fn remove_json_dotted(root: &mut Value, path: &str) -> Result<(), String> {
    let segments = dotted_segments(path)?;
    let mut current = root;
    for segment in &segments[..segments.len() - 1] {
        let Some(object) = current.as_object_mut() else {
            return Ok(());
        };
        let Some(next) = object.get_mut(*segment) else {
            return Ok(());
        };
        current = next;
    }
    if let Some(object) = current.as_object_mut() {
        object.remove(*segments.last().expect("non-empty"));
    }
    Ok(())
}

fn dotted_segments(path: &str) -> Result<Vec<&str>, String> {
    let segments: Vec<&str> = path.split('.').collect();
    if segments.is_empty()
        || segments
            .iter()
            .any(|segment| segment.is_empty() || segment.contains('[') || segment.contains(']'))
    {
        return Err(format!("Invalid managed field path '{path}'"));
    }
    Ok(segments)
}

fn get_json_dotted<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let segments = dotted_segments(path).ok()?;
    let mut current = root;
    for segment in segments {
        current = current.get(segment)?;
    }
    Some(current)
}

fn json_to_toml_item(value: &Value) -> Result<toml_edit::Item, String> {
    match value {
        Value::Null => Ok(toml_edit::Item::None),
        Value::Bool(value) => Ok(toml_edit::value(*value)),
        Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                Ok(toml_edit::value(value))
            } else if let Some(value) = value.as_f64() {
                Ok(toml_edit::value(value))
            } else {
                Err("TOML does not support this number".to_string())
            }
        }
        Value::String(value) => Ok(toml_edit::value(value.clone())),
        Value::Array(values) => {
            let mut array = toml_edit::Array::new();
            for value in values {
                let item = json_to_toml_item(value)?;
                let toml_edit::Item::Value(value) = item else {
                    return Err("TOML arrays cannot contain tables".to_string());
                };
                array.push(value);
            }
            Ok(toml_edit::Item::Value(toml_edit::Value::Array(array)))
        }
        Value::Object(object) => {
            let mut table = toml_edit::InlineTable::new();
            for (key, value) in object {
                let item = json_to_toml_item(value)?;
                let toml_edit::Item::Value(value) = item else {
                    return Err("TOML inline tables cannot contain nested tables".to_string());
                };
                table.insert(key, value);
            }
            Ok(toml_edit::Item::Value(toml_edit::Value::InlineTable(table)))
        }
    }
}

fn toml_set_dotted(
    document: &mut toml_edit::DocumentMut,
    path: &str,
    value: &Value,
) -> Result<(), String> {
    let segments = dotted_segments(path)?;
    let mut table = document.as_table_mut();
    for segment in &segments[..segments.len() - 1] {
        if !table.contains_key(segment) {
            table.insert(segment, toml_edit::Item::Table(toml_edit::Table::new()));
        }
        table = table
            .get_mut(segment)
            .and_then(toml_edit::Item::as_table_mut)
            .ok_or_else(|| format!("TOML path '{path}' crosses a non-table value"))?;
    }
    table.insert(segments.last().expect("non-empty"), json_to_toml_item(value)?);
    Ok(())
}

fn toml_remove_dotted(
    document: &mut toml_edit::DocumentMut,
    path: &str,
) -> Result<(), String> {
    let segments = dotted_segments(path)?;
    let mut table = document.as_table_mut();
    for segment in &segments[..segments.len() - 1] {
        let Some(next) = table.get_mut(segment).and_then(toml_edit::Item::as_table_mut) else {
            return Ok(());
        };
        table = next;
    }
    table.remove(segments.last().expect("non-empty"));
    Ok(())
}

/// Apply one file patch and return the serialized content.
fn apply_file_patch(
    format: &str,
    content: &str,
    patch: &FilePatch,
) -> Result<String, String> {
    match format {
        "toml" => {
            let mut document: toml_edit::DocumentMut = if content.trim().is_empty() {
                toml_edit::DocumentMut::new()
            } else {
                content
                    .parse()
                    .map_err(|error| format!("TOML parse error: {error}"))?
            };
            for path in &patch.delete {
                toml_remove_dotted(&mut document, path)?;
            }
            for (path, value) in &patch.set {
                toml_set_dotted(&mut document, path, value)?;
            }
            Ok(document.to_string())
        }
        "yaml" => {
            let mut document = parse_config(format, content)?;
            apply_json_patch_value(&mut document, patch)?;
            let mut output = serde_yaml::to_string(&document)
                .map_err(|error| format!("Failed to serialize YAML: {error}"))?;
            if !output.ends_with('\n') {
                output.push('\n');
            }
            Ok(output)
        }
        "env" => {
            validate_env_patch(patch)?;
            Ok(apply_env_patch(content, patch))
        }
        _ => {
            let mut document = parse_config(format, content)?;
            apply_json_patch_value(&mut document, patch)?;
            let mut output = serde_json::to_string_pretty(&document)
                .map_err(|error| format!("Failed to serialize JSON: {error}"))?;
            if !output.ends_with('\n') {
                output.push('\n');
            }
            Ok(output)
        }
    }
}

fn apply_json_patch_value(document: &mut Value, patch: &FilePatch) -> Result<(), String> {
    for path in &patch.delete {
        remove_json_dotted(document, path)?;
    }
    for (path, value) in &patch.set {
        if value.is_null() {
            remove_json_dotted(document, path)?;
        } else {
            set_json_dotted(document, path, value.clone())?;
        }
    }
    Ok(())
}

/// Interpret `connect`'s return value.
///
/// Accepted shapes:
/// - `{ files: { <id>: { set, delete, merge } } }` (AI Toolbox extension)
/// - `{ files: { <id>: { "a.b": value } } }` (flat keys inside a file)
/// - `{ "a.b": value }` (Magpie's flat map, written into the primary file)
fn parse_connect_result(
    value: &Value,
    primary_file_id: &str,
    known_file_ids: &BTreeSet<String>,
) -> Result<BTreeMap<String, FilePatch>, String> {
    let mut patches: BTreeMap<String, FilePatch> = BTreeMap::new();
    if let Some(files) = value.get("files").and_then(Value::as_object) {
        for (file_id, entry) in files {
            if !known_file_ids.contains(file_id) {
                return Err(format!(
                    "connect() returned a patch for unknown file '{file_id}'"
                ));
            }
            patches.insert(file_id.clone(), parse_file_patch(entry)?);
        }
        return Ok(patches);
    }
    let patch = parse_file_patch(value)?;
    if !patch.set.is_empty() || !patch.delete.is_empty() {
        patches.insert(primary_file_id.to_string(), patch);
    }
    Ok(patches)
}

fn parse_file_patch(entry: &Value) -> Result<FilePatch, String> {
    let mut patch = FilePatch::default();
    let Some(object) = entry.as_object() else {
        return Err("connect() must return an object".to_string());
    };
    for (key, value) in object {
        match key.as_str() {
            "set" => {
                let Some(values) = value.as_object() else {
                    return Err("connect().files[].set must be an object".to_string());
                };
                for (path, value) in values {
                    patch.set.insert(path.clone(), value.clone());
                }
            }
            "delete" => {
                let Some(values) = value.as_array() else {
                    return Err("connect().files[].delete must be an array".to_string());
                };
                for value in values {
                    let Some(path) = value.as_str() else {
                        return Err("connect().files[].delete entries must be strings".to_string());
                    };
                    patch.delete.insert(path.to_string());
                }
            }
            "merge" => {
                let Some(values) = value.as_object() else {
                    return Err("connect().files[].merge must be an object".to_string());
                };
                for (path, value) in values {
                    patch.set.insert(path.clone(), value.clone());
                }
            }
            other => {
                patch.set.insert(other.to_string(), value.clone());
            }
        }
    }
    Ok(patch)
}

fn backup_one(
    paths: &ProxyGatewayPaths,
    scope: &str,
    file: &AgentFileSpec,
    content: &[u8],
) -> Result<(String, String, u64), String> {
    let directory = backup_dir(paths, scope);
    fs::create_dir_all(&directory)
        .map_err(|error| format!("Failed to create '{}': {error}", directory.display()))?;
    let relative = format!("{}.bak", file.id);
    let path = directory.join(&relative);
    // A previous attempt may have written the original backup and then failed
    // before the manifest was persisted (crash, later file, disk error). That
    // `.bak` still holds the true original bytes, so never overwrite it with
    // the already-patched content this retry would read from disk.
    if path.is_file() {
        let bytes = fs::read(&path)
            .map_err(|error| format!("Failed to read '{}': {error}", path.display()))?;
        return Ok((
            format!("backups/{relative}"),
            sha256_hex(&bytes),
            bytes.len() as u64,
        ));
    }
    fs::write(&path, content)
        .map_err(|error| format!("Failed to back up '{}': {error}", path.display()))?;
    Ok((
        format!("backups/{relative}"),
        sha256_hex(content),
        content.len() as u64,
    ))
}

fn remove_backup_file(paths: &ProxyGatewayPaths, scope: &str, record: &AgentProxyFileRecord) {
    let relative = record
        .backup_rel_path
        .strip_prefix("backups/")
        .unwrap_or(record.backup_rel_path.as_str());
    let _ = fs::remove_file(backup_dir(paths, scope).join(relative));
}

fn restore_backup_bytes(
    paths: &ProxyGatewayPaths,
    scope: &str,
    record: &AgentProxyFileRecord,
) -> Result<Vec<u8>, String> {
    let relative = record
        .backup_rel_path
        .strip_prefix("backups/")
        .ok_or_else(|| "Invalid agent backup path".to_string())?;
    let path = backup_dir(paths, scope).join(relative);
    fs::read(&path).map_err(|error| {
        format!(
            "Cannot restore '{}': backup '{}' is unavailable ({error})",
            record.path,
            path.display()
        )
    })
}

/// Build the file-existence view passed to `connect`.
fn base_files_for_connect(manifest: &AgentManifest) -> Result<Value, String> {
    let mut files = Map::new();
    for file in &manifest.files {
        crate::plugins::agent_rt::validate_writable_path(&file.path, &manifest.home)?;
        let content = read_file_if_exists(&file.path)?;
        let parsed = match &content {
            Some(bytes) => {
                let text = String::from_utf8_lossy(bytes);
                parse_config(&file.format, &text).map_err(|error| {
                    format!("Cannot read '{}': {error}", file.path.display())
                })?
            }
            None => Value::Null,
        };
        files.insert(
            file.id.clone(),
            serde_json::json!({
                "exists": content.is_some(),
                "config": parsed,
                "path": file.display_path,
                "format": file.format,
            }),
        );
    }
    Ok(Value::Object(files))
}

/// Run the optional `diagnose({ probes })` export. The host only tells the
/// plugin whether whitelisted files / env names exist, never their contents.
pub fn diagnose_agent(agent: &AgentManifest) -> Result<Vec<Value>, String> {
    let input = serde_json::json!({
        "probes": probe_values(agent),
        "agent": { "id": agent.id, "name": agent.name },
    });
    let Some(value) = sandbox::call_diagnose(&agent.entry, &input)? else {
        return Ok(Vec::new());
    };
    match value {
        Value::Array(items) => Ok(items),
        Value::Object(object) => Ok(object
            .get("notices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()),
        _ => Err("diagnose() must return an array of notices".to_string()),
    }
}

/// Run the optional `formatModels({ models, query, defaultModel })` export.
pub fn format_models_for_agent(
    agent: &AgentManifest,
    models: &[Value],
    query: Option<&str>,
    default_model: Option<&str>,
) -> Result<Option<Value>, String> {
    // Empty means "no applied default"; an explicit null is friendlier to
    // packages than a stale empty string.
    let default_model = default_model
        .map(str::trim)
        .filter(|model| !model.is_empty());
    let input = serde_json::json!({
        "models": models,
        "query": query
            .map(parse_query_string)
            .unwrap_or_else(|| Value::Object(Map::new())),
        // Antigravity caps its menu at 32 entries and would otherwise drop the
        // configured default model; packages without this field ignore it.
        "defaultModel": default_model,
        "agent": { "id": agent.id, "name": agent.name },
    });
    sandbox::call_format_models(&agent.entry, &input)
}

fn parse_query_string(query: &str) -> Value {
    let mut object = Map::new();
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        if key.is_empty() {
            continue;
        }
        object.insert(key.to_string(), Value::String(value.to_string()));
    }
    Value::Object(object)
}

fn probe_values(agent: &AgentManifest) -> Value {
    Value::Array(
        agent
            .probes
            .iter()
            .map(|probe: &AgentProbe| {
                serde_json::json!({
                    "id": probe.id,
                    "kind": probe.kind,
                    "exists": crate::plugins::agent_rt::evaluate_probe(probe),
                })
            })
            .collect(),
    )
}

/// Shared files / agent identity half of the projection input. Both the
/// gateway and the direct projections receive the same view of the world.
fn projection_base(agent: &AgentManifest) -> Result<(Value, String, Value), String> {
    let base_files = base_files_for_connect(agent)?;
    let primary = agent
        .primary_file()
        .ok_or_else(|| "The agent declares no config file".to_string())?;
    let primary_config = base_files
        .get(primary.id.as_str())
        .and_then(|entry| entry.get("config"))
        .cloned()
        .unwrap_or(Value::Null);
    Ok((base_files, primary.id.clone(), primary_config))
}

fn projection_agent(agent: &AgentManifest) -> Value {
    let primary_path = agent
        .primary_file()
        .map(|file| file.display_path.clone())
        .unwrap_or_default();
    serde_json::json!({
        "id": agent.id,
        "name": agent.name,
        "config": primary_path,
    })
}

/// Build the `connect()` / `projectGateway()` input exactly as the takeover
/// command does. Preview shares this so a previewed file matches what applying
/// would write. `models` carries the applied provider's real catalog and
/// `provider` the non-sensitive connection fields; neither ever includes the
/// upstream API key.
fn connect_input(
    agent: &AgentManifest,
    gateway_origin: &str,
    model: &str,
    models: &[Value],
    provider: Option<&Value>,
) -> Result<Value, String> {
    let gateway_origin = gateway_origin.trim().trim_end_matches('/');
    if gateway_origin.is_empty() {
        return Err("The gateway is not running".to_string());
    }
    let model = model.trim();
    if model.is_empty() {
        return Err("Select a default model before taking over this agent".to_string());
    }
    let endpoint_root = format!("{gateway_origin}/agent/{}", agent.id);
    let gateway_v1 = format!("{endpoint_root}/v1");
    let api_key = format!("ai-toolbox-agent-{}", agent.id);
    let (base_files, _primary_id, primary_config) = projection_base(agent)?;
    let mut input = serde_json::json!({
        "gateway": {
            "url": endpoint_root,
            "v1": gateway_v1,
            "key": api_key,
        },
        "model": format!("{}{}", agent.prefix, model),
        "models": models,
        "config": primary_config,
        "base": { "files": base_files },
        "agent": projection_agent(agent),
    });
    if let Some(provider) = provider {
        input["provider"] = provider.clone();
    }
    Ok(input)
}

/// Build the `projectDirect()` input for `single_active` / `multi_catalog`
/// agents. Direct mode never sees the gateway block: the CLI talks to the
/// upstream provider itself.
fn direct_input(
    agent: &AgentManifest,
    model: &str,
    models: &[Value],
    provider: &Value,
) -> Result<Value, String> {
    let model = model.trim();
    if model.is_empty() {
        return Err("Select a model before applying this agent".to_string());
    }
    let (base_files, _primary_id, primary_config) = projection_base(agent)?;
    Ok(serde_json::json!({
        "model": format!("{}{}", agent.prefix, model),
        "models": models,
        "provider": provider,
        "config": primary_config,
        "base": { "files": base_files },
        "agent": projection_agent(agent),
    }))
}

fn parse_projection_patches(
    agent: &AgentManifest,
    value: Option<Value>,
    model: &str,
) -> Result<BTreeMap<String, FilePatch>, String> {
    let primary = agent
        .primary_file()
        .ok_or_else(|| "The agent declares no config file".to_string())?;
    let known: BTreeSet<String> = agent.files.iter().map(|file| file.id.clone()).collect();
    let mut patches = match value {
        Some(value) => parse_connect_result(&value, &primary.id, &known)?,
        None => BTreeMap::new(),
    };

    // The legacy `agent.model` field is written by the host, matching Magpie,
    // but a package that already wrote it explicitly keeps its value (for
    // example an effort-variant default model id).
    if let Some(model_key) = &agent.model_key {
        patches
            .entry(primary.id.clone())
            .or_default()
            .set
            .entry(model_key.clone())
            .or_insert_with(|| Value::String(format!("{}{}", agent.prefix, model)));
    }
    if patches.is_empty() {
        return Err("The agent plugin did not declare any field to write".to_string());
    }
    Ok(patches)
}

fn gateway_patches(
    agent: &AgentManifest,
    gateway_origin: &str,
    model: &str,
    models: &[Value],
    provider: Option<&Value>,
) -> Result<BTreeMap<String, FilePatch>, String> {
    let input = connect_input(agent, gateway_origin, model, models, provider)?;
    let connected = sandbox::call_project_gateway(&agent.entry, &input)
        .map_err(|error| format!("{CONNECT_FAILED_MESSAGE}: {error}"))?;
    parse_projection_patches(agent, connected, model)
}

fn direct_patches(
    agent: &AgentManifest,
    model: &str,
    models: &[Value],
    provider: &Value,
) -> Result<BTreeMap<String, FilePatch>, String> {
    let input = direct_input(agent, model, models, provider)?;
    let connected = sandbox::call_project_direct(&agent.entry, &input)
        .map_err(|error| format!("{CONNECT_FAILED_MESSAGE}: {error}"))?;
    parse_projection_patches(agent, connected, model)
}

/// Project what `connect()` would write without touching the disk.
///
/// With an applied provider this runs the same projection input as the
/// takeover command and applies the returned patch in memory; without one it
/// returns each file's current contents. `use_gateway` selects the projection:
/// `true` calls `projectGateway()` (which needs the gateway origin), `false`
/// calls `projectDirect()` with the provider endpoint. Missing files report
/// `exists: false` and an empty body.
pub fn preview_agent_config(
    agent: &AgentManifest,
    applied_provider: Option<(&str, &str, &[Value], Option<&Value>)>,
    use_gateway: bool,
) -> Result<Vec<AgentConfigPreview>, String> {
    let patches = match applied_provider {
        Some((gateway_origin, model, models, provider)) => {
            if use_gateway {
                gateway_patches(agent, gateway_origin, model, models, provider)?
            } else {
                let provider = provider.ok_or_else(|| {
                    "This agent applies providers directly, but no provider was found".to_string()
                })?;
                direct_patches(agent, model, models, provider)?
            }
        }
        None => BTreeMap::new(),
    };

    let mut previews = Vec::with_capacity(agent.files.len());
    for file in &agent.files {
        crate::plugins::agent_rt::validate_writable_path(&file.path, &agent.home)?;
        let original = read_file_if_exists(&file.path)?;
        let original_text = original
            .as_ref()
            .map(|bytes| String::from_utf8_lossy(bytes).to_string())
            .unwrap_or_default();
        let content = match patches.get(&file.id) {
            Some(patch) if !patch.set.is_empty() || !patch.delete.is_empty() => {
                apply_file_patch(&file.format, &original_text, patch)?
            }
            _ => original_text,
        };
        previews.push(AgentConfigPreview {
            file_id: file.id.clone(),
            path: file.display_path.clone(),
            format: file.format.clone(),
            content,
            exists: original.is_some(),
        });
    }
    Ok(previews)
}

fn common_config_file(agent: &AgentManifest) -> Result<&AgentFileSpec, String> {
    let file = agent
        .primary_file()
        .ok_or_else(|| "Agent has no config file".to_string())?;
    if !matches!(file.format.as_str(), "json" | "jsonc" | "toml" | "yaml") {
        return Err(format!(
            "Common config editing is not supported for '{}' files",
            file.format
        ));
    }
    crate::plugins::agent_rt::validate_writable_path(&file.path, &agent.home)?;
    Ok(file)
}

fn read_file_text(path: &Path) -> Result<String, String> {
    Ok(read_file_if_exists(path)?
        .as_ref()
        .map(|bytes| String::from_utf8_lossy(bytes).to_string())
        .unwrap_or_default())
}

/// Parse the primary config document. A missing file reads as an empty object.
fn read_common_document(file: &AgentFileSpec) -> Result<Value, String> {
    let document = parse_config(&file.format, &read_file_text(&file.path)?)?;
    if !document.is_object() {
        return Err("Common config must be a mapping/object".to_string());
    }
    Ok(document)
}

/// Managed paths the takeover currently owns for one file.
fn managed_common_fields(
    paths: &ProxyGatewayPaths,
    agent: &AgentManifest,
    file_id: &str,
) -> Result<BTreeSet<String>, String> {
    let mut fields = BTreeSet::new();
    if let Some(manifest) = read_manifest(paths, agent.takeover_scope())? {
        if let Some(record) = manifest.files.iter().find(|record| record.id == file_id) {
            fields.extend(record.managed_fields.iter().cloned());
            fields.extend(record.deleted_fields.iter().cloned());
        }
    }
    Ok(fields)
}

/// Hide every managed path from a clone of the document.
fn visible_common_view(
    document: &Value,
    managed: &BTreeSet<String>,
) -> Result<Value, String> {
    let mut view = document.clone();
    for path in managed {
        remove_json_dotted(&mut view, path)?;
    }
    Ok(view)
}

/// Dotted paths of every leaf. Objects recurse; arrays and scalars are leaves;
/// an empty object produces no leaf.
///
/// Keys the dotted-path helpers cannot represent are rejected: an empty key or
/// one containing `.`, `[` or `]` would be split into extra segments when the
/// document is written back, corrupting the file.
fn collect_leaf_paths(
    value: &Value,
    prefix: &str,
    leaves: &mut BTreeSet<String>,
) -> Result<(), String> {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                if key.is_empty() || key.contains('.') || key.contains('[') || key.contains(']') {
                    return Err(format!(
                        "Config key '{key}' uses a character reserved by dotted paths and cannot be edited"
                    ));
                }
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                collect_leaf_paths(child, &path, leaves)?;
            }
        }
        Value::Array(_) | Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            if !prefix.is_empty() {
                leaves.insert(prefix.to_string());
            }
        }
    }
    Ok(())
}

/// A submitted leaf conflicts when it equals a managed path, is its ancestor
/// or is its descendant.
fn path_touches_managed(path: &str, managed: &BTreeSet<String>) -> bool {
    managed.iter().any(|managed_path| {
        path == managed_path
            || path.starts_with(&format!("{managed_path}."))
            || managed_path.starts_with(&format!("{path}."))
    })
}

/// Read the primary JSON config with every gateway-managed field removed.
pub fn read_common_config(
    paths: &ProxyGatewayPaths,
    agent: &AgentManifest,
) -> Result<AgentCommonConfig, String> {
    let file = common_config_file(agent)?;
    let document = read_common_document(file)?;
    let managed = managed_common_fields(paths, agent, &file.id)?;
    Ok(AgentCommonConfig {
        file_id: file.id.clone(),
        path: file.display_path.clone(),
        format: file.format.clone(),
        value: visible_common_view(&document, &managed)?,
    })
}

/// Merge edited non-managed fields back onto the current file.
///
/// Leaves present in the current visible view but missing from `value` are
/// removed; leaves in `value` are written. Managed fields stay untouched
/// because they never appear in the visible view, and a submitted leaf that
/// equals, contains or sits under a managed path is rejected.
pub fn save_common_config(
    paths: &ProxyGatewayPaths,
    agent: &AgentManifest,
    value: &Value,
) -> Result<(), String> {
    let file = common_config_file(agent)?;
    if !value.is_object() {
        return Err("Common config must be a mapping/object".to_string());
    }
    let original_text = read_file_text(&file.path)?;
    let document = parse_config(&file.format, &original_text)?;
    if !document.is_object() {
        return Err("Common config must be a mapping/object".to_string());
    }
    let managed = managed_common_fields(paths, agent, &file.id)?;
    let visible = visible_common_view(&document, &managed)?;

    let mut current_leaves = BTreeSet::new();
    collect_leaf_paths(&visible, "", &mut current_leaves)?;
    let mut submitted_leaves = BTreeSet::new();
    collect_leaf_paths(value, "", &mut submitted_leaves)?;
    for leaf in &submitted_leaves {
        if path_touches_managed(leaf, &managed) {
            return Err(format!(
                "Field '{leaf}' is managed by the gateway and cannot be edited here"
            ));
        }
    }

    // Field-level patch against the live text: TOML keeps its comments and
    // ordering, YAML/JSON keep every managed field the editor never saw.
    let mut patch = FilePatch::default();
    for leaf in current_leaves.difference(&submitted_leaves) {
        patch.delete.insert(leaf.clone());
    }
    for leaf in &submitted_leaves {
        let submitted = get_json_dotted(value, leaf)
            .cloned()
            .ok_or_else(|| format!("Invalid field path '{leaf}'"))?;
        patch.set.insert(leaf.clone(), submitted);
    }
    let next_text = apply_file_patch(&file.format, &original_text, &patch)?;
    atomic_write(&file.path, &next_text)
}

/// Take over an agent CLI through the local gateway.
///
/// `gateway_origin` is the gateway root (for example
/// `http://127.0.0.1:3425`). The agent endpoint root is
/// `<origin>/agent/<id>` and its OpenAI-compatible base is `<root>/v1`.
/// `models` is the applied provider's real catalog; `provider` carries the
/// non-sensitive connection fields (never the upstream API key).
pub fn engage_agent(
    paths: &ProxyGatewayPaths,
    agent: &AgentManifest,
    gateway_origin: &str,
    model: &str,
    models: &[Value],
    provider: Option<&Value>,
) -> Result<AgentTakeoverStatus, String> {
    engage_shared_agents(
        paths,
        agent,
        &[],
        true,
        Some(gateway_origin),
        model,
        models,
        provider,
    )
}

/// Take over an agent CLI by writing the provider's own endpoint into the
/// config (`single_active` direct mode). The CLI talks to the upstream
/// directly; no gateway address is written.
pub fn apply_direct_agent(
    paths: &ProxyGatewayPaths,
    agent: &AgentManifest,
    provider: &Value,
    model: &str,
    models: &[Value],
) -> Result<AgentTakeoverStatus, String> {
    engage_shared_agents(paths, agent, &[], false, None, model, models, Some(provider))
}

/// Whether the enabled takeover for `scope` routes through the local gateway.
/// `None` when no enabled takeover exists.
pub fn takeover_uses_gateway(paths: &ProxyGatewayPaths, scope: &str) -> Option<bool> {
    read_manifest(paths, scope)
        .ok()
        .flatten()
        .filter(|manifest| manifest.enabled)
        .map(|manifest| !manifest.direct)
}

/// Take over `caller` together with every active sibling sharing its takeover
/// scope. `use_gateway` selects the projection: `true` writes the local gateway
/// endpoint through `projectGateway()`, `false` writes the provider endpoint
/// through `projectDirect()` (and requires `provider`).
///
/// The caller decides the mode: a `single_active` package supports both, so
/// the package's `providers.mode` alone cannot pick one. Siblings are projected
/// with their own package files but the same applied provider data, so one
/// shared manifest always describes the complete set of patched files.
pub fn engage_shared_agents(
    paths: &ProxyGatewayPaths,
    caller: &AgentManifest,
    siblings: &[AgentManifest],
    use_gateway: bool,
    gateway_origin: Option<&str>,
    model: &str,
    models: &[Value],
    provider: Option<&Value>,
) -> Result<AgentTakeoverStatus, String> {
    let gateway_mode = use_gateway;
    let mut projections: Vec<(&AgentManifest, BTreeMap<String, FilePatch>)> =
        Vec::with_capacity(siblings.len() + 1);
    for agent in std::iter::once(caller).chain(siblings.iter()) {
        let patches = if gateway_mode {
            let origin =
                gateway_origin.ok_or_else(|| "The gateway is not running".to_string())?;
            gateway_patches(agent, origin, model, models, provider)?
        } else {
            let provider = provider.ok_or_else(|| {
                "This agent applies providers directly, but no provider was found".to_string()
            })?;
            direct_patches(agent, model, models, provider)?
        };
        projections.push((agent, patches));
    }

    let model = model.trim();
    let mut seed = if gateway_mode {
        let origin = gateway_origin
            .unwrap_or_default()
            .trim()
            .trim_end_matches('/');
        AgentProxyManifest::new(&caller.id, &caller.name, origin, model)
    } else {
        let base_origin = provider
            .and_then(|provider| provider.get("baseUrl"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .trim_end_matches('/');
        AgentProxyManifest::new(&caller.id, &caller.name, base_origin, model)
    };
    seed.direct = !gateway_mode;
    apply_manifest_projections(paths, caller, projections, seed)
}

/// One file that a joint projection will write.
struct MergedProjectionFile<'a> {
    file: &'a AgentFileSpec,
    /// Home directory of the package that declared the file. Every path is
    /// validated against its own package before writing.
    home: &'a Path,
    patch: FilePatch,
}

/// Joint projection of the caller and every active sibling that shares its
/// takeover scope. Panes are merged by absolute path: the caller is processed
/// first, so its fields win when a sibling patches the same path, while files
/// only the sibling declares are still written.
fn apply_manifest_projections(
    paths: &ProxyGatewayPaths,
    caller: &AgentManifest,
    projections: Vec<(&AgentManifest, BTreeMap<String, FilePatch>)>,
    seed: AgentProxyManifest,
) -> Result<AgentTakeoverStatus, String> {
    let scope = caller.takeover_scope();
    let seed_direct = seed.direct;
    let seed_base_origin = seed.base_origin.clone();
    let seed_model = seed.model.clone();
    let mut manifest = read_manifest(paths, scope)?
        .filter(|manifest| manifest.enabled)
        .unwrap_or(seed);
    manifest.agent_id = caller.id.clone();
    manifest.agent_name = caller.name.clone();
    manifest.takeover_scope = Some(caller.takeover_scope().to_string());
    manifest.provider_scope = Some(caller.provider_scope());
    manifest.usage_group = caller.gateway.usage_group.clone();
    manifest.direct = seed_direct;
    manifest.supports_failover = !manifest.direct && caller.ui.supports_failover;
    manifest.base_origin = seed_base_origin;
    manifest.model = seed_model;
    manifest.updated_at = Utc::now().to_rfc3339();

    let mut merged: BTreeMap<String, MergedProjectionFile> = BTreeMap::new();
    for (agent, patches) in &projections {
        for file in &agent.files {
            let Some(patch) = patches.get(&file.id) else {
                continue;
            };
            if patch.set.is_empty() && patch.delete.is_empty() {
                continue;
            }
            let key = file.path.to_string_lossy().to_string();
            match merged.entry(key) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(MergedProjectionFile {
                        file,
                        home: agent.home.as_path(),
                        patch: patch.clone(),
                    });
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    let target = entry.get_mut();
                    // First writer wins per field. `projections` lists the
                    // caller first, so sibling fields never override it.
                    for (field, value) in &patch.set {
                        if !target.patch.set.contains_key(field)
                            && !target.patch.delete.contains(field)
                        {
                            target.patch.set.insert(field.clone(), value.clone());
                        }
                    }
                    for field in &patch.delete {
                        if !target.patch.set.contains_key(field)
                            && !target.patch.delete.contains(field)
                        {
                            target.patch.delete.insert(field.clone());
                        }
                    }
                }
            }
        }
    }

    // Records are matched by id *and* path: two packages may reuse a file id
    // for different files, and reusing the wrong backup would corrupt restore.
    let previous_records: BTreeMap<(String, String), AgentProxyFileRecord> = manifest
        .files
        .iter()
        .map(|record| ((record.id.clone(), record.path.clone()), record.clone()))
        .collect();
    let mut next_records: Vec<AgentProxyFileRecord> = Vec::new();

    for (path_key, projected) in &merged {
        let file = projected.file;
        crate::plugins::agent_rt::validate_writable_path(&file.path, projected.home)?;
        let original = read_file_if_exists(&file.path)?;
        let previous = previous_records.get(&(file.id.clone(), path_key.clone()));
        // Re-engaging must not forget what the first takeover saw: a file this
        // plugin created has to stay "created" so restoring removes it, even
        // though the second pass finds it on disk.
        let (existed, created) = match previous {
            Some(previous) => (previous.existed, previous.created),
            None => (original.is_some(), original.is_none()),
        };
        let original_text = original
            .as_ref()
            .map(|bytes| String::from_utf8_lossy(bytes).to_string())
            .unwrap_or_default();
        let current_text = original_text.clone();
        let next_text = apply_file_patch(&file.format, &current_text, &projected.patch)?;

        let (backup_rel_path, backup_sha256, backup_size) = match previous {
            Some(previous) => {
                let path = backup_dir(paths, scope).join(
                    previous
                        .backup_rel_path
                        .strip_prefix("backups/")
                        .unwrap_or(previous.backup_rel_path.as_str()),
                );
                if !path.is_file() {
                    return Err(format!(
                        "Cannot take over '{}' again because its original backup is missing; restore direct mode first",
                        file.path.display()
                    ));
                }
                (
                    previous.backup_rel_path.clone(),
                    previous.backup_sha256.clone(),
                    previous.backup_size,
                )
            }
            None => {
                let bytes = original.clone().unwrap_or_default();
                let (rel, sha, size) = backup_one(paths, scope, file, &bytes)?;
                (rel, Some(sha), Some(size))
            }
        };

        atomic_write(&file.path, &next_text)?;

        let mut expected = BTreeMap::new();
        for (path, value) in &projected.patch.set {
            if !value.is_null() {
                expected.insert(path.clone(), value.clone());
            }
        }
        // `managed_fields` accumulates every field any takeover ever wrote or
        // deleted, so restoring the official configuration can undo fields an
        // earlier mode patched (for example the direct-mode `models.list`
        // after switching to gateway mode).
        let mut managed_fields: Vec<String> = previous
            .map(|previous| previous.managed_fields.clone())
            .unwrap_or_default();
        managed_fields.extend(projected.patch.set.keys().cloned());
        for path in &projected.patch.delete {
            if !managed_fields.contains(path) {
                managed_fields.push(path.clone());
            }
        }
        managed_fields.sort();
        managed_fields.dedup();
        // `deleted_fields` is the drift contract of *this* projection only.
        // It must not accumulate: switching from direct (deletes
        // `models.listSource`) to gateway (sets it) would otherwise report
        // `Drifted` immediately because the field is now present.
        let deleted_fields: Vec<String> = projected.patch.delete.iter().cloned().collect();
        next_records.push(AgentProxyFileRecord {
            id: file.id.clone(),
            format: file.format.clone(),
            path: file.path.to_string_lossy().to_string(),
            existed,
            backup_rel_path,
            backup_sha256,
            backup_size,
            managed_fields,
            deleted_fields,
            expected,
            created,
        });
    }

    // Two plugins may share one takeover scope (Antigravity App patches `main`
    // and `legacy`, Antigravity CLI patches only `main`). A re-engage by the
    // narrower package must not drop the sibling's records: the file is still
    // patched, and without its record restore could never undo it.
    let touched: BTreeSet<(String, String)> = next_records
        .iter()
        .map(|record| (record.id.clone(), record.path.clone()))
        .collect();
    let untouched: Vec<AgentProxyFileRecord> = manifest
        .files
        .iter()
        .filter(|record| !touched.contains(&(record.id.clone(), record.path.clone())))
        .cloned()
        .collect();
    next_records.extend(untouched);

    if next_records.is_empty() {
        return Err("The agent plugin produced no file changes".to_string());
    }
    manifest.files = next_records;
    write_manifest(paths, &manifest)?;
    // Gateway mode required a live origin to get here; direct mode never
    // consulted the gateway, so report it as not running rather than claiming
    // a fact this path never checked.
    let gateway_running = !manifest.direct;
    Ok(agent_status_from_manifest(
        paths,
        caller,
        Some(&manifest),
        gateway_running,
    ))
}

/// Restore the pre-takeover values of every managed field.
pub fn restore_agent(
    paths: &ProxyGatewayPaths,
    agent: &AgentManifest,
) -> Result<AgentTakeoverStatus, String> {
    let scope = agent.takeover_scope();
    let Some(manifest) = read_manifest(paths, scope)? else {
        return Ok(AgentTakeoverStatus::not_taken_over(&agent.id));
    };
    // Phase 1: restore every file but keep every backup. A failure on file 2
    // must leave file 1's `.bak` (and the manifest) in place so a retry can
    // finish the restore instead of permanently losing the originals.
    for record in &manifest.files {
        let path = PathBuf::from(&record.path);
        crate::plugins::agent_rt::validate_writable_path(&path, &agent.home)?;
        if record.created {
            if let Ok(Some(_)) = read_file_if_exists(&path) {
                fs::remove_file(&path).map_err(|error| {
                    format!("Failed to remove '{}': {error}", path.display())
                })?;
            }
            continue;
        }
        let Some(current_bytes) = read_file_if_exists(&path)? else {
            // The app (or the user) removed the file after takeover. Put the
            // original content back from the backup instead of deadlocking:
            // otherwise the takeover can never be cleared again.
            let backup_bytes = restore_backup_bytes(paths, scope, record)?;
            let backup_text = String::from_utf8_lossy(&backup_bytes);
            atomic_write(&path, &backup_text)?;
            continue;
        };
        let backup_bytes = restore_backup_bytes(paths, scope, record)?;
        let current_text = String::from_utf8_lossy(&current_bytes);
        let backup_text = String::from_utf8_lossy(&backup_bytes);
        parse_config(&record.format, &current_text)
            .map_err(|error| format!("Cannot restore '{}': {error}", path.display()))?;
        let backup = parse_config(&record.format, &backup_text)
            .map_err(|error| format!("Cannot restore '{}': {error}", path.display()))?;
        let mut patch = FilePatch::default();
        for field in &record.managed_fields {
            match get_json_dotted(&backup, field) {
                Some(value) => {
                    patch.set.insert(field.clone(), value.clone());
                }
                None => {
                    patch.delete.insert(field.clone());
                }
            }
        }
        // A deleted field may also be owned by the takeover's `set`; restoring
        // the backup value above already covers it.
        let restored = apply_file_patch(&record.format, &current_text, &patch)?;
        atomic_write(&path, &restored)?;
    }
    // Phase 2: remove the manifest *before* the backups. Even when Windows
    // briefly locks the backup directory, a missing manifest means the stop
    // preflight no longer sees this takeover.
    let manifest_file = manifest_path(paths, scope);
    match fs::remove_file(&manifest_file) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Failed to remove agent manifest '{}': {error}",
                manifest_file.display()
            ))
        }
    }
    for record in &manifest.files {
        remove_backup_file(paths, scope, record);
    }
    let directory = paths.agent_cli_dir(scope);
    let _ = fs::remove_dir_all(directory);
    Ok(AgentTakeoverStatus::not_taken_over(&agent.id))
}

/// Inspect takeover state and detect drift.
pub fn agent_status(
    paths: &ProxyGatewayPaths,
    agent: &AgentManifest,
    gateway_running: bool,
    current_origin: Option<&str>,
) -> AgentTakeoverStatus {
    let manifest = match read_manifest(paths, agent.takeover_scope()) {
        Ok(manifest) => manifest,
        Err(error) => {
            let mut status = AgentTakeoverStatus::not_taken_over(&agent.id);
            status.state = AgentTakeoverState::RestoreUnavailable;
            status.message = Some(error);
            status.gateway_running = gateway_running;
            return status;
        }
    };
    let direct = manifest.as_ref().is_some_and(|manifest| manifest.direct);
    // A direct takeover talks to the upstream provider itself; the gateway
    // being stopped must never surface as `GatewayStopped`.
    let mut status =
        agent_status_from_manifest(paths, agent, manifest.as_ref(), gateway_running);
    // A direct takeover points at the upstream provider, so the gateway
    // address changing is irrelevant.
    if !direct
        && matches!(
            status.state,
            AgentTakeoverState::TakeoverApplied | AgentTakeoverState::GatewayStopped
        )
    {
        if let (Some(base), Some(current)) = (status.base_origin.as_deref(), current_origin) {
            if base.trim_end_matches('/') != current.trim_end_matches('/') {
                status.state = AgentTakeoverState::OutdatedOrigin;
                status.message = Some(
                    "The gateway address changed after takeover; re-engage the agent".to_string(),
                );
            }
        }
    }
    status
}

fn agent_status_from_manifest(
    paths: &ProxyGatewayPaths,
    agent: &AgentManifest,
    manifest: Option<&AgentProxyManifest>,
    gateway_running: bool,
) -> AgentTakeoverStatus {
    let Some(manifest) = manifest else {
        let mut status = AgentTakeoverStatus::not_taken_over(&agent.id);
        status.gateway_running = gateway_running;
        return status;
    };
    let mut files = Vec::new();
    let mut drifted = false;
    let mut backup_available = true;
    for record in &manifest.files {
        let path = PathBuf::from(&record.path);
        let backup_path = backup_dir(paths, agent.takeover_scope()).join(
            record
                .backup_rel_path
                .strip_prefix("backups/")
                .unwrap_or(record.backup_rel_path.as_str()),
        );
        let backup_exists = backup_path.is_file();
        backup_available &= backup_exists || record.created;
        let file_drifted = match read_file_if_exists(&path) {
            Ok(Some(bytes)) => {
                let text = String::from_utf8_lossy(&bytes);
                match parse_config(&record.format, &text) {
                    Ok(current) => record.expected.iter().any(|(field, expected)| {
                        get_json_dotted(&current, field) != Some(expected)
                    }) || record
                        .deleted_fields
                        .iter()
                        .any(|field| get_json_dotted(&current, field).is_some()),
                    Err(_) => true,
                }
            }
            Ok(None) => true,
            Err(_) => true,
        };
        drifted |= file_drifted;
        files.push(AgentTakeoverFileStatus {
            id: record.id.clone(),
            path: record.path.clone(),
            format: record.format.clone(),
            exists: path.is_file(),
            backup_available: backup_exists || record.created,
            drifted: file_drifted,
        });
    }
    let state = if drifted {
        AgentTakeoverState::Drifted
    } else if !backup_available {
        AgentTakeoverState::RestoreUnavailable
    } else if !gateway_running && !manifest.direct {
        AgentTakeoverState::GatewayStopped
    } else {
        AgentTakeoverState::TakeoverApplied
    };
    AgentTakeoverStatus {
        agent_id: agent.id.clone(),
        state,
        can_restore_direct: backup_available,
        direct: manifest.direct,
        gateway_running,
        base_origin: Some(manifest.base_origin.clone()),
        model: Some(manifest.model.clone()),
        files,
        message: None,
    }
}

/// Agent ids with an enabled gateway-routed takeover manifest. Used by the
/// gateway stop preflight, which must not depend on the plugin package still
/// loading. Direct takeovers are excluded: they do not depend on the local
/// gateway and must not keep it running.
pub fn blocking_agent_takeovers(paths: &ProxyGatewayPaths) -> Vec<String> {
    let directory = paths.root().join("agent-cli");
    let Ok(entries) = fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in entries.flatten() {
        let manifest_path = entry.path().join("manifest.json");
        let Ok(bytes) = fs::read(&manifest_path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<AgentProxyManifest>(&bytes) else {
            continue;
        };
        if manifest.enabled && !manifest.direct {
            ids.push(manifest.agent_id);
        }
    }
    ids.sort();
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::agent_rt::{manifest_from_agent_value};
    use serde_json::json;

    fn test_agent(root: &Path, home: &Path) -> AgentManifest {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("agent.js"), "export const agent = {}").unwrap();
        let value = json!({
            "id": "demo",
            "name": "Demo",
            "config": "~/.demo/config.json",
            "model": "model",
            "files": [
                { "id": "main", "path": "~/.demo/config.json", "format": "json", "primary": true },
                { "id": "legacy", "path": "~/.demo/legacy.json", "format": "json" }
            ]
        });
        manifest_from_agent_value(
            root,
            &root.join("agent.js"),
            &value,
            home,
            crate::plugins::agent_rt::AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .unwrap()
    }

    fn test_agent_with_connect(root: &Path, home: &Path) -> AgentManifest {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(
            root.join("agent.js"),
            r#"
export const agent = {};
export function connect({ gateway, model }) {
  return {
    files: {
      main: {
        set: {
          "gateway.url": gateway.url,
          "models.defaultModelId": model,
        },
        delete: ["models.list"],
      },
      legacy: { set: { "gateway.url": gateway.url } },
    },
  };
}
"#,
        )
        .unwrap();
        let value = json!({
            "id": "demo",
            "name": "Demo",
            "config": "~/.demo/config.json",
            "model": "model",
            "files": [
                { "id": "main", "path": "~/.demo/config.json", "format": "json", "primary": true },
                { "id": "legacy", "path": "~/.demo/legacy.json", "format": "json" }
            ]
        });
        manifest_from_agent_value(
            root,
            &root.join("agent.js"),
            &value,
            home,
            crate::plugins::agent_rt::AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .unwrap()
    }

    #[test]
    fn explicit_plugin_default_model_wins_over_host_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let agent = test_agent_with_options(
            &temp.path().join("package"),
            &home,
            json!([
                { "id": "main", "path": "~/.demo/config.json", "format": "json", "primary": true }
            ]),
            json!({ "model": "models.defaultModelId" }),
        );

        let patches = parse_projection_patches(
            &agent,
            Some(json!({
                "files": {
                    "main": {
                        "set": { "models.defaultModelId": "demo-model@effort-high" }
                    }
                }
            })),
            "demo-model",
        )
        .unwrap();
        assert_eq!(
            patches["main"].set["models.defaultModelId"],
            json!("demo-model@effort-high")
        );

        // Packages that do not write the model key keep the host fallback.
        let patches = parse_projection_patches(
            &agent,
            Some(json!({
                "files": {
                    "main": {
                        "set": { "gateway.url": "http://127.0.0.1:3425/agent/demo" }
                    }
                }
            })),
            "demo-model",
        )
        .unwrap();
        assert_eq!(
            patches["main"].set["models.defaultModelId"],
            json!("demo-model")
        );
        assert_eq!(
            patches["main"].set["gateway.url"],
            json!("http://127.0.0.1:3425/agent/demo")
        );
    }

    #[test]
    fn format_models_for_agent_forwards_the_default_model() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("package");
        let home = temp.path().join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("agent.js"),
            r#"
export const agent = {};
export function formatModels({ models, query, defaultModel }) {
  return { list: models, format: query.format, defaultModel };
}
"#,
        )
        .unwrap();
        let value = json!({
            "id": "demo",
            "name": "Demo",
            "config": "~/.demo/config.json",
        });
        let agent = manifest_from_agent_value(
            &root,
            &root.join("agent.js"),
            &value,
            &home,
            crate::plugins::agent_rt::AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .unwrap();

        let formatted = format_models_for_agent(
            &agent,
            &[json!({ "id": "m1" })],
            Some("format=antigravity"),
            Some("m1"),
        )
        .expect("formatModels runs")
        .expect("formatModels returns a value");
        assert_eq!(formatted["format"], "antigravity");
        assert_eq!(formatted["defaultModel"], "m1");
        assert_eq!(formatted["list"][0]["id"], "m1");

        // No default model still sends an explicit null so packages can tell
        // "unknown" from a stale value.
        let formatted = format_models_for_agent(&agent, &[], Some("format=antigravity"), None)
            .expect("formatModels runs without a default")
            .expect("formatModels returns a value");
        assert!(formatted["defaultModel"].is_null());

        let formatted = format_models_for_agent(&agent, &[], Some("format=antigravity"), Some("  "))
            .expect("formatModels runs with a blank default")
            .expect("formatModels returns a value");
        assert!(formatted["defaultModel"].is_null());
    }

    #[test]
    fn preview_applies_the_connect_patch_without_writing() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        let config_path = home.join(".demo/config.json");
        std::fs::write(
            &config_path,
            r#"{"gateway":{"enabled":false},"keep":1,"models":{"list":["a"]}}"#,
        )
        .unwrap();
        let before_bytes = std::fs::read(&config_path).unwrap();
        let before_modified = std::fs::metadata(&config_path).unwrap().modified().unwrap();
        let agent = test_agent_with_connect(&temp.path().join("package"), &home);

        let preview = preview_agent_config(
            &agent,
            Some(("http://127.0.0.1:3425", "demo-model", &[], None)),
            true,
        )
        .unwrap();

        assert_eq!(preview.len(), 2);
        assert_eq!(preview[0].file_id, "main");
        assert_eq!(preview[0].path, "~/.demo/config.json");
        assert!(preview[0].exists);
        let patched: Value = serde_json::from_str(&preview[0].content).unwrap();
        assert_eq!(
            patched["gateway"]["url"],
            "http://127.0.0.1:3425/agent/demo"
        );
        assert_eq!(patched["models"]["defaultModelId"], "demo-model");
        // The host-applied legacy `model` key matches a real takeover.
        assert_eq!(patched["model"], "demo-model");
        assert_eq!(patched["keep"], 1);
        assert!(patched["models"].get("list").is_none());
        let legacy: Value = serde_json::from_str(&preview[1].content).unwrap();
        assert_eq!(
            legacy["gateway"]["url"],
            "http://127.0.0.1:3425/agent/demo"
        );

        assert_eq!(std::fs::read(&config_path).unwrap(), before_bytes);
        assert_eq!(
            std::fs::metadata(&config_path)
                .unwrap()
                .modified()
                .unwrap(),
            before_modified
        );
        assert!(!home.join(".demo/legacy.json").exists());
    }

    #[test]
    fn preview_without_an_applied_provider_returns_current_contents() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        // Deliberately not valid JSON: without a provider the preview must not
        // parse or normalize anything.
        std::fs::write(home.join(".demo/config.json"), "{ not json").unwrap();
        let agent = test_agent_with_connect(&temp.path().join("package"), &home);

        let preview = preview_agent_config(&agent, None, false).unwrap();

        assert_eq!(preview.len(), 2);
        assert_eq!(preview[0].content, "{ not json");
        assert!(preview[0].exists);
        assert_eq!(preview[1].content, "");
        assert!(!preview[1].exists);
    }

    #[test]
    fn json_patch_preserves_unrelated_fields_and_deletes_keys() {
        let content = r#"{"gateway":{"enabled":false},"keep":1,"models":{"list":[1]}}"#;
        let mut patch = FilePatch::default();
        patch.set.insert("gateway.enabled".into(), json!(true));
        patch.set.insert("gateway.url".into(), json!("http://x"));
        patch.delete.insert("models.list".into());
        let output = apply_file_patch("json", content, &patch).unwrap();
        let value: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(value["gateway"]["enabled"], true);
        assert_eq!(value["gateway"]["url"], "http://x");
        assert_eq!(value["keep"], 1);
        assert!(value["models"].get("list").is_none());
    }

    #[test]
    fn toml_patch_keeps_comments_and_order() {
        let content = "# keep me\n[a]\nx = 1\n";
        let mut patch = FilePatch::default();
        patch.set.insert("a.y".into(), json!("v"));
        let output = apply_file_patch("toml", content, &patch).unwrap();
        assert!(output.contains("# keep me"));
        assert!(output.contains("y = \"v\""));
    }

    #[test]
    fn env_patch_preserves_comments_and_replaces_keys() {
        let content = "# top\nFOO=old\nBAR=1\n";
        let mut patch = FilePatch::default();
        patch.set.insert("FOO".into(), json!("new value"));
        patch.set.insert("BAZ".into(), json!("z"));
        let output = apply_file_patch("env", content, &patch).unwrap();
        assert!(output.contains("# top"));
        assert!(output.contains("FOO=\"new value\""));
        assert!(output.contains("BAR=1"));
        assert!(output.contains("BAZ=z"));
    }

    #[test]
    fn env_patch_rejects_newline_injection() {
        let mut key_injection = FilePatch::default();
        key_injection
            .set
            .insert("FOO\nBAR".to_string(), json!("value"));
        assert!(apply_file_patch("env", "A=1\n", &key_injection).is_err());

        let mut value_injection = FilePatch::default();
        value_injection
            .set
            .insert("FOO".to_string(), json!("one\nBAR=two"));
        assert!(apply_file_patch("env", "A=1\n", &value_injection).is_err());

        let mut carriage_return = FilePatch::default();
        carriage_return
            .set
            .insert("FOO".to_string(), json!("one\rBAR=two"));
        assert!(apply_file_patch("env", "A=1\n", &carriage_return).is_err());

        let mut delete_injection = FilePatch::default();
        delete_injection.delete.insert("FOO\nBAR".to_string());
        assert!(apply_file_patch("env", "A=1\n", &delete_injection).is_err());
    }

    #[test]
    fn takeover_and_restore_round_trip_preserves_app_fields() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(
            home.join(".demo/config.json"),
            r#"{"gateway":{"enabled":false},"appField":"keep","models":{"list":["a"]}}"#,
        )
        .unwrap();
        let root = temp.path().join("package");
        let agent = test_agent(&root, &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        let status = engage_agent(&paths, &agent, "http://127.0.0.1:3425", "demo-model", &[], None).unwrap();
        assert_eq!(status.state, AgentTakeoverState::TakeoverApplied);
        let patched: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".demo/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(patched["model"], "demo-model");
        assert_eq!(patched["appField"], "keep");
        // The app writes an unrelated field after takeover.
        let mut current = patched;
        current["later"] = json!("survives");
        std::fs::write(
            home.join(".demo/config.json"),
            serde_json::to_string(&current).unwrap(),
        )
        .unwrap();

        restore_agent(&paths, &agent).unwrap();
        let restored: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".demo/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(restored["gateway"]["enabled"], false);
        assert!(restored.get("model").is_none());
        assert_eq!(restored["appField"], "keep");
        assert_eq!(restored["later"], "survives");
        assert_eq!(restored["models"]["list"][0], "a");
    }

    #[test]
    fn has_active_takeover_tracks_enabled_manifests() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(home.join(".demo/config.json"), "{}").unwrap();
        let root = temp.path().join("package");
        let agent = test_agent(&root, &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        assert!(!has_active_takeover(&paths));

        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "demo-model", &[], None).unwrap();
        assert!(has_active_takeover(&paths));

        // A disabled manifest stays on disk for reference but is not active.
        let manifest_file = manifest_path(&paths, &agent.id);
        let mut manifest: AgentProxyManifest =
            serde_json::from_slice(&std::fs::read(&manifest_file).unwrap()).unwrap();
        manifest.enabled = false;
        std::fs::write(&manifest_file, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(!has_active_takeover(&paths));

        // Directories without a manifest are ignored.
        std::fs::create_dir_all(paths.root().join("agent-cli/stray")).unwrap();
        assert!(!has_active_takeover(&paths));

        restore_agent(&paths, &agent).unwrap();
        assert!(!has_active_takeover(&paths));
    }

    #[test]
    fn a_created_file_is_deleted_on_restore() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let root = temp.path().join("package");
        let agent = test_agent(&root, &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "m", &[], None).unwrap();
        assert!(home.join(".demo/config.json").is_file());
        restore_agent(&paths, &agent).unwrap();
        assert!(!home.join(".demo/config.json").exists());
    }

    #[test]
    fn a_second_takeover_reuses_the_first_backup() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(
            home.join(".demo/config.json"),
            r#"{"gateway":{"enabled":false},"keep":1}"#,
        )
        .unwrap();
        let root = temp.path().join("package");
        let agent = test_agent(&root, &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "one", &[], None).unwrap();
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "two", &[], None).unwrap();
        restore_agent(&paths, &agent).unwrap();
        let restored: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".demo/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(restored["keep"], 1);
        assert!(restored.get("model").is_none());
    }

    #[test]
    fn a_second_takeover_of_a_created_file_still_removes_it_on_restore() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let root = temp.path().join("package");
        let agent = test_agent(&root, &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "one", &[], None).unwrap();
        // The second engage finds the file it created itself; it must keep
        // remembering that the file did not exist before the takeover.
        engage_agent(&paths, &agent, "http://127.0.0.1:3426", "two", &[], None).unwrap();
        restore_agent(&paths, &agent).unwrap();
        assert!(!home.join(".demo/config.json").exists());
    }

    #[test]
    fn restore_recreates_a_file_deleted_after_takeover() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(
            home.join(".demo/config.json"),
            r#"{"gateway":{"enabled":false},"keep":1}"#,
        )
        .unwrap();
        let root = temp.path().join("package");
        let agent = test_agent(&root, &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "m", &[], None).unwrap();
        std::fs::remove_file(home.join(".demo/config.json")).unwrap();

        restore_agent(&paths, &agent).unwrap();
        let restored: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".demo/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(restored["gateway"]["enabled"], false);
        assert_eq!(restored["keep"], 1);
        assert!(restored.get("model").is_none());
    }

    #[test]
    fn a_magpie_flat_connect_result_lands_in_the_primary_file() {
        let known: BTreeSet<String> = ["main".to_string()].into_iter().collect();
        let patches = parse_connect_result(
            &json!({
                "gateway.url": "http://127.0.0.1:1/agent/demo/v1",
                "gateway.apiKey": "k",
                "models.default": "demo-model"
            }),
            "main",
            &known,
        )
        .unwrap();
        let patch = patches.get("main").unwrap();
        assert_eq!(
            patch.set.get("gateway.url").and_then(Value::as_str),
            Some("http://127.0.0.1:1/agent/demo/v1")
        );
        assert_eq!(
            patch.set.get("models.default").and_then(Value::as_str),
            Some("demo-model")
        );
    }

    #[test]
    fn connect_result_rejects_unknown_file_ids() {
        let known: BTreeSet<String> = ["main".to_string()].into_iter().collect();
        let error = parse_connect_result(
            &json!({ "files": { "ghost": { "a": 1 } } }),
            "main",
            &known,
        )
        .unwrap_err();
        assert!(error.contains("ghost"));
    }

    fn write_common_config_manifest(
        paths: &ProxyGatewayPaths,
        agent: &AgentManifest,
        file_id: &str,
        managed: &[&str],
        deleted: &[&str],
    ) {
        let primary = agent.primary_file().unwrap();
        let mut manifest = AgentProxyManifest::new(
            &agent.id,
            &agent.name,
            "http://127.0.0.1:3425",
            "demo-model",
        );
        manifest.files.push(AgentProxyFileRecord {
            id: file_id.to_string(),
            format: primary.format.clone(),
            path: primary.path.to_string_lossy().to_string(),
            existed: true,
            backup_rel_path: "backups/main.bak".to_string(),
            backup_sha256: None,
            backup_size: None,
            managed_fields: managed.iter().map(|path| path.to_string()).collect(),
            deleted_fields: deleted.iter().map(|path| path.to_string()).collect(),
            expected: BTreeMap::new(),
            created: false,
        });
        write_manifest(paths, &manifest).unwrap();
    }

    #[test]
    fn read_common_config_hides_managed_fields() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(
            home.join(".demo/config.json"),
            r#"{"gateway":{"url":"http://old","enabled":true},"models":{"list":["a"],"defaultModelId":"m"},"theme":"dark","other":1}"#,
        )
        .unwrap();
        let agent = test_agent(&temp.path().join("package"), &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        write_common_config_manifest(&paths, &agent, "main", &["gateway.url"], &["models.list"]);

        let config = read_common_config(&paths, &agent).unwrap();

        assert_eq!(config.file_id, "main");
        assert_eq!(config.path, "~/.demo/config.json");
        assert_eq!(config.format, "json");
        assert!(config.value["gateway"].get("url").is_none());
        assert!(config.value["models"].get("list").is_none());
        assert_eq!(config.value["gateway"]["enabled"], true);
        assert_eq!(config.value["models"]["defaultModelId"], "m");
        assert_eq!(config.value["theme"], "dark");
        assert_eq!(config.value["other"], 1);
    }

    #[test]
    fn save_common_config_keeps_managed_fields_and_applies_visible_edits() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        let config_path = home.join(".demo/config.json");
        std::fs::write(
            &config_path,
            r#"{"gateway":{"url":"http://old","enabled":true},"models":{"list":["a"],"defaultModelId":"m"},"theme":"dark","other":1}"#,
        )
        .unwrap();
        let agent = test_agent(&temp.path().join("package"), &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        write_common_config_manifest(&paths, &agent, "main", &["gateway.url"], &["models.list"]);

        save_common_config(
            &paths,
            &agent,
            &json!({
                "gateway": { "enabled": true },
                "models": { "defaultModelId": "m" },
                "theme": "light"
            }),
        )
        .unwrap();

        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        assert_eq!(raw["gateway"]["url"], "http://old");
        assert_eq!(raw["gateway"]["enabled"], true);
        assert_eq!(raw["models"]["defaultModelId"], "m");
        assert_eq!(raw["models"]["list"][0], "a");
        assert_eq!(raw["theme"], "light");
        assert!(raw.get("other").is_none());

        let reread = read_common_config(&paths, &agent).unwrap();
        assert_eq!(reread.value["theme"], "light");
        assert!(reread.value.get("other").is_none());
        assert!(reread.value["gateway"].get("url").is_none());
    }

    #[test]
    fn save_common_config_rejects_managed_paths() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        let config_path = home.join(".demo/config.json");
        std::fs::write(
            &config_path,
            r#"{"gateway":{"url":"http://old"},"theme":"dark"}"#,
        )
        .unwrap();
        let agent = test_agent(&temp.path().join("package"), &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        write_common_config_manifest(&paths, &agent, "main", &["gateway.url"], &[]);
        let before = std::fs::read(&config_path).unwrap();

        let error = save_common_config(
            &paths,
            &agent,
            &json!({ "gateway": { "url": "http://new" } }),
        )
        .unwrap_err();
        assert!(error.contains("gateway.url"));
        assert_eq!(std::fs::read(&config_path).unwrap(), before);

        let error =
            save_common_config(&paths, &agent, &json!({ "gateway": "oops" })).unwrap_err();
        assert!(error.contains("gateway"));
        assert_eq!(std::fs::read(&config_path).unwrap(), before);
    }

    #[test]
    fn save_common_config_rejects_keys_that_look_like_dotted_paths() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        let config_path = home.join(".demo/config.json");
        std::fs::write(&config_path, r#"{"theme":"dark"}"#).unwrap();
        let agent = test_agent(&temp.path().join("package"), &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        let before = std::fs::read(&config_path).unwrap();

        // A submitted key containing `.` would be split into nested segments.
        let error =
            save_common_config(&paths, &agent, &json!({ "a.b": 1 })).unwrap_err();
        assert!(error.contains("a.b"));
        assert_eq!(std::fs::read(&config_path).unwrap(), before);

        // The same key already on disk must block a save as well.
        std::fs::write(&config_path, r#"{"a.b":1,"theme":"dark"}"#).unwrap();
        let before = std::fs::read(&config_path).unwrap();
        let error =
            save_common_config(&paths, &agent, &json!({ "theme": "light" })).unwrap_err();
        assert!(error.contains("a.b"));
        assert_eq!(std::fs::read(&config_path).unwrap(), before);
    }

    #[test]
    fn read_common_config_without_a_manifest_returns_the_whole_file() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(
            home.join(".demo/config.json"),
            r#"{"gateway":{"url":"http://old"},"theme":"dark"}"#,
        )
        .unwrap();
        let agent = test_agent(&temp.path().join("package"), &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));

        let config = read_common_config(&paths, &agent).unwrap();

        assert_eq!(config.value["gateway"]["url"], "http://old");
        assert_eq!(config.value["theme"], "dark");
    }

    fn test_agent_with_options(
        root: &Path,
        home: &Path,
        files: Value,
        extra: Value,
    ) -> AgentManifest {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("agent.js"), "export const agent = {}").unwrap();
        let mut value = json!({
            "id": "demo",
            "name": "Demo",
            "config": "~/.demo/config.json",
            "model": "model",
            "files": files,
        });
        if let (Some(target), Some(source)) = (value.as_object_mut(), extra.as_object()) {
            for (key, item) in source {
                target.insert(key.clone(), item.clone());
            }
        }
        manifest_from_agent_value(
            root,
            &root.join("agent.js"),
            &value,
            home,
            crate::plugins::agent_rt::AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .unwrap()
    }

    #[test]
    fn connect_receives_the_real_model_catalog_and_provider_fields() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(home.join(".demo/config.json"), "{}").unwrap();
        let root = temp.path().join("package");
        let agent = test_agent(&root, &home);
        // `test_agent` installs a stub module; rewrite it with the projection
        // the sandbox reads at call time.
        std::fs::write(
            root.join("agent.js"),
            r#"
export const agent = {};
export function connect({ models, provider }) {
  return {
    set: {
      "models.count": (models || []).length,
      "models.first": ((models || [])[0] || {}).id || "",
      "provider.name": (provider || {}).name || "",
    },
  };
}
"#,
        )
        .unwrap();
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        let models = vec![
            json!({ "id": "m1", "name": "M1" }),
            json!({ "id": "m2", "name": "M2" }),
        ];
        let provider = json!({ "name": "Channel", "baseUrl": "https://example.com/v1" });
        engage_agent(
            &paths,
            &agent,
            "http://127.0.0.1:3425",
            "m1",
            &models,
            Some(&provider),
        )
        .unwrap();
        let patched: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".demo/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(patched["models"]["count"], 2);
        assert_eq!(patched["models"]["first"], "m1");
        assert_eq!(patched["provider"]["name"], "Channel");
    }

    #[test]
    fn project_direct_writes_the_provider_endpoint_without_a_gateway_address() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(home.join(".demo/config.json"), r#"{"keep":1}"#).unwrap();
        let root = temp.path().join("package");
        let agent = test_agent_with_options(
            &root,
            &home,
            json!([
                { "id": "main", "path": "~/.demo/config.json", "format": "json", "primary": true }
            ]),
            json!({ "providers": { "mode": "single_active" } }),
        );
        // `test_agent_with_options` installs a stub module; rewrite it with
        // the projection the sandbox reads at call time.
        std::fs::write(
            root.join("agent.js"),
            r#"
export const agent = {};
export function projectDirect({ provider, model, models }) {
  return {
    set: {
      "provider.baseUrl": provider.baseUrl,
      "provider.model": model,
      "provider.modelCount": (models || []).length,
    },
  };
}
"#,
        )
        .unwrap();
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        let provider = json!({ "name": "Direct", "baseUrl": "https://api.example.com/v1" });
        let models = vec![json!({ "id": "m1" }), json!({ "id": "m2" })];
        let status =
            apply_direct_agent(&paths, &agent, &provider, "m1", &models).unwrap();
        assert_eq!(status.state, AgentTakeoverState::TakeoverApplied);

        let patched: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".demo/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(patched["provider"]["baseUrl"], "https://api.example.com/v1");
        assert_eq!(patched["provider"]["model"], "m1");
        assert_eq!(patched["provider"]["modelCount"], 2);
        assert_eq!(patched["keep"], 1);
        assert!(patched.get("gateway").is_none());

        // The gateway address changing is irrelevant in direct mode.
        let status = agent_status(&paths, &agent, true, Some("http://127.0.0.1:9999"));
        assert_eq!(status.state, AgentTakeoverState::TakeoverApplied);
        restore_agent(&paths, &agent).unwrap();
        let restored: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".demo/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(restored["keep"], 1);
        // Restore reverses managed fields patch-by-patch; the container the
        // direct projection created stays behind as an empty object, matching
        // what the gateway projection already does for fresh nested keys.
        assert!(restored["provider"].as_object().unwrap().is_empty());
    }

    #[test]
    fn agents_sharing_a_takeover_scope_share_the_manifest_and_restore() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(home.join(".demo/config.json"), r#"{"keep":1}"#).unwrap();
        let root = temp.path().join("package");
        let agent_a = test_agent(&root, &home);
        let mut agent_b = test_agent_with_options(
            &root,
            &home,
            json!([
                { "id": "main", "path": "~/.demo/config.json", "format": "json", "primary": true }
            ]),
            json!({ "storage": { "takeoverScope": "demo" } }),
        );
        // Same id is rejected as a duplicate; give B its own id but the shared
        // takeover scope and the same files.
        agent_b.id = "demo_sibling".to_string();
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));

        engage_agent(&paths, &agent_a, "http://127.0.0.1:3425", "m", &[], None).unwrap();
        // B sees A's takeover through the shared scope.
        let status = agent_status(&paths, &agent_b, true, Some("http://127.0.0.1:3425"));
        assert_eq!(status.state, AgentTakeoverState::TakeoverApplied);
        // Restoring through either agent restores the one shared config.
        restore_agent(&paths, &agent_b).unwrap();
        let restored: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".demo/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(restored, json!({ "keep": 1 }));
        assert_eq!(
            agent_status(&paths, &agent_a, true, Some("http://127.0.0.1:3425")).state,
            AgentTakeoverState::NotTakenOver
        );
    }

    #[test]
    fn a_shared_takeover_scope_keeps_sibling_records_through_re_engage_and_restores_all() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(
            home.join(".demo/config.json"),
            r#"{"keep":1,"models":{"list":["a"]}}"#,
        )
        .unwrap();
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));

        // A (the desktop package) patches `main` and creates `legacy`.
        let agent_a = test_agent_with_connect(&temp.path().join("package-a"), &home);
        engage_agent(&paths, &agent_a, "http://127.0.0.1:3425", "m", &[], None).unwrap();
        assert!(home.join(".demo/legacy.json").is_file());

        // B (the CLI package) shares the takeover scope but only patches
        // `main`. Re-engaging must keep A's `legacy` record.
        let package_b = temp.path().join("package-b");
        let mut agent_b = test_agent_with_options(
            &package_b,
            &home,
            json!([
                { "id": "main", "path": "~/.demo/config.json", "format": "json", "primary": true }
            ]),
            json!({ "storage": { "takeoverScope": "demo" } }),
        );
        agent_b.id = "demo_sibling".to_string();
        std::fs::write(
            package_b.join("agent.js"),
            r#"
export const agent = {};
export function connect({ gateway, model }) {
  return {
    files: {
      main: { set: { "gateway.url": gateway.url, "models.defaultModelId": model } },
    },
  };
}
"#,
        )
        .unwrap();

        // The narrower package can read the shared manifest and restore it
        // even though it does not declare `legacy` itself.
        let status_b = agent_status(&paths, &agent_b, true, Some("http://127.0.0.1:3425"));
        assert_eq!(status_b.state, AgentTakeoverState::TakeoverApplied);
        assert!(status_b.can_restore_direct);
        assert!(status_b.files.iter().any(|file| file.id == "legacy"));

        engage_agent(&paths, &agent_b, "http://127.0.0.1:3425", "m", &[], None).unwrap();

        let manifest: AgentProxyManifest =
            serde_json::from_slice(&std::fs::read(manifest_path(&paths, "demo")).unwrap()).unwrap();
        assert!(manifest.files.iter().any(|record| record.id == "main"));
        assert!(
            manifest.files.iter().any(|record| record.id == "legacy"),
            "re-engaging through the narrower package must keep the sibling record"
        );

        // Restoring through B must still undo every record in the shared
        // manifest, including the file B never declared.
        restore_agent(&paths, &agent_b).unwrap();
        assert!(!home.join(".demo/legacy.json").exists());
        let restored: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".demo/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(restored["keep"], 1);
        assert_eq!(restored["models"]["list"][0], "a");
        assert!(restored.get("model").is_none());
        assert!(restored.get("gateway").is_none() || restored["gateway"] == json!({}));
        assert!(!has_active_takeover(&paths));
    }

    #[test]
    fn a_failed_first_apply_reuses_the_original_backup_on_retry() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        let main_path = home.join(".demo/a.json");
        let second_path = home.join(".demo/z.json");
        std::fs::write(&main_path, r#"{"keep":1}"#).unwrap();
        std::fs::write(&second_path, "{}").unwrap();
        let original_main = std::fs::read(&main_path).unwrap();

        let root = temp.path().join("package");
        let agent = test_agent_with_options(
            &root,
            &home,
            json!([
                { "id": "main", "path": "~/.demo/a.json", "format": "json", "primary": true },
                { "id": "second", "path": "~/.demo/z.json", "format": "json" }
            ]),
            json!({}),
        );
        std::fs::write(
            root.join("agent.js"),
            r#"
export const agent = {};
export function connect({ model }) {
  return { files: {
    main: { set: { "model": model } },
    second: { set: { "second..model": model } },
  } };
}
"#,
        )
        .unwrap();
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));

        // The first apply writes `main` and then fails on `second`'s invalid
        // dotted field path (the projection itself still reads fine).
        assert!(
            engage_agent(&paths, &agent, "http://127.0.0.1:3425", "one", &[], None).is_err()
        );
        let backup = paths.agent_cli_dir("demo").join("backups/main.bak");
        assert_eq!(std::fs::read(&backup).unwrap(), original_main);
        let patched_main: Value =
            serde_json::from_slice(&std::fs::read(&main_path).unwrap()).unwrap();
        assert_eq!(patched_main["model"], "one");
        // No manifest was persisted, so the retry has no record to reuse.
        assert!(!manifest_path(&paths, "demo").is_file());

        // Retrying with a valid sibling patch must reuse the original backup,
        // never re-capture the already-patched file as the "original".
        std::fs::write(
            root.join("agent.js"),
            r#"
export const agent = {};
export function connect({ model }) {
  return { files: {
    main: { set: { "model": model } },
    second: { set: { "second.model": model } },
  } };
}
"#,
        )
        .unwrap();
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "two", &[], None).unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), original_main);

        restore_agent(&paths, &agent).unwrap();
        let restored: Value =
            serde_json::from_slice(&std::fs::read(&main_path).unwrap()).unwrap();
        assert_eq!(restored, json!({ "keep": 1 }));
    }

    #[test]
    fn a_failed_restore_keeps_backups_and_retries_successfully() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        let main_path = home.join(".demo/a.json");
        let second_path = home.join(".demo/z.json");
        std::fs::write(&main_path, r#"{"keep":1}"#).unwrap();
        std::fs::write(&second_path, r#"{"keep":2}"#).unwrap();

        let root = temp.path().join("package");
        let agent = test_agent_with_options(
            &root,
            &home,
            json!([
                { "id": "main", "path": "~/.demo/a.json", "format": "json", "primary": true },
                { "id": "second", "path": "~/.demo/z.json", "format": "json" }
            ]),
            json!({}),
        );
        std::fs::write(
            root.join("agent.js"),
            r#"
export const agent = {};
export function connect({ model }) {
  return { files: {
    main: { set: { "model": model } },
    second: { set: { "second.model": model } },
  } };
}
"#,
        )
        .unwrap();
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "one", &[], None).unwrap();

        // Break the second file so restore fails after restoring `main`.
        std::fs::write(&second_path, "{ broken").unwrap();
        assert!(restore_agent(&paths, &agent).is_err());
        assert!(
            paths.agent_cli_dir("demo").join("backups/main.bak").is_file(),
            "phase 1 must keep every backup"
        );
        assert!(
            manifest_path(&paths, "demo").is_file(),
            "phase 2 must not run after a phase 1 failure"
        );

        std::fs::write(&second_path, "{}").unwrap();
        restore_agent(&paths, &agent).unwrap();
        let restored_main: Value =
            serde_json::from_slice(&std::fs::read(&main_path).unwrap()).unwrap();
        assert_eq!(restored_main, json!({ "keep": 1 }));
        assert!(!paths.agent_cli_dir("demo").join("backups/main.bak").exists());
        assert!(!manifest_path(&paths, "demo").exists());
    }

    #[test]
    fn shared_scope_siblings_are_projected_together_on_apply_and_reengage() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::create_dir_all(home.join(".antigravity")).unwrap();
        std::fs::write(home.join(".demo/config.json"), "{}").unwrap();
        std::fs::write(home.join(".antigravity/settings.json"), "{}").unwrap();
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));

        // App-like sibling: patches `main` and `legacy`.
        let app_root = temp.path().join("package-app");
        let app = test_agent_with_options(
            &app_root,
            &home,
            json!([
                { "id": "main", "path": "~/.demo/config.json", "format": "json", "primary": true },
                { "id": "legacy", "path": "~/.antigravity/settings.json", "format": "json" }
            ]),
            json!({ "storage": { "takeoverScope": "shared" } }),
        );
        std::fs::write(
            app_root.join("agent.js"),
            r#"
export const agent = {};
export function projectGateway({ model }) {
  return { files: {
    main: { set: { "main.model": model } },
    legacy: { set: { "legacy.model": model } },
  } };
}
"#,
        )
        .unwrap();

        // CLI-like caller: patches only `main`.
        let cli_root = temp.path().join("package-cli");
        let mut cli = test_agent_with_options(
            &cli_root,
            &home,
            json!([
                { "id": "main", "path": "~/.demo/config.json", "format": "json", "primary": true }
            ]),
            json!({ "storage": { "takeoverScope": "shared" } }),
        );
        cli.id = "demo_cli".to_string();
        std::fs::write(
            cli_root.join("agent.js"),
            r#"
export const agent = {};
export function projectGateway({ model }) {
  return { files: { main: { set: { "main.model": model } } } };
}
"#,
        )
        .unwrap();

        let siblings = std::slice::from_ref(&app);
        engage_shared_agents(
            &paths,
            &cli,
            siblings,
            true,
            Some("http://127.0.0.1:3425"),
            "m1",
            &[],
            None,
        )
        .unwrap();
        let main: Value =
            serde_json::from_slice(&std::fs::read(home.join(".demo/config.json")).unwrap())
                .unwrap();
        let legacy: Value =
            serde_json::from_slice(&std::fs::read(home.join(".antigravity/settings.json")).unwrap())
                .unwrap();
        assert_eq!(main["main"]["model"], "m1");
        assert_eq!(legacy["legacy"]["model"], "m1");

        // A model save through the narrower caller re-engages the shared
        // manifest, so the sibling's legacy file follows too.
        engage_shared_agents(
            &paths,
            &cli,
            siblings,
            true,
            Some("http://127.0.0.1:3425"),
            "m2",
            &[],
            None,
        )
        .unwrap();
        let legacy: Value =
            serde_json::from_slice(&std::fs::read(home.join(".antigravity/settings.json")).unwrap())
                .unwrap();
        assert_eq!(legacy["legacy"]["model"], "m2");
        let manifest: AgentProxyManifest =
            serde_json::from_slice(&std::fs::read(manifest_path(&paths, "shared")).unwrap())
                .unwrap();
        assert!(manifest.files.iter().any(|record| record.id == "legacy"));
    }

    fn test_config_agent(
        root: &Path,
        home: &Path,
        path: &str,
        format: &str,
    ) -> AgentManifest {
        test_agent_with_options(
            root,
            home,
            json!([{ "id": "main", "path": path, "format": format, "primary": true }]),
            json!({}),
        )
    }

    #[test]
    fn common_config_supports_toml_and_keeps_comments_and_managed_fields() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        let config_path = home.join(".demo/config.toml");
        std::fs::write(
            &config_path,
            "# keep me\n[gateway]\nurl = \"http://old\"\nenabled = true\n\n[models]\ndefault = \"m\"\ntheme = \"dark\"\n",
        )
        .unwrap();
        let root = temp.path().join("package");
        let agent = test_config_agent(&root, &home, "~/.demo/config.toml", "toml");
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        write_common_config_manifest(&paths, &agent, "main", &["gateway.url"], &[]);

        let config = read_common_config(&paths, &agent).unwrap();
        assert_eq!(config.format, "toml");
        assert!(config.value["gateway"].get("url").is_none());
        assert_eq!(config.value["gateway"]["enabled"], true);
        assert_eq!(config.value["models"]["theme"], "dark");

        save_common_config(
            &paths,
            &agent,
            &json!({
                "gateway": { "enabled": false },
                "models": { "default": "m", "theme": "light" }
            }),
        )
        .unwrap();
        let raw = std::fs::read_to_string(&config_path).unwrap();
        assert!(raw.contains("# keep me"), "TOML comments must survive");
        assert!(raw.contains("url = \"http://old\""), "managed URL must survive");
        assert!(raw.contains("theme = \"light\""));
        assert!(raw.contains("enabled = false"));

        let error = save_common_config(&paths, &agent, &json!({ "gateway": { "url": "http://new" } }))
            .unwrap_err();
        assert!(error.contains("gateway.url"));

        let yaml_path = home.join(".demo/config.yaml");
        std::fs::write(
            &yaml_path,
            "gateway:\n  url: http://old\n  enabled: true\nmodels:\n  theme: dark\n",
        )
        .unwrap();
        let yaml_agent = test_config_agent(
            &temp.path().join("yaml-package"),
            &home,
            "~/.demo/config.yaml",
            "yaml",
        );
        write_common_config_manifest(&paths, &yaml_agent, "main", &["gateway.url"], &[]);
        let config = read_common_config(&paths, &yaml_agent).unwrap();
        assert!(config.value["gateway"].get("url").is_none());
        save_common_config(
            &paths,
            &yaml_agent,
            &json!({ "gateway": { "enabled": true }, "models": { "theme": "light" } }),
        )
        .unwrap();
        let raw = std::fs::read_to_string(&yaml_path).unwrap();
        assert!(raw.contains("url: http://old"));
        assert!(raw.contains("theme: light"));
        assert!(save_common_config(
            &paths,
            &yaml_agent,
            &json!({ "gateway": { "url": "http://new" } }),
        )
        .is_err());
    }

    /// A `single_active` package can project either through the gateway or
    /// straight to the provider. Both projections write overlapping fields with
    /// opposite presence, so this exercises the mode switch end to end.
    fn test_agent_supporting_both_modes(root: &Path, home: &Path) -> AgentManifest {
        let agent = test_agent_with_options(
            root,
            home,
            json!([
                { "id": "main", "path": "~/.demo/config.json", "format": "json", "primary": true }
            ]),
            json!({ "providers": { "mode": "single_active" } }),
        );
        std::fs::write(
            root.join("agent.js"),
            r#"
export const agent = {};
export function projectGateway({ gateway, model }) {
  return { files: {
    main: {
      set: {
        "gateway.url": gateway.url,
        "gateway.apiKey": gateway.key,
        "models.listSource": `${gateway.v1}/models?format=demo`,
        "models.defaultModelId": model,
      },
      delete: ["models.list"],
    },
  } };
}
export function projectDirect({ provider, model, models }) {
  const list = (models && models.length ? models : [{ id: model, name: model }]).map((entry) => ({
    modelId: entry.id,
    displayName: entry.name || entry.id,
  }));
  return { files: {
    main: {
      set: {
        "gateway.url": provider.baseUrl,
        "gateway.apiKey": provider.apiKey || "",
        "models.list": list,
        "models.defaultModelId": model,
      },
      delete: ["models.listSource"],
    },
  } };
}
"#,
        )
        .unwrap();
        agent
    }

    #[test]
    fn direct_takeover_does_not_block_gateway_stop_or_report_gateway_stopped() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(home.join(".demo/config.json"), r#"{"keep":1}"#).unwrap();
        let agent = test_agent_supporting_both_modes(&temp.path().join("package"), &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        let provider = json!({ "baseUrl": "https://api.example.com/v1", "apiKey": "sk-test" });

        apply_direct_agent(&paths, &agent, &provider, "m1", &[json!({ "id": "m1" })]).unwrap();

        // A direct takeover is invisible to the gateway stop preflight and
        // stays `TakeoverApplied` even when the gateway is stopped.
        assert!(!has_active_takeover(&paths));
        assert!(blocking_agent_takeovers(&paths).is_empty());
        let status = agent_status(&paths, &agent, false, Some("http://127.0.0.1:9999"));
        assert_eq!(status.state, AgentTakeoverState::TakeoverApplied);
        assert!(status.direct);
        assert!(!status.gateway_running);
        assert!(!status.blocks_gateway_stop());

        // Gateway mode is the opposite: it blocks the stop until restored.
        engage_agent(
            &paths,
            &agent,
            "http://127.0.0.1:3425",
            "m1",
            &[],
            Some(&provider),
        )
        .unwrap();
        assert_eq!(blocking_agent_takeovers(&paths), vec![agent.id.clone()]);
        let stopped = agent_status(&paths, &agent, false, None);
        assert_eq!(stopped.state, AgentTakeoverState::GatewayStopped);
        assert!(!stopped.direct);
        assert!(stopped.blocks_gateway_stop());
    }

    #[test]
    fn switching_between_direct_and_gateway_projections_does_not_report_drift_and_restores_once() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        let original = json!({
            "keep": 1,
            "models": { "list": ["official"] },
        });
        let config_path = home.join(".demo/config.json");
        std::fs::write(&config_path, serde_json::to_vec(&original).unwrap()).unwrap();
        let original_bytes = std::fs::read(&config_path).unwrap();
        let agent = test_agent_supporting_both_modes(&temp.path().join("package"), &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        let provider = json!({ "baseUrl": "https://api.example.com/v1", "apiKey": "sk-test" });
        let models = vec![json!({ "id": "m1", "name": "M1" })];

        // Direct: writes the upstream endpoint, an inline model list, and
        // removes the gateway list source.
        apply_direct_agent(&paths, &agent, &provider, "m1", &models).unwrap();
        let direct: Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        assert_eq!(direct["gateway"]["url"], "https://api.example.com/v1");
        assert_eq!(direct["models"]["list"][0]["modelId"], "m1");
        assert!(direct["models"].get("listSource").is_none());

        // Gateway: writes the gateway list source and removes the inline list.
        engage_agent(
            &paths,
            &agent,
            "http://127.0.0.1:3425",
            "m1",
            &[],
            Some(&provider),
        )
        .unwrap();
        let gateway_status = agent_status(&paths, &agent, true, Some("http://127.0.0.1:3425"));
        assert_eq!(gateway_status.state, AgentTakeoverState::TakeoverApplied);
        assert!(!gateway_status.direct);

        // Back to direct: `models.listSource` is set again, so the drift
        // contract must describe only the current projection.
        apply_direct_agent(&paths, &agent, &provider, "m2", &models).unwrap();
        let direct_again =
            agent_status(&paths, &agent, true, Some("http://127.0.0.1:3425"));
        assert_eq!(direct_again.state, AgentTakeoverState::TakeoverApplied);
        assert!(direct_again.direct);
        assert!(!has_active_takeover(&paths));

        // Every switch reused the very first backup of the official config.
        assert_eq!(
            std::fs::read(paths.agent_cli_dir("demo").join("backups/main.bak")).unwrap(),
            original_bytes
        );

        // The direct preview uses `projectDirect`, not the gateway projection.
        let preview = preview_agent_config(
            &agent,
            Some(("http://127.0.0.1:3425", "m2", &models, Some(&provider))),
            false,
        )
        .unwrap();
        let previewed: Value = serde_json::from_str(&preview[0].content).unwrap();
        assert_eq!(
            previewed["gateway"]["url"],
            "https://api.example.com/v1"
        );
        assert!(previewed["models"].get("listSource").is_none());

        restore_agent(&paths, &agent).unwrap();
        let restored: Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        assert_eq!(restored["keep"], 1);
        assert_eq!(restored["models"]["list"][0], "official");
        assert!(restored["models"].get("listSource").is_none());
        assert!(restored["models"].get("defaultModelId").is_none());
        assert!(restored.get("gateway").is_none()
            || restored["gateway"] == json!({}));
    }

    #[test]
    fn status_reports_drift() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(home.join(".demo/config.json"), r#"{"keep":1}"#).unwrap();
        let root = temp.path().join("package");
        let agent = test_agent(&root, &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "m", &[], None).unwrap();
        let mut current: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".demo/config.json")).unwrap(),
        )
        .unwrap();
        current["model"] = json!("someone-else");
        std::fs::write(
            home.join(".demo/config.json"),
            serde_json::to_string(&current).unwrap(),
        )
        .unwrap();
        let status = agent_status(&paths, &agent, true, Some("http://127.0.0.1:3425"));
        assert_eq!(status.state, AgentTakeoverState::Drifted);
    }
}
