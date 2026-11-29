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
            created_at: now.clone(),
            updated_at: now,
            files: Vec::new(),
        }
    }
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
            base_origin: None,
            model: None,
            files: Vec::new(),
            message: None,
        }
    }

    pub fn blocks_gateway_stop(&self) -> bool {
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

#[derive(Clone, Debug, Default, PartialEq)]
struct FilePatch {
    set: BTreeMap<String, Value>,
    delete: BTreeSet<String>,
}

/// Runtime metadata the gateway needs without parsing the agent package.
pub fn manifest_runtime_metadata(
    paths: &ProxyGatewayPaths,
    agent_id: &str,
) -> Option<(Option<String>, bool)> {
    let manifest = read_manifest(paths, agent_id).ok().flatten()?;
    Some((manifest.usage_group, manifest.supports_failover))
}

pub fn manifest_path(paths: &ProxyGatewayPaths, agent_id: &str) -> PathBuf {
    paths.agent_cli_dir(agent_id).join("manifest.json")
}

fn backup_dir(paths: &ProxyGatewayPaths, agent_id: &str) -> PathBuf {
    paths.agent_cli_dir(agent_id).join("backups")
}

fn read_manifest(
    paths: &ProxyGatewayPaths,
    agent_id: &str,
) -> Result<Option<AgentProxyManifest>, String> {
    let path = manifest_path(paths, agent_id);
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
    let path = manifest_path(paths, &manifest.agent_id);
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
        "env" => Ok(apply_env_patch(content, patch)),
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
    agent_id: &str,
    file: &AgentFileSpec,
    content: &[u8],
) -> Result<(String, String, u64), String> {
    let directory = backup_dir(paths, agent_id);
    fs::create_dir_all(&directory)
        .map_err(|error| format!("Failed to create '{}': {error}", directory.display()))?;
    let relative = format!("{}.bak", file.id);
    let path = directory.join(&relative);
    fs::write(&path, content)
        .map_err(|error| format!("Failed to back up '{}': {error}", path.display()))?;
    Ok((
        format!("backups/{relative}"),
        sha256_hex(content),
        content.len() as u64,
    ))
}

fn remove_backup_file(paths: &ProxyGatewayPaths, agent_id: &str, record: &AgentProxyFileRecord) {
    let relative = record
        .backup_rel_path
        .strip_prefix("backups/")
        .unwrap_or(record.backup_rel_path.as_str());
    let _ = fs::remove_file(backup_dir(paths, agent_id).join(relative));
}

fn restore_backup_bytes(
    paths: &ProxyGatewayPaths,
    agent_id: &str,
    record: &AgentProxyFileRecord,
) -> Result<Vec<u8>, String> {
    let relative = record
        .backup_rel_path
        .strip_prefix("backups/")
        .ok_or_else(|| "Invalid agent backup path".to_string())?;
    let path = backup_dir(paths, agent_id).join(relative);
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

/// Run the optional `formatModels({ models, query })` export.
pub fn format_models_for_agent(
    agent: &AgentManifest,
    models: &[Value],
    query: Option<&str>,
) -> Result<Option<Value>, String> {
    let input = serde_json::json!({
        "models": models,
        "query": query
            .map(parse_query_string)
            .unwrap_or_else(|| Value::Object(Map::new())),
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

/// Take over an agent CLI.
///
/// `gateway_origin` is the gateway root (for example
/// `http://127.0.0.1:3425`). The agent endpoint root is
/// `<origin>/agent/<id>` and its OpenAI-compatible base is `<root>/v1`.
pub fn engage_agent(
    paths: &ProxyGatewayPaths,
    agent: &AgentManifest,
    gateway_origin: &str,
    model: &str,
) -> Result<AgentTakeoverStatus, String> {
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
    let base_files = base_files_for_connect(agent)?;
    let primary = agent
        .primary_file()
        .ok_or_else(|| "The agent declares no config file".to_string())?;
    let input = serde_json::json!({
        "gateway": {
            "url": endpoint_root,
            "v1": gateway_v1,
            "key": api_key,
        },
        "model": format!("{}{}", agent.prefix, model),
        "models": [],
        "config": base_files
            .get(primary.id.as_str())
            .and_then(|entry| entry.get("config"))
            .cloned()
            .unwrap_or(Value::Null),
        "base": { "files": base_files },
        "agent": {
            "id": agent.id,
            "name": agent.name,
            "config": primary.display_path,
        },
    });
    let connected = sandbox::call_connect(&agent.entry, &input)
        .map_err(|error| format!("{CONNECT_FAILED_MESSAGE}: {error}"))?;
    let known: BTreeSet<String> = agent.files.iter().map(|file| file.id.clone()).collect();
    let mut patches = match connected {
        Some(value) => parse_connect_result(&value, &primary.id, &known)?,
        None => BTreeMap::new(),
    };

    // The legacy `agent.model` field is written by the host, matching Magpie.
    if let Some(model_key) = &agent.model_key {
        let patch = patches.entry(primary.id.clone()).or_default();
        patch
            .set
            .insert(model_key.clone(), Value::String(format!("{}{}", agent.prefix, model)));
    }
    if patches.is_empty() {
        return Err("The agent plugin did not declare any field to write".to_string());
    }

    let existing = read_manifest(paths, &agent.id)?;
    let mut manifest = existing
        .filter(|manifest| manifest.enabled)
        .unwrap_or_else(|| {
            AgentProxyManifest::new(&agent.id, &agent.name, gateway_origin, model)
        });
    manifest.agent_name = agent.name.clone();
    manifest.base_origin = gateway_origin.to_string();
    manifest.model = model.to_string();
    manifest.usage_group = agent.gateway.usage_group.clone();
    manifest.supports_failover = agent.ui.supports_failover;
    manifest.updated_at = Utc::now().to_rfc3339();

    let previous_records: BTreeMap<String, AgentProxyFileRecord> = manifest
        .files
        .iter()
        .map(|record| (record.id.clone(), record.clone()))
        .collect();
    let mut next_records: Vec<AgentProxyFileRecord> = Vec::new();

    for file in &agent.files {
        let Some(patch) = patches.get(&file.id) else {
            continue;
        };
        if patch.set.is_empty() && patch.delete.is_empty() {
            continue;
        }
        crate::plugins::agent_rt::validate_writable_path(&file.path, &agent.home)?;
        let original = read_file_if_exists(&file.path)?;
        let previous = previous_records.get(&file.id);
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
        let next_text = apply_file_patch(&file.format, &current_text, patch)?;

        let (backup_rel_path, backup_sha256, backup_size) = match previous {
            Some(previous) => {
                let path = backup_dir(paths, &agent.id).join(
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
                let (rel, sha, size) = backup_one(paths, &agent.id, file, &bytes)?;
                (rel, Some(sha), Some(size))
            }
        };

        atomic_write(&file.path, &next_text)?;

        let mut expected = BTreeMap::new();
        for (path, value) in &patch.set {
            if !value.is_null() {
                expected.insert(path.clone(), value.clone());
            }
        }
        let mut managed_fields: Vec<String> = previous
            .map(|previous| previous.managed_fields.clone())
            .unwrap_or_default();
        managed_fields.extend(patch.set.keys().cloned());
        for path in &patch.delete {
            if !managed_fields.contains(path) {
                managed_fields.push(path.clone());
            }
        }
        managed_fields.sort();
        managed_fields.dedup();
        let mut deleted_fields: Vec<String> = previous
            .map(|previous| previous.deleted_fields.clone())
            .unwrap_or_default();
        deleted_fields.extend(patch.delete.iter().cloned());
        deleted_fields.sort();
        deleted_fields.dedup();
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

    if next_records.is_empty() {
        return Err("The agent plugin produced no file changes".to_string());
    }
    manifest.files = next_records;
    write_manifest(paths, &manifest)?;
    Ok(agent_status_from_manifest(
        paths,
        agent,
        Some(&manifest),
        false,
    ))
}

/// Restore the pre-takeover values of every managed field.
pub fn restore_agent(
    paths: &ProxyGatewayPaths,
    agent: &AgentManifest,
) -> Result<AgentTakeoverStatus, String> {
    let Some(manifest) = read_manifest(paths, &agent.id)? else {
        return Ok(AgentTakeoverStatus::not_taken_over(&agent.id));
    };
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
            let backup_bytes = restore_backup_bytes(paths, &agent.id, record)?;
            let backup_text = String::from_utf8_lossy(&backup_bytes);
            atomic_write(&path, &backup_text)?;
            remove_backup_file(paths, &agent.id, record);
            continue;
        };
        let backup_bytes = restore_backup_bytes(paths, &agent.id, record)?;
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
        remove_backup_file(paths, &agent.id, record);
    }
    let directory = paths.agent_cli_dir(&agent.id);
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
    let manifest = match read_manifest(paths, &agent.id) {
        Ok(manifest) => manifest,
        Err(error) => {
            let mut status = AgentTakeoverStatus::not_taken_over(&agent.id);
            status.state = AgentTakeoverState::RestoreUnavailable;
            status.message = Some(error);
            return status;
        }
    };
    let mut status =
        agent_status_from_manifest(paths, agent, manifest.as_ref(), !gateway_running);
    if matches!(
        status.state,
        AgentTakeoverState::TakeoverApplied | AgentTakeoverState::GatewayStopped
    ) {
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
    gateway_stopped: bool,
) -> AgentTakeoverStatus {
    let Some(manifest) = manifest else {
        return AgentTakeoverStatus::not_taken_over(&agent.id);
    };
    let mut files = Vec::new();
    let mut drifted = false;
    let mut backup_available = true;
    for record in &manifest.files {
        let path = PathBuf::from(&record.path);
        let backup_path = backup_dir(paths, &agent.id).join(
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
    } else if gateway_stopped {
        AgentTakeoverState::GatewayStopped
    } else {
        AgentTakeoverState::TakeoverApplied
    };
    AgentTakeoverStatus {
        agent_id: agent.id.clone(),
        state,
        can_restore_direct: backup_available,
        base_origin: Some(manifest.base_origin.clone()),
        model: Some(manifest.model.clone()),
        files,
        message: None,
    }
}

/// Agent ids with an enabled takeover manifest. Used by the gateway stop
/// preflight, which must not depend on the plugin package still loading.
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
        if manifest.enabled {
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
        let status = engage_agent(&paths, &agent, "http://127.0.0.1:3425", "demo-model").unwrap();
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
    fn a_created_file_is_deleted_on_restore() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let root = temp.path().join("package");
        let agent = test_agent(&root, &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "m").unwrap();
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
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "one").unwrap();
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "two").unwrap();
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
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "one").unwrap();
        // The second engage finds the file it created itself; it must keep
        // remembering that the file did not exist before the takeover.
        engage_agent(&paths, &agent, "http://127.0.0.1:3426", "two").unwrap();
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
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "m").unwrap();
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

    #[test]
    fn status_reports_drift() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".demo")).unwrap();
        std::fs::write(home.join(".demo/config.json"), r#"{"keep":1}"#).unwrap();
        let root = temp.path().join("package");
        let agent = test_agent(&root, &home);
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        engage_agent(&paths, &agent, "http://127.0.0.1:3425", "m").unwrap();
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
