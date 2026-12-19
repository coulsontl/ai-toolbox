//! Plugin-declared privacy model catalog (M4a) and detector process manager
//! (M4b).
//!
//! The catalog is built from installed plugin records only: the launcher and
//! the weights paths never come from a request or a command argument. M4a
//! resolves and validates the declaration; M4b starts the declared detector
//! process and speaks the Magpie `pf-serve` binary protocol with it. The
//! request chain reaches the manager through `PrivacyRuntime`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::db::SqliteDbState;
use crate::plugins::installer;
use crate::plugins::market;
use crate::plugins::paths::PluginPaths;
use crate::plugins::store;
use crate::plugins::types::{InstalledPluginRecord, PluginLocalizedText};

use super::model_cache::ModelCache;
use super::models;

/// Full plugin model IDs are opaque `plugin:<plugin_id>:<model_id>` strings.
/// The host matches them exactly and never splits the id back into parts.
pub const PLUGIN_MODEL_PREFIX: &str = "plugin:";

const BUILTIN_DISPLAY_NAME: &str = "AstrLink Guard";
const WEIGHTS_MISSING: &str = "weights_missing";
/// `minScore` 0 (or a missing value) selects this floor, matching Magpie's
/// `externalModel` default; an explicit score must stay below 1.0 so a
/// detector can still miss.
pub(crate) const PLUGIN_MIN_SCORE_FLOOR: f64 = 0.5;

/// Plugin launcher declarations change on install/update. A short cache keeps
/// `scan` from reading SQLite on every text while still noticing reinstalls.
const SPEC_CACHE_TTL: Duration = Duration::from_secs(5);
const DEFAULT_LOAD_TIMEOUT: Duration = Duration::from_secs(180);
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const DEFAULT_COOLDOWN: Duration = Duration::from_secs(30);

/// Text above this size is never written to the plugin; request mode records
/// `model_failed=truncated` and fails closed.
const MAX_SCAN_TEXT_BYTES: usize = 512 * 1024;
const MAX_BATCH_TEXTS: usize = 128;
/// Upper bound for one response frame, before any allocation.
const MAX_RESPONSE_SPANS: u32 = 10_000;
const MAX_ERROR_MESSAGE_BYTES: u32 = 64 * 1024;
/// Only the tail of the plugin stderr pipe is kept, and only in memory: it is
/// never logged, returned, or stored.
const STDERR_TAIL_BYTES: usize = 8 * 1024;
/// How often an idle worker wakes to notice a child that exited on its own.
const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// One entry of the model picker, independent of where the model comes from.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacyModelCatalog {
    pub models: Vec<PrivacyModelEntry>,
    /// Enabled plugins' `magpie.privacyRules` packs, with one switch per
    /// declared category. Empty for older installations and plugin-less tests.
    pub rule_packs: Vec<PrivacyRulePackEntry>,
    pub selected: Option<String>,
    /// Plugin- or option-level errors. Only the plugin display name and the
    /// `models` field are named; option text and weights paths never leak in.
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacyModelEntry {
    pub id: String,
    pub name: String,
    /// `builtin` or `plugin`.
    pub source: String,
    pub plugin_id: Option<String>,
    pub plugin_name: Option<String>,
    /// `absent` / `downloading` / `ready` / `error`.
    pub state: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub runtime_available: bool,
    /// Threshold used when the user has not saved `model_scores[id]`:
    /// built-in 0.8, plugin-declared `minScore` (missing/0 becomes 0.5).
    pub min_score: Option<f32>,
    pub path: Option<String>,
    pub error: Option<String>,
}

/// One switch a plugin's rule pack adds under privacy settings.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacyRulePackCategoryEntry {
    /// Full category id (`plugin:<package>:<category_id>`), the settings key.
    pub id: String,
    /// Localized name map; an empty name already carries its label fallback.
    pub name: BTreeMap<String, String>,
    pub summary: BTreeMap<String, String>,
    /// Span label the launcher writes; also the placeholder kind.
    pub label: String,
    /// Default switch state when the settings map has no entry for `id`.
    pub on: bool,
}

/// One installed plugin's privacy rule pack, as shown in the catalog.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacyRulePackEntry {
    /// Pack id (`plugin:<package>`).
    pub id: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub name: BTreeMap<String, String>,
    pub summary: BTreeMap<String, String>,
    pub categories: Vec<PrivacyRulePackCategoryEntry>,
}

/// Whether `id` names a plugin-provided model. The dispatch layer asks this
/// instead of repeating the prefix in `mod.rs`.
pub(crate) fn is_plugin_model_id(id: &str) -> bool {
    id.starts_with(PLUGIN_MODEL_PREFIX)
}

/// A model ID is either the built-in model or an opaque plugin ID. Empty
/// plugin IDs and IDs containing whitespace/control characters are rejected;
/// the plugin/model separator is deliberately not parsed.
pub fn is_valid_model_id(id: &str) -> bool {
    if id == models::MODEL_NAME {
        return true;
    }
    id.strip_prefix(PLUGIN_MODEL_PREFIX).is_some_and(|rest| {
        !rest.is_empty()
            && !rest
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
    })
}

/// Build the model picker contents from the built-in model and every enabled
/// plugin that declared a `privacyModels` launcher.
///
/// `selected` is returned unchanged: it is the saved `model.name`, where
/// `None` means the built-in model. Availability is not re-validated here;
/// a stale selection is rejected by the frontend and fails closed at request
/// time when the model is enabled.
/// Plugin entries report `runtime_available` from the live `manager`; without
/// one (gateway stopped) every plugin model reports `false` and starts on
/// demand at request time.
pub fn load_catalog(
    db: &SqliteDbState,
    paths: &PluginPaths,
    selected: Option<&str>,
    builtin: &models::PrivacyModelStatus,
    manager: Option<&PluginModelManager>,
) -> Result<PrivacyModelCatalog, String> {
    let mut entries = vec![builtin_entry(builtin)];
    let mut errors = Vec::new();

    for record in store::list_installed_plugins(db)? {
        if !record.enabled
            || record.contributions.privacy_models.is_none()
            || record.privacy_rules.is_some()
        {
            continue;
        }
        // Resolve the plugin directory for inventory only; the launcher is
        // started by the manager on demand, never by the catalog.
        let _plugin_dir = installer::plugin_target_path(paths, &record);
        let label = plugin_label(&record);

        let options = match record.options.get("models") {
            None => {
                errors.push(format!("{label}: models missing"));
                continue;
            }
            Some(value) => match parse_models(value) {
                Some(models) if !models.is_empty() => models,
                // An explicitly empty list is a valid "no models yet" state.
                Some(_) => continue,
                None => {
                    errors.push(format!("{label}: models invalid"));
                    continue;
                }
            },
        };

        for model in options {
            let weights = Path::new(&model.path);
            let ready = weights.is_file();
            let entry_id = format!("{PLUGIN_MODEL_PREFIX}{}:{}", record.id, model.id);
            // Availability is read from the live manager only: a process that
            // is loading (or was unloaded while idle) reports `false` and the
            // frontend says it starts on demand.
            entries.push(PrivacyModelEntry {
                runtime_available: manager.is_some_and(|manager| manager.is_ready(&entry_id)),
                id: entry_id,
                name: model.name,
                source: "plugin".to_string(),
                plugin_id: Some(record.id.clone()),
                plugin_name: Some(label.to_string()),
                state: if ready { "ready" } else { "error" }.to_string(),
                downloaded_bytes: 0,
                total_bytes: 0,
                min_score: Some(model.min_score),
                path: Some(model.path),
                error: if ready {
                    None
                } else {
                    Some(WEIGHTS_MISSING.to_string())
                },
            });
        }
    }

    let rule_packs = load_rule_packs(db, paths)
        .iter()
        .map(RulePackInfo::catalog_entry)
        .collect();

    Ok(PrivacyModelCatalog {
        models: entries,
        rule_packs,
        selected: selected.map(str::to_string),
        errors,
    })
}

fn builtin_entry(status: &models::PrivacyModelStatus) -> PrivacyModelEntry {
    PrivacyModelEntry {
        id: models::MODEL_NAME.to_string(),
        name: BUILTIN_DISPLAY_NAME.to_string(),
        source: "builtin".to_string(),
        plugin_id: None,
        plugin_name: None,
        state: match status.state {
            models::PrivacyModelState::Absent => "absent",
            models::PrivacyModelState::Downloading => "downloading",
            models::PrivacyModelState::RuntimeMissing => "runtime_missing",
            models::PrivacyModelState::Ready => "ready",
            models::PrivacyModelState::Error => "error",
        }
        .to_string(),
        downloaded_bytes: status.downloaded_bytes,
        total_bytes: status.total_bytes,
        runtime_available: status.runtime_available,
        min_score: Some(models::DEFAULT_MIN_SCORE),
        path: None,
        error: status.error.clone(),
    }
}

fn plugin_label(record: &InstalledPluginRecord) -> &str {
    let display = record.display_name.trim();
    if display.is_empty() {
        record.id.trim()
    } else {
        display
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RulePackCategoryInfo {
    /// Full settings key and category id: `plugin:<package>:<category_id>`.
    pub(crate) id: String,
    pub(crate) name: BTreeMap<String, String>,
    pub(crate) summary: BTreeMap<String, String>,
    pub(crate) label: String,
    pub(crate) default_on: bool,
}

/// Resolved metadata for one enabled plugin's `magpie.privacyRules` pack.
#[derive(Debug, Clone)]
pub(crate) struct RulePackInfo {
    /// Pack id, `plugin:<package>`.
    pub(crate) id: String,
    /// Opaque manager detector id, `rules:<pack_id>`.
    pub(crate) detector_id: String,
    pub(crate) plugin_id: String,
    pub(crate) plugin_name: String,
    pub(crate) name: BTreeMap<String, String>,
    pub(crate) summary: BTreeMap<String, String>,
    pub(crate) categories: Vec<RulePackCategoryInfo>,
    command: String,
    args: Vec<String>,
    plugin_dir: PathBuf,
    /// More than one enabled plugin declares this pack id. The pack is still
    /// listed so its switches exist, but its launcher fails closed.
    conflict: bool,
}

impl RulePackInfo {
    pub(crate) fn catalog_entry(&self) -> PrivacyRulePackEntry {
        PrivacyRulePackEntry {
            id: self.id.clone(),
            plugin_id: self.plugin_id.clone(),
            plugin_name: self.plugin_name.clone(),
            name: self.name.clone(),
            summary: self.summary.clone(),
            categories: self
                .categories
                .iter()
                .map(|category| PrivacyRulePackCategoryEntry {
                    id: category.id.clone(),
                    name: category.name.clone(),
                    summary: category.summary.clone(),
                    label: category.label.clone(),
                    on: category.default_on,
                })
                .collect(),
        }
    }
}

pub(crate) fn rule_pack_detector_id(pack_id: &str) -> String {
    format!("rules:{pack_id}")
}

fn localized_map(text: &PluginLocalizedText, fallback: &str) -> BTreeMap<String, String> {
    let has_text = text.0.values().any(|value| !value.is_empty());
    if has_text {
        text.0.clone()
    } else {
        let mut map = BTreeMap::new();
        map.insert("en".to_string(), fallback.to_string());
        map
    }
}

fn localized_without_fallback(text: &PluginLocalizedText) -> BTreeMap<String, String> {
    text.0.clone()
}

fn is_valid_rule_category_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    bytes.iter().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_' || *byte == b'-'
    })
}

fn is_valid_rule_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    if bytes.is_empty() || bytes.len() > 24 {
        return false;
    }
    if !bytes[0].is_ascii_uppercase() {
        return false;
    }
    bytes.iter().all(|byte| {
        byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_'
    })
}

/// Package identity for a rule pack: the manifest's valid npm package name,
/// otherwise a stable hash of the plugin target path.
fn rule_package(record: &InstalledPluginRecord, plugin_dir: &Path) -> String {
    let package_name = record.package_name.trim();
    if market::is_valid_package_name(package_name) {
        return package_name.to_string();
    }
    let digest = Sha256::digest(plugin_dir.to_string_lossy().as_bytes());
    format!("path-{}", hex::encode(&digest[..8]))
}

fn rule_pack_info(record: &InstalledPluginRecord, plugin_dir: &Path) -> Option<RulePackInfo> {
    let manifest = record.privacy_rules.as_ref()?;
    let command = manifest.command.trim();
    if command.is_empty() || manifest.categories.is_empty() {
        return None;
    }
    let package = rule_package(record, plugin_dir);
    let id = format!("plugin:{package}");
    let detector_id = rule_pack_detector_id(&id);
    let mut seen_ids = HashSet::new();
    let mut seen_labels = HashSet::new();
    let mut categories = Vec::with_capacity(manifest.categories.len());
    for category in &manifest.categories {
        let category_id = category.id.trim();
        let label = category.label.trim();
        if !is_valid_rule_category_id(category_id)
            || !seen_ids.insert(category_id.to_string())
            || !is_valid_rule_label(label)
            || !seen_labels.insert(label.to_string())
        {
            return None;
        }
        categories.push(RulePackCategoryInfo {
            id: format!("plugin:{package}:{category_id}"),
            name: localized_map(&category.name, label),
            summary: localized_without_fallback(&category.summary),
            label: label.to_string(),
            default_on: category.on,
        });
    }
    Some(RulePackInfo {
        id,
        detector_id,
        plugin_id: record.id.clone(),
        plugin_name: plugin_label(record).to_string(),
        name: localized_map(&manifest.name, &package),
        summary: localized_without_fallback(&manifest.summary),
        categories,
        command: command.to_string(),
        args: manifest.args.clone(),
        plugin_dir: plugin_dir.to_path_buf(),
        conflict: false,
    })
}

/// Enabled plugins' declared rule packs in installation order. A duplicate
/// pack id (two records sharing a package identity) stays listed once and is
/// marked as a conflict so its launcher fails closed.
fn load_rule_packs(db: &SqliteDbState, paths: &PluginPaths) -> Vec<RulePackInfo> {
    let Ok(records) = store::list_installed_plugins(db) else {
        return Vec::new();
    };
    let mut packs: Vec<RulePackInfo> = Vec::new();
    for record in records {
        if !record.enabled {
            continue;
        }
        let plugin_dir = installer::plugin_target_path(paths, &record);
        let Some(info) = rule_pack_info(&record, &plugin_dir) else {
            continue;
        };
        if let Some(existing) = packs.iter_mut().find(|pack| pack.id == info.id) {
            existing.conflict = true;
        } else {
            packs.push(info);
        }
    }
    packs
}

struct PluginModelOption {
    id: String,
    name: String,
    path: String,
    /// Resolved default threshold: `minScore` missing/0 becomes 0.5.
    min_score: f32,
}

/// Validate one plugin's `options.models`. `None` makes the whole plugin's
/// model group invalid, so a partial list can never silently go live.
fn parse_models(value: &Value) -> Option<Vec<PluginModelOption>> {
    let items = value.as_array()?;
    let mut parsed = Vec::with_capacity(items.len());
    let mut seen = HashSet::new();
    for item in items {
        let object = item.as_object()?;
        if object.keys().any(|key| {
            !matches!(
                key.as_str(),
                "id" | "name" | "path" | "revision" | "minScore"
            )
        }) {
            return None;
        }
        let id = object.get("id")?.as_str()?;
        if !is_valid_option_model_id(id) || !seen.insert(id.to_string()) {
            return None;
        }
        let name = object.get("name")?.as_str()?.trim();
        if name.is_empty() {
            return None;
        }
        let path = object.get("path")?.as_str()?;
        if !Path::new(path).is_absolute() {
            return None;
        }
        match object.get("revision") {
            None | Some(Value::String(_)) => {}
            Some(_) => return None,
        }
        let min_score = match object.get("minScore") {
            None => PLUGIN_MIN_SCORE_FLOOR as f32,
            Some(value) => {
                let score = value.as_f64()?;
                if !score.is_finite()
                    || (score != 0.0 && !(PLUGIN_MIN_SCORE_FLOOR..1.0).contains(&score))
                {
                    return None;
                }
                if score == 0.0 {
                    PLUGIN_MIN_SCORE_FLOOR as f32
                } else {
                    score as f32
                }
            }
        };
        parsed.push(PluginModelOption {
            id: id.to_string(),
            name: name.to_string(),
            path: path.to_string(),
            min_score,
        });
    }
    Some(parsed)
}

fn is_valid_option_model_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    bytes.iter().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_' || *byte == b'-'
    })
}

// ---------------------------------------------------------------------------
// M4b: plugin detector process manager
//
// Protocol (all integers little-endian, matching Magpie `pf-serve`):
//   request:  u32 count, then per text: u32 len + UTF-8 bytes
//   response: u32 status (0 ok, 1 error + u32 len + message)
//             then per text: u32 span_count,
//             per span: i32 start, i32 end, f32 score, u8 label_len + label
//
// The first stdout line is a JSON hello. A scan is serialized through one
// process; manager state locks are never held while waiting for hello or a
// response (the worker thread owns the pipes).

#[derive(Debug, Clone)]
pub(crate) struct PluginManagerConfig {
    pub load_timeout: Duration,
    pub idle_timeout: Duration,
    pub cooldown: Duration,
}

impl Default for PluginManagerConfig {
    fn default() -> Self {
        Self {
            load_timeout: DEFAULT_LOAD_TIMEOUT,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            cooldown: DEFAULT_COOLDOWN,
        }
    }
}

/// One detector a plugin declared, resolved from its install record. Models
/// carry a weights path appended at launch; rule packs are weightless and map
/// their declared labels directly to placeholder kinds. The launcher string
/// is re-validated by `plan_launcher` at spawn time.
#[derive(Debug, Clone)]
struct PluginModelSpec {
    model_id: String,
    command: String,
    args: Vec<String>,
    plugin_dir: PathBuf,
    /// `Some` for privacy models; `None` for weightless rule packs.
    weights_path: Option<PathBuf>,
    min_score: f32,
    /// `Some` for rule packs: the only labels the launcher may emit, each
    /// mapped to its placeholder kind (the label itself).
    label_kinds: Option<HashMap<String, String>>,
    rule_pack: Option<RulePackInfo>,
}

/// Resolve every enabled plugin's declared models and rule packs. Missing
/// weights are kept: `scan` reports `NotDownloaded` for them, matching the
/// catalog's error state without hiding the model from the manager. A plugin
/// declaring a valid rule pack is a rule pack, not a model, matching Magpie.
fn load_plugin_specs(db: &SqliteDbState, paths: &PluginPaths) -> Vec<PluginModelSpec> {
    let mut specs = Vec::new();
    if let Ok(records) = store::list_installed_plugins(db) {
        for record in records {
            if !record.enabled || record.privacy_rules.is_some() {
                continue;
            }
            let Some(launcher) = record.contributions.privacy_models.as_ref() else {
                continue;
            };
            let Some(value) = record.options.get("models") else {
                continue;
            };
            let Some(options) = parse_models(value) else {
                continue;
            };
            let plugin_dir = installer::plugin_target_path(paths, &record);
            for model in options {
                specs.push(PluginModelSpec {
                    model_id: format!("{PLUGIN_MODEL_PREFIX}{}:{}", record.id, model.id),
                    command: launcher.command.clone(),
                    args: launcher.args.clone(),
                    plugin_dir: plugin_dir.clone(),
                    weights_path: Some(PathBuf::from(model.path)),
                    min_score: model.min_score,
                    label_kinds: None,
                    rule_pack: None,
                });
            }
        }
    }
    for pack in load_rule_packs(db, paths) {
        let label_kinds = pack
            .categories
            .iter()
            .map(|category| (category.label.clone(), category.label.clone()))
            .collect();
        let command = if pack.conflict {
            // Duplicate pack ids must fail closed if any category is on.
            String::new()
        } else {
            pack.command.clone()
        };
        specs.push(PluginModelSpec {
            model_id: pack.detector_id.clone(),
            command,
            args: pack.args.clone(),
            plugin_dir: pack.plugin_dir.clone(),
            weights_path: None,
            min_score: PLUGIN_MIN_SCORE_FLOOR as f32,
            label_kinds: Some(label_kinds),
            rule_pack: Some(pack),
        });
    }
    specs
}

#[derive(Debug, PartialEq, Eq)]
enum LauncherProgram {
    /// An absolute path, or a relative path that canonicalized inside the
    /// plugin directory.
    Path(PathBuf),
    /// A bare command name resolved through `PATH` by `Command`.
    Name(String),
}

#[derive(Debug, PartialEq, Eq)]
struct LauncherPlan {
    program: LauncherProgram,
    args: Vec<OsString>,
}

/// Resolve a declared launcher without starting it.
///
/// Privacy models:
/// * absolute `command`: used as-is;
/// * relative `command` containing `/` or `\`: joined to the plugin directory,
///   canonicalized, and required to stay inside that directory;
/// * bare `command`: left for `PATH` lookup;
/// * the weights path is always the last argument.
///
/// Rule packs are weightless and must resolve to a real file inside the
/// plugin directory (relative path only); nothing is appended to their args.
/// No shell is involved in either case.
fn plan_launcher(spec: &PluginModelSpec) -> Result<LauncherPlan, ()> {
    let command = spec.command.trim();
    if command.is_empty() {
        return Err(());
    }
    if spec.label_kinds.is_some() || spec.weights_path.is_none() {
        let relative = Path::new(command);
        let first = relative.components().next().ok_or(())?;
        if !matches!(first, std::path::Component::Normal(_)) {
            return Err(());
        }
        let plugin_root = spec.plugin_dir.canonicalize().map_err(|_| ())?;
        let resolved = spec
            .plugin_dir
            .join(relative)
            .canonicalize()
            .map_err(|_| ())?;
        if !resolved.starts_with(&plugin_root) || !resolved.is_file() {
            return Err(());
        }
        let args = spec.args.iter().map(OsString::from).collect::<Vec<OsString>>();
        return Ok(LauncherPlan {
            program: LauncherProgram::Path(resolved),
            args,
        });
    }
    let program = if Path::new(command).is_absolute() {
        LauncherProgram::Path(PathBuf::from(command))
    } else if command.contains('/') || command.contains('\\') {
        let plugin_root = spec.plugin_dir.canonicalize().map_err(|_| ())?;
        let resolved = spec
            .plugin_dir
            .join(command)
            .canonicalize()
            .map_err(|_| ())?;
        if !resolved.starts_with(&plugin_root) {
            return Err(());
        }
        LauncherProgram::Path(resolved)
    } else {
        LauncherProgram::Name(command.to_string())
    };
    let mut args = spec
        .args
        .iter()
        .map(OsString::from)
        .collect::<Vec<OsString>>();
    if let Some(weights) = &spec.weights_path {
        args.push(weights.clone().into_os_string());
    }
    Ok(LauncherPlan { program, args })
}

/// One span as read from the wire, already validated against the scanned text.
#[derive(Debug, Clone, PartialEq)]
struct WireSpan {
    start: usize,
    end: usize,
    score: f32,
    label: String,
}

/// Encode one pf-serve batch frame: `u32 count` followed by `u32 len + bytes`
/// per text. Multiple cache-miss texts share one IPC round trip.
fn encode_scan_requests(texts: &[&str]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(4 + texts.iter().map(|text| 4 + text.len()).sum::<usize>());
    frame.extend_from_slice(&(texts.len() as u32).to_le_bytes());
    for text in texts {
        frame.extend_from_slice(&(text.len() as u32).to_le_bytes());
        frame.extend_from_slice(text.as_bytes());
    }
    frame
}

/// Single-text helper kept for the existing unit tests and the single scan
/// path; it emits the same one-text batch frame.
fn encode_scan_request(text: &str) -> Vec<u8> {
    encode_scan_requests(&[text])
}

fn read_wire_u32(reader: &mut impl Read) -> Result<u32, ()> {
    let mut bytes = [0_u8; 4];
    reader.read_exact(&mut bytes).map_err(|_| ())?;
    Ok(u32::from_le_bytes(bytes))
}

/// Decode one response for every text in the request, in order. Every limit is
/// enforced before allocating, and any malformed frame is a protocol error
/// rather than a partial result.
fn decode_scan_responses(reader: &mut impl Read, texts: &[&str]) -> Result<Vec<Vec<WireSpan>>, ()> {
    match read_wire_u32(reader)? {
        0 => {}
        // The message is deliberately discarded: plugin text must never reach
        // our errors or logs.
        1 => {
            let message_len = read_wire_u32(reader)?;
            if message_len > MAX_ERROR_MESSAGE_BYTES {
                return Err(());
            }
            let mut message = vec![0_u8; message_len as usize];
            reader.read_exact(&mut message).map_err(|_| ())?;
            return Err(());
        }
        _ => return Err(()),
    }
    let mut results = Vec::with_capacity(texts.len());
    for text in texts {
        let span_count = read_wire_u32(reader)?;
        if span_count > MAX_RESPONSE_SPANS {
            return Err(());
        }
        results.push(read_wire_spans(reader, text, span_count)?);
    }
    Ok(results)
}

fn read_wire_spans(
    reader: &mut impl Read,
    text: &str,
    span_count: u32,
) -> Result<Vec<WireSpan>, ()> {
    let mut spans = Vec::with_capacity(span_count as usize);
    for _ in 0..span_count {
        let start = read_wire_u32(reader)? as i32;
        let end = read_wire_u32(reader)? as i32;
        let score = f32::from_le_bytes(read_wire_u32(reader)?.to_le_bytes());
        let mut label_len = [0_u8; 1];
        reader.read_exact(&mut label_len).map_err(|_| ())?;
        let mut label = vec![0_u8; label_len[0] as usize];
        reader.read_exact(&mut label).map_err(|_| ())?;
        let label = String::from_utf8(label).map_err(|_| ())?;

        if start < 0 || end < 0 {
            return Err(());
        }
        let (start, end) = (start as usize, end as usize);
        if start > end
            || end > text.len()
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            return Err(());
        }
        if !score.is_finite() || !(0.0..=1.0).contains(&score) {
            return Err(());
        }
        spans.push(WireSpan {
            start,
            end,
            score,
            label,
        });
    }
    Ok(spans)
}

#[cfg(test)]
fn decode_scan_response(reader: &mut impl Read, text: &str) -> Result<Vec<WireSpan>, ()> {
    decode_scan_responses(reader, &[text]).map(|mut results| results.remove(0))
}

/// The JSON hello line Magpie prints once the detector has loaded.
#[derive(Debug, Deserialize)]
struct PluginHello {
    #[serde(default)]
    device: String,
    #[serde(default, rename = "gpu")]
    _gpu: Value,
    #[serde(default, rename = "ms")]
    _ms: Option<Value>,
    #[serde(default, rename = "gpuError")]
    _gpu_error: Option<Value>,
    #[serde(default)]
    error: Option<String>,
}

fn hello_loaded(hello: &PluginHello) -> bool {
    if hello.device.trim().is_empty() {
        return false;
    }
    hello
        .error
        .as_deref()
        .map_or(true, |error| error.trim().is_empty())
}

#[derive(Debug)]
struct ScanRequest {
    texts: Vec<String>,
    reply: Sender<Result<Vec<Vec<WireSpan>>, ()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessStatus {
    Loading,
    Ready,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadFailureKind {
    Load,
    Timeout,
}

struct LoadFailure {
    model_id: String,
    generation: u64,
    kind: LoadFailureKind,
}

struct RunningProcess {
    model_id: String,
    generation: u64,
    status: ProcessStatus,
    request_tx: Sender<ScanRequest>,
    child: Arc<Mutex<Child>>,
}

impl RunningProcess {
    /// Drop the request channel and terminate the child. Used both for
    /// intentional stop/idle unload and for failure cleanup.
    fn kill(self) {
        drop(self.request_tx);
        kill_child(&self.child);
    }
}

fn kill_child(child: &Arc<Mutex<Child>>) {
    if let Ok(mut child) = child.lock() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

struct SharedState {
    process: Option<RunningProcess>,
    /// Bumped on every stop/failure/replacement so a stale worker cannot
    /// install a process that has already been discarded.
    generation: u64,
    cooldowns: HashMap<String, Instant>,
    load_failure: Option<LoadFailure>,
    last_used: Instant,
    stopped: bool,
}

struct ManagerInner {
    shared: Mutex<SharedState>,
    ready: Condvar,
    /// The idle monitor is started with the first detector process, not when
    /// the manager is constructed, so an unused plugin model costs no thread.
    monitor_started: std::sync::atomic::AtomicBool,
}

impl ManagerInner {
    fn lock(&self) -> std::sync::MutexGuard<'_, SharedState> {
        self.shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn notify(&self) {
        self.ready.notify_all();
    }

    /// Remove the failed process, start its cooldown, and record why so the
    /// scan that started the load can surface `Load`/`Timeout` once.
    fn record_failure(
        &self,
        generation: u64,
        model_id: &str,
        cooldown: Duration,
        load_failure: Option<LoadFailureKind>,
    ) {
        let process = {
            let mut shared = self.lock();
            if shared.generation != generation {
                return;
            }
            shared.generation = shared.generation.wrapping_add(1);
            shared
                .cooldowns
                .insert(model_id.to_string(), Instant::now() + cooldown);
            if let Some(kind) = load_failure {
                shared.load_failure = Some(LoadFailure {
                    model_id: model_id.to_string(),
                    generation,
                    kind,
                });
            }
            shared.process.take()
        };
        self.notify();
        if let Some(process) = process {
            process.kill();
        }
    }

    fn mark_ready(&self, generation: u64) -> bool {
        let mut shared = self.lock();
        if shared.stopped || shared.generation != generation {
            return false;
        }
        let Some(process) = shared.process.as_mut() else {
            return false;
        };
        process.status = ProcessStatus::Ready;
        shared.last_used = Instant::now();
        drop(shared);
        self.notify();
        true
    }

    fn mark_used(&self, generation: u64) {
        let mut shared = self.lock();
        if shared.generation == generation && shared.process.is_some() {
            shared.last_used = Instant::now();
        }
    }

    /// Idle unload. Returns `false` once the manager has been dropped so the
    /// monitor thread can exit.
    fn expire_idle(&self, idle_timeout: Duration) -> bool {
        let process = {
            let mut shared = self.lock();
            if shared.stopped {
                return false;
            }
            let idle = shared
                .process
                .as_ref()
                .is_some_and(|process| process.status == ProcessStatus::Ready)
                && shared.last_used.elapsed() >= idle_timeout;
            if idle {
                shared.process.take()
            } else {
                None
            }
        };
        if let Some(process) = process {
            process.kill();
        }
        true
    }
}

fn idle_monitor_tick(idle_timeout: Duration) -> Duration {
    (idle_timeout / 4).clamp(Duration::from_millis(10), Duration::from_secs(5))
}

/// The monitor holds only a weak reference to the manager's shared state, so
/// it can never keep the manager (and therefore its `Drop`) alive.
fn spawn_idle_monitor(inner: Weak<ManagerInner>, idle_timeout: Duration) {
    let _ = thread::Builder::new()
        .name("privacy-plugin-idle".into())
        .spawn(move || loop {
            thread::sleep(idle_monitor_tick(idle_timeout));
            let Some(inner) = inner.upgrade() else {
                return;
            };
            if !inner.expire_idle(idle_timeout) {
                return;
            }
        });
}

/// Start the idle monitor once, right before the first process is spawned.
fn ensure_idle_monitor(inner: &Arc<ManagerInner>, idle_timeout: Duration) {
    if !inner
        .monitor_started
        .swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        spawn_idle_monitor(Arc::downgrade(inner), idle_timeout);
    }
}

struct SpecCache {
    loaded_at: Option<Instant>,
    specs: Vec<PluginModelSpec>,
}

/// Owns the one plugin detector process selected by the current scan. All
/// public methods are safe to call concurrently; scans are serialized through
/// the single process pipe.
pub(crate) struct PluginModelManager {
    db: SqliteDbState,
    paths: PluginPaths,
    config: PluginManagerConfig,
    inner: Arc<ManagerInner>,
    specs: Mutex<SpecCache>,
    scan_lock: Mutex<()>,
    /// `None` in unit tests that construct a manager directly: those runs keep
    /// the in-request cache only and never write scan snapshots.
    cache_root: Option<PathBuf>,
    caches: Mutex<HashMap<String, Arc<ModelCache>>>,
}

impl PluginModelManager {
    pub(crate) fn new(db: SqliteDbState, paths: PluginPaths) -> Self {
        Self::with_config(db, paths, PluginManagerConfig::default())
    }

    pub(crate) fn with_config(
        db: SqliteDbState,
        paths: PluginPaths,
        config: PluginManagerConfig,
    ) -> Self {
        let inner = Arc::new(ManagerInner {
            shared: Mutex::new(SharedState {
                process: None,
                generation: 0,
                cooldowns: HashMap::new(),
                load_failure: None,
                last_used: Instant::now(),
                stopped: false,
            }),
            ready: Condvar::new(),
            monitor_started: std::sync::atomic::AtomicBool::new(false),
        });
        Self {
            db,
            paths,
            config,
            inner,
            specs: Mutex::new(SpecCache {
                loaded_at: None,
                specs: Vec::new(),
            }),
            scan_lock: Mutex::new(()),
            cache_root: None,
            caches: Mutex::new(HashMap::new()),
        }
    }

    /// Enable cross-request plugin scan caching under the gateway privacy model
    /// directory. Runtime construction sets this; unit tests may leave it off.
    pub(crate) fn with_cache_root(mut self, root: PathBuf) -> Self {
        self.cache_root = Some(root);
        self
    }

    /// Run one text through the plugin declared for `model_id`.
    ///
    /// The budget covers waiting for a previous scan, a process load, and the
    /// response. A load that outlives the budget keeps running in the
    /// background; a request that does not answer in time kills the process
    /// and starts the cooldown.
    pub(crate) fn scan(
        &self,
        model_id: &str,
        text: &str,
        min_score: f32,
        budget: Duration,
    ) -> Result<models::ModelScan, models::PrivacyModelError> {
        if text.len() > MAX_SCAN_TEXT_BYTES {
            return Ok(models::ModelScan {
                spans: Vec::new(),
                timed_out: false,
                truncated: true,
            });
        }
        let spec = self.spec_for(model_id).ok_or_else(unavailable_error)?;
        if let Some(weights) = &spec.weights_path {
            if !weights.is_file() {
                return Err(models::PrivacyModelError::NotDownloaded);
            }
        }
        let cache = self.model_cache(&spec);
        if let Some(spans) = cache.as_ref().and_then(|cache| cache.get(text)) {
            return Ok(models::ModelScan {
                spans: threshold_plugin_spans(spans, min_score),
                timed_out: false,
                truncated: false,
            });
        }

        let deadline = Instant::now() + budget;
        let _serialized = self
            .scan_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if Instant::now() >= deadline {
            return Err(models::PrivacyModelError::Timeout);
        }

        let (request_tx, generation) = self.wait_until_ready(&spec, deadline)?;
        let (reply_tx, reply_rx) = mpsc::channel();
        if request_tx
            .send(ScanRequest {
                texts: vec![text.to_string()],
                reply: reply_tx,
            })
            .is_err()
        {
            self.inner
                .record_failure(generation, &spec.model_id, self.config.cooldown, None);
            return Err(inference_error());
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        match reply_rx.recv_timeout(remaining) {
            Ok(Ok(mut groups)) => {
                self.inner.mark_used(generation);
                let raw = map_plugin_spans_raw(groups.pop().unwrap_or_default(), &spec);
                if let Some(cache) = cache.as_ref() {
                    cache.remember(text, &raw);
                }
                Ok(models::ModelScan {
                    spans: threshold_plugin_spans(raw, min_score),
                    timed_out: false,
                    truncated: false,
                })
            }
            Ok(Err(())) | Err(RecvTimeoutError::Disconnected) => {
                self.inner
                    .record_failure(generation, &spec.model_id, self.config.cooldown, None);
                Err(inference_error())
            }
            Err(RecvTimeoutError::Timeout) => {
                self.inner
                    .record_failure(generation, &spec.model_id, self.config.cooldown, None);
                Err(models::PrivacyModelError::Timeout)
            }
        }
    }

    /// Scan several texts in one pf-serve frame. Cache hits never reach the
    /// plugin process; a request timeout is reported per text as `timed_out`
    /// (busy), while load/protocol failures stay broken errors.
    pub(crate) fn scan_batch(
        &self,
        model_id: &str,
        texts: &[&str],
        min_score: f32,
        budget: Duration,
    ) -> Result<Vec<models::ModelScan>, models::PrivacyModelError> {
        let spec = self.spec_for(model_id).ok_or_else(unavailable_error)?;
        if let Some(weights) = &spec.weights_path {
            if !weights.is_file() {
                return Err(models::PrivacyModelError::NotDownloaded);
            }
        }
        let cache = self.model_cache(&spec);
        let mut results: Vec<Option<models::ModelScan>> = (0..texts.len()).map(|_| None).collect();
        let mut pending: Vec<(usize, &str)> = Vec::new();
        for (index, text) in texts.iter().enumerate() {
            if text.len() > MAX_SCAN_TEXT_BYTES {
                results[index] = Some(models::ModelScan {
                    spans: Vec::new(),
                    timed_out: false,
                    truncated: true,
                });
                continue;
            }
            if let Some(spans) = cache.as_ref().and_then(|cache| cache.get(text)) {
                results[index] = Some(models::ModelScan {
                    spans: threshold_plugin_spans(spans, min_score),
                    timed_out: false,
                    truncated: false,
                });
                continue;
            }
            pending.push((index, *text));
        }
        if pending.len() > MAX_BATCH_TEXTS {
            for (index, _) in pending.drain(MAX_BATCH_TEXTS..) {
                results[index] = Some(models::ModelScan {
                    spans: Vec::new(),
                    timed_out: true,
                    truncated: false,
                });
            }
        }
        if pending.is_empty() {
            return Ok(results
                .into_iter()
                .map(|scan| scan.expect("every text was resolved"))
                .collect());
        }

        let deadline = Instant::now() + budget;
        let _serialized = self
            .scan_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if Instant::now() >= deadline {
            for (index, _) in pending {
                results[index] = Some(models::ModelScan {
                    spans: Vec::new(),
                    timed_out: true,
                    truncated: false,
                });
            }
            return Ok(results
                .into_iter()
                .map(|scan| scan.expect("every text was resolved"))
                .collect());
        }

        let (request_tx, generation) = self.wait_until_ready(&spec, deadline)?;
        let (reply_tx, reply_rx) = mpsc::channel();
        if request_tx
            .send(ScanRequest {
                texts: pending
                    .iter()
                    .map(|(_, text)| (*text).to_string())
                    .collect(),
                reply: reply_tx,
            })
            .is_err()
        {
            self.inner
                .record_failure(generation, &spec.model_id, self.config.cooldown, None);
            return Err(inference_error());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match reply_rx.recv_timeout(remaining) {
            Ok(Ok(groups)) => {
                if groups.len() != pending.len() {
                    self.inner.record_failure(
                        generation,
                        &spec.model_id,
                        self.config.cooldown,
                        None,
                    );
                    return Err(inference_error());
                }
                self.inner.mark_used(generation);
                for ((index, text), group) in pending.iter().zip(groups) {
                    let raw = map_plugin_spans_raw(group, &spec);
                    if let Some(cache) = cache.as_ref() {
                        cache.remember(text, &raw);
                    }
                    results[*index] = Some(models::ModelScan {
                        spans: threshold_plugin_spans(raw, min_score),
                        timed_out: false,
                        truncated: false,
                    });
                }
                Ok(results
                    .into_iter()
                    .map(|scan| scan.expect("every text was resolved"))
                    .collect())
            }
            Ok(Err(())) | Err(RecvTimeoutError::Disconnected) => {
                self.inner
                    .record_failure(generation, &spec.model_id, self.config.cooldown, None);
                Err(inference_error())
            }
            Err(RecvTimeoutError::Timeout) => {
                self.inner
                    .record_failure(generation, &spec.model_id, self.config.cooldown, None);
                for (index, _) in pending {
                    results[index] = Some(models::ModelScan {
                        spans: Vec::new(),
                        timed_out: true,
                        truncated: false,
                    });
                }
                Ok(results
                    .into_iter()
                    .map(|scan| scan.expect("every text was resolved"))
                    .collect())
            }
        }
    }

    fn model_cache(&self, spec: &PluginModelSpec) -> Option<Arc<ModelCache>> {
        let root = self.cache_root.as_ref()?;
        // Rule packs are weightless and emit plugin-defined labels the fixed
        // on-disk kind table cannot encode; the manager's process cache and
        // the request cache still apply, only the disk snapshot is skipped.
        if spec.rule_pack.is_some() {
            return None;
        }
        let weights_path = spec.weights_path.as_ref()?;
        let revision = weights_revision(weights_path);
        let key = format!("{}:{revision}", spec.model_id);
        let mut caches = self
            .caches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cache) = caches.get(&key) {
            return Some(cache.clone());
        }
        let cache = ModelCache::new(root, &spec.model_id, &revision);
        caches.insert(key, cache.clone());
        Some(cache)
    }

    /// The threshold the plugin declared for this model (`minScore`, with
    /// missing/0 resolved to 0.5). Used when the user has not saved a score.
    pub(crate) fn declared_min_score(&self, model_id: &str) -> Option<f32> {
        self.spec_for(model_id).map(|spec| spec.min_score)
    }

    /// Whether a ready process currently serves `model_id`. Loading, idle, and
    /// cooled-down processes all report `false`.
    pub(crate) fn is_ready(&self, model_id: &str) -> bool {
        let shared = self.inner.lock();
        !shared.stopped
            && shared.process.as_ref().is_some_and(|process| {
                process.model_id == model_id && process.status == ProcessStatus::Ready
            })
    }

    /// End the process and clear all runtime state. The manager stays usable
    /// for a later scan. Runtime shutdown relies on `Drop`; this is used by
    /// tests and by callers that explicitly want to release the process.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn stop(&self) {
        self.stop_process();
    }

    fn stop_process(&self) {
        let process = {
            let mut shared = self.inner.lock();
            shared.generation = shared.generation.wrapping_add(1);
            shared.load_failure = None;
            shared.cooldowns.clear();
            shared.process.take()
        };
        self.inner.notify();
        if let Some(process) = process {
            process.kill();
        }
    }

    fn with_specs<R>(&self, read: impl FnOnce(&[PluginModelSpec]) -> R) -> R {
        let mut cache = self
            .specs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let fresh = cache
            .loaded_at
            .is_some_and(|loaded_at| loaded_at.elapsed() < SPEC_CACHE_TTL);
        if !fresh {
            cache.specs = load_plugin_specs(&self.db, &self.paths);
            cache.loaded_at = Some(Instant::now());
        }
        read(&cache.specs)
    }

    fn spec_for(&self, model_id: &str) -> Option<PluginModelSpec> {
        self.with_specs(|specs| specs.iter().find(|spec| spec.model_id == model_id).cloned())
    }

    /// Enabled plugins' declared rule packs, refreshed with the same short
    /// cache as model specs. Callers filter categories through `CompiledPolicy`
    /// and start only packs with at least one enabled category.
    pub(crate) fn rule_packs(&self) -> Vec<RulePackInfo> {
        self.with_specs(|specs| {
            specs
                .iter()
                .filter_map(|spec| spec.rule_pack.as_ref().cloned())
                .collect()
        })
    }

    /// Wait for the process declared by `spec` to report ready, starting or
    /// replacing it as needed. The shared state lock is released while the
    /// condition variable waits, so `is_ready`/`stop` stay responsive.
    fn wait_until_ready(
        &self,
        spec: &PluginModelSpec,
        deadline: Instant,
    ) -> Result<(Sender<ScanRequest>, u64), models::PrivacyModelError> {
        let mut shared = self.inner.lock();
        let mut started_generation: Option<u64> = None;
        loop {
            if shared.stopped {
                return Err(unavailable_error());
            }
            let own_failure = shared.load_failure.as_ref().is_some_and(|failure| {
                failure.model_id == spec.model_id && Some(failure.generation) == started_generation
            });
            if own_failure {
                let failure = shared.load_failure.take().expect("own failure is present");
                return Err(match failure.kind {
                    LoadFailureKind::Load => load_error(),
                    LoadFailureKind::Timeout => models::PrivacyModelError::Timeout,
                });
            }
            if shared
                .cooldowns
                .get(&spec.model_id)
                .is_some_and(|until| *until > Instant::now())
            {
                return Err(unavailable_error());
            }

            let ready = match shared.process.as_ref() {
                Some(process)
                    if process.model_id == spec.model_id
                        && process.status == ProcessStatus::Ready =>
                {
                    Some((process.request_tx.clone(), process.generation))
                }
                _ => None,
            };
            if let Some(ready) = ready {
                return Ok(ready);
            }

            let same_model_loading = shared
                .process
                .as_ref()
                .is_some_and(|process| process.model_id == spec.model_id);
            if same_model_loading {
                let now = Instant::now();
                if now >= deadline {
                    // Loading continues in the background; the next request
                    // may reuse it.
                    return Err(models::PrivacyModelError::Timeout);
                }
                let (guard, _) = self
                    .inner
                    .ready
                    .wait_timeout(shared, deadline - now)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                shared = guard;
                continue;
            }

            if shared.process.is_some() {
                // A different model is loaded or loading: switch models. Kill
                // without holding the state lock.
                let previous = shared.process.take().expect("checked above");
                shared.generation = shared.generation.wrapping_add(1);
                started_generation = None;
                drop(shared);
                previous.kill();
                shared = self.inner.lock();
                continue;
            }

            // No process: start the declared launcher.
            shared.load_failure = None;
            let generation = shared.generation.wrapping_add(1);
            let process = spawn_running_process(&self.inner, spec, generation, &self.config)?;
            shared.generation = generation;
            shared.last_used = Instant::now();
            shared.process = Some(process);
            started_generation = Some(generation);
        }
    }
}

impl Drop for PluginModelManager {
    fn drop(&mut self) {
        self.inner.lock().stopped = true;
        self.stop_process();
    }
}

fn unavailable_error() -> models::PrivacyModelError {
    models::PrivacyModelError::RuntimeUnavailable("plugin model unavailable".into())
}

fn load_error() -> models::PrivacyModelError {
    models::PrivacyModelError::Load("plugin failed to load".into())
}

fn inference_error() -> models::PrivacyModelError {
    models::PrivacyModelError::Inference("plugin inference failed".into())
}

fn map_plugin_spans_raw(spans: Vec<WireSpan>, spec: &PluginModelSpec) -> Vec<models::ModelSpan> {
    spans
        .into_iter()
        .filter_map(|span| {
            let kind = match &spec.label_kinds {
                // Rule packs may only emit the labels their categories declare;
                // any other wire label is dropped. Declared labels are
                // uppercase, so a launcher writing the same label in lowercase
                // still maps to its declared kind.
                Some(label_kinds) => label_kinds
                    .get(&span.label)
                    .or_else(|| label_kinds.get(&span.label.to_ascii_uppercase()))?
                    .clone(),
                None => models::mapped_kind(&span.label)?.to_string(),
            };
            Some(models::ModelSpan {
                start: span.start,
                end: span.end,
                kind,
                score: span.score,
            })
        })
        .collect()
}

fn threshold_plugin_spans(spans: Vec<models::ModelSpan>, min_score: f32) -> Vec<models::ModelSpan> {
    if min_score.is_nan() {
        return Vec::new();
    }
    let floor = min_score.clamp(0.0, 1.0);
    spans
        .into_iter()
        .filter(|span| span.score >= floor)
        .collect()
}

/// Weight identity for the cross-request cache: a replaced or modified weights
/// file must never be served stale spans.
fn weights_revision(path: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    if let Ok(metadata) = std::fs::metadata(path) {
        hasher.update(metadata.len().to_le_bytes());
        if let Ok(modified) = metadata.modified() {
            if let Ok(age) = modified.duration_since(std::time::UNIX_EPOCH) {
                // Nanosecond mtime so a same-second weight replacement still
                // invalidates the cross-request cache.
                hasher.update(age.as_nanos().to_le_bytes());
            }
        }
    }
    hex::encode(&hasher.finalize()[..8])
}

#[cfg(test)]
fn map_plugin_spans(spans: Vec<WireSpan>, min_score: f32) -> Vec<models::ModelSpan> {
    let spec = PluginModelSpec {
        model_id: "plugin:demo:v1".to_string(),
        command: "node".to_string(),
        args: Vec::new(),
        plugin_dir: PathBuf::new(),
        weights_path: Some(PathBuf::new()),
        min_score,
        label_kinds: None,
        rule_pack: None,
    };
    threshold_plugin_spans(map_plugin_spans_raw(spans, &spec), min_score)
}

fn spawn_running_process(
    inner: &Arc<ManagerInner>,
    spec: &PluginModelSpec,
    generation: u64,
    config: &PluginManagerConfig,
) -> Result<RunningProcess, models::PrivacyModelError> {
    ensure_idle_monitor(inner, config.idle_timeout);
    let plan = plan_launcher(spec).map_err(|_| unavailable_error())?;
    let mut command = match &plan.program {
        LauncherProgram::Path(path) => Command::new(path),
        LauncherProgram::Name(name) => Command::new(name),
    };
    command
        .args(&plan.args)
        .current_dir(&spec.plugin_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::coding::cli_resolver::apply_create_no_window(&mut command);

    let mut child = command.spawn().map_err(|_| unavailable_error())?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(unavailable_error());
    };
    let child = Arc::new(Mutex::new(child));
    spawn_stderr_drain(stderr);

    let (request_tx, request_rx) = mpsc::channel();
    let worker_inner = Arc::clone(inner);
    let worker_model_id = spec.model_id.clone();
    let worker_child = Arc::clone(&child);
    let worker_config = config.clone();
    let spawn_result = thread::Builder::new()
        .name("privacy-plugin-worker".into())
        .spawn(move || {
            plugin_worker(
                worker_inner,
                worker_model_id,
                generation,
                worker_child,
                stdin,
                stdout,
                request_rx,
                worker_config,
            )
        });
    if let Err(error) = spawn_result {
        log::warn!("Failed to start the privacy plugin worker: {error}");
        kill_child(&child);
        return Err(unavailable_error());
    }

    Ok(RunningProcess {
        model_id: spec.model_id.clone(),
        generation,
        status: ProcessStatus::Loading,
        request_tx,
        child,
    })
}

/// Drain the plugin stderr pipe so the child can never block on a full pipe.
/// Only the bounded tail is retained, and it is dropped with this thread: it
/// never reaches an error, log, or status value.
fn spawn_stderr_drain(mut stderr: ChildStderr) {
    let _ = thread::Builder::new()
        .name("privacy-plugin-stderr".into())
        .spawn(move || {
            let mut tail = Vec::with_capacity(STDERR_TAIL_BYTES);
            let mut chunk = [0_u8; 2048];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        tail.extend_from_slice(&chunk[..read]);
                        if tail.len() > STDERR_TAIL_BYTES {
                            let excess = tail.len() - STDERR_TAIL_BYTES;
                            tail.drain(..excess);
                        }
                    }
                }
            }
        });
}

fn plugin_worker(
    inner: Arc<ManagerInner>,
    model_id: String,
    generation: u64,
    child: Arc<Mutex<Child>>,
    mut stdin: ChildStdin,
    stdout: ChildStdout,
    requests: Receiver<ScanRequest>,
    config: PluginManagerConfig,
) {
    // The hello read runs on its own thread so a hung load cannot hold this
    // worker forever; the timeout kills the child and records a failure.
    let (hello_tx, hello_rx) = mpsc::channel();
    let hello_spawn = thread::Builder::new()
        .name("privacy-plugin-hello".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let result = reader.read_line(&mut line);
            let _ = hello_tx.send((result, line, reader));
        });
    if hello_spawn.is_err() {
        inner.record_failure(
            generation,
            &model_id,
            config.cooldown,
            Some(LoadFailureKind::Load),
        );
        return;
    }
    let mut reader = match hello_rx.recv_timeout(config.load_timeout) {
        Ok((Ok(_), line, reader)) if !line.trim().is_empty() => {
            match serde_json::from_str::<PluginHello>(line.trim()) {
                Ok(hello) if hello_loaded(&hello) => reader,
                _ => {
                    inner.record_failure(
                        generation,
                        &model_id,
                        config.cooldown,
                        Some(LoadFailureKind::Load),
                    );
                    return;
                }
            }
        }
        Ok(_) => {
            inner.record_failure(
                generation,
                &model_id,
                config.cooldown,
                Some(LoadFailureKind::Load),
            );
            return;
        }
        Err(RecvTimeoutError::Timeout) => {
            inner.record_failure(
                generation,
                &model_id,
                config.cooldown,
                Some(LoadFailureKind::Timeout),
            );
            return;
        }
        Err(RecvTimeoutError::Disconnected) => return,
    };

    if !inner.mark_ready(generation) {
        // Stopped or replaced while loading.
        kill_child(&child);
        return;
    }

    loop {
        match requests.recv_timeout(WORKER_POLL_INTERVAL) {
            Ok(request) => {
                let outcome = write_and_read(&mut stdin, &mut reader, &request.texts);
                match outcome {
                    Ok(spans) => {
                        inner.mark_used(generation);
                        let _ = request.reply.send(Ok(spans));
                    }
                    Err(()) => {
                        let _ = request.reply.send(Err(()));
                        inner.record_failure(generation, &model_id, config.cooldown, None);
                        break;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                let exited = child
                    .lock()
                    .map(|mut child| child.try_wait().map_or(true, |status| status.is_some()))
                    .unwrap_or(true);
                if exited {
                    inner.record_failure(generation, &model_id, config.cooldown, None);
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    kill_child(&child);
}

fn write_and_read(
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
    texts: &[String],
) -> Result<Vec<Vec<WireSpan>>, ()> {
    let refs = texts.iter().map(String::as_str).collect::<Vec<_>>();
    let frame = if refs.len() == 1 {
        encode_scan_request(refs[0])
    } else {
        encode_scan_requests(&refs)
    };
    stdin.write_all(&frame).map_err(|_| ())?;
    stdin.flush().map_err(|_| ())?;
    decode_scan_responses(reader, &refs)
}

/// Test-only helpers shared by the manager unit tests and the runtime
/// integration tests. Compiled only into the test build.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::OnceLock;

    /// Compile the std-only `pf-serve` stub once per test process and reuse it
    /// for every mode. It lands in `target/` (so `cargo clean` removes it)
    /// under a per-process name to avoid clashing with a leftover process on
    /// Windows.
    pub(crate) fn compile_stub() -> PathBuf {
        static BINARY: OnceLock<PathBuf> = OnceLock::new();
        BINARY
            .get_or_init(|| {
                let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests")
                    .join("fixtures")
                    .join("privacy_model_stub.rs");
                let output_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("target")
                    .join("privacy-model-stub");
                std::fs::create_dir_all(&output_dir).expect("create stub output directory");
                let binary = output_dir.join(format!(
                    "privacy_model_stub_{}{}",
                    std::process::id(),
                    std::env::consts::EXE_SUFFIX
                ));
                let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
                let output = Command::new(rustc)
                    .arg("--edition=2021")
                    .arg(&fixture)
                    .arg("-o")
                    .arg(&binary)
                    .output()
                    .expect("run rustc for the privacy model stub");
                assert!(
                    output.status.success(),
                    "stub compilation failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                binary
            })
            .clone()
    }

    /// Path to the compiled stub executable.
    pub(crate) fn stub_executable() -> PathBuf {
        compile_stub()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::types::{
        PluginContributions, PluginKind, PluginLocalizedText, PluginPrivacyModelsLauncher,
        PluginPrivacyRuleCategory, PluginPrivacyRulesManifest,
    };
    use serde_json::json;

    fn builtin_status(state: models::PrivacyModelState) -> models::PrivacyModelStatus {
        models::PrivacyModelStatus {
            model: models::MODEL_NAME.to_string(),
            revision: models::MODEL_REVISION.to_string(),
            state,
            downloaded_bytes: 123,
            total_bytes: 456,
            error: None,
            runtime_available: true,
            runtime_download_supported: true,
        }
    }

    fn plugin_record(
        id: &str,
        display_name: &str,
        enabled: bool,
        local_path: &Path,
        options: Value,
    ) -> InstalledPluginRecord {
        InstalledPluginRecord {
            id: id.to_string(),
            spec: format!("local:{id}"),
            package_name: id.to_string(),
            display_name: display_name.to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Provider,
            enabled,
            source_type: "local".to_string(),
            local_path: local_path.to_string_lossy().to_string(),
            contributions: PluginContributions {
                has_privacy_models: true,
                privacy_models: Some(PluginPrivacyModelsLauncher {
                    command: "node".to_string(),
                    args: Vec::new(),
                }),
                ..PluginContributions::default()
            },
            options,
            ..InstalledPluginRecord::default()
        }
    }

    fn insert(db: &SqliteDbState, record: InstalledPluginRecord) {
        store::upsert_installed_plugin(db, &record).unwrap();
    }

    fn catalog(db: &SqliteDbState, root: &Path, selected: Option<&str>) -> PrivacyModelCatalog {
        load_catalog(
            db,
            &PluginPaths::new(root),
            selected,
            &builtin_status(models::PrivacyModelState::Absent),
            None,
        )
        .unwrap()
    }

    fn absolute_weights(root: &Path) -> (std::path::PathBuf, String) {
        let dir = root.join("weights");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("model.gguf");
        std::fs::write(&path, b"weights").unwrap();
        let text = path.to_string_lossy().to_string();
        (path, text)
    }

    #[test]
    fn model_id_validation_accepts_builtin_and_opaque_plugin_ids() {
        assert!(is_valid_model_id("astrlink-guard"));
        assert!(is_valid_model_id("plugin:demo:v1"));
        // The plugin/model separator is opaque, so extra colons are allowed.
        assert!(is_valid_model_id("plugin:a:b:c"));
        assert!(!is_valid_model_id(""));
        assert!(!is_valid_model_id("plugin:"));
        assert!(!is_valid_model_id("plugin:a b"));
        assert!(!is_valid_model_id("plugin:a\nb"));
        assert!(!is_valid_model_id("other-model"));
    }

    #[test]
    fn catalog_lists_builtin_and_enabled_plugin_models() {
        let root = tempfile::tempdir().unwrap();
        let (weights_path, weights) = absolute_weights(root.path());
        let plugin_dir = root.path().join("plugin");
        std::fs::create_dir_all(&plugin_dir).unwrap();

        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert(
            &db,
            plugin_record(
                "demo",
                "Demo Plugin",
                true,
                &plugin_dir,
                json!({
                    "models": [
                        { "id": "v1", "name": " Model One ", "path": weights },
                        {
                            "id": "v2",
                            "name": "Model Two",
                            "path": weights_path.with_file_name("missing.gguf").to_string_lossy()
                        }
                    ]
                }),
            ),
        );
        insert(
            &db,
            plugin_record(
                "disabled",
                "Disabled Plugin",
                false,
                &plugin_dir,
                json!({"models": [{"id": "v1", "name": "Hidden", "path": weights}]}),
            ),
        );
        let mut no_launcher = plugin_record(
            "no-launcher",
            "No Launcher",
            true,
            &plugin_dir,
            json!({"models": [{"id": "v1", "name": "Ignored", "path": weights}]}),
        );
        no_launcher.contributions = PluginContributions::default();
        insert(&db, no_launcher);

        let catalog = catalog(&db, root.path(), Some("plugin:demo:v1"));

        assert_eq!(catalog.selected.as_deref(), Some("plugin:demo:v1"));
        assert!(catalog.errors.is_empty(), "{:?}", catalog.errors);
        assert_eq!(catalog.models.len(), 3);

        let builtin = &catalog.models[0];
        assert_eq!(builtin.id, models::MODEL_NAME);
        assert_eq!(builtin.name, "AstrLink Guard");
        assert_eq!(builtin.source, "builtin");
        assert_eq!(builtin.state, "absent");
        assert_eq!(builtin.downloaded_bytes, 123);
        assert_eq!(builtin.total_bytes, 456);
        assert!(builtin.runtime_available);
        assert_eq!(builtin.min_score, Some(models::DEFAULT_MIN_SCORE));
        assert!(builtin.path.is_none());
        assert!(builtin.error.is_none());

        let ready = &catalog.models[1];
        assert_eq!(ready.id, "plugin:demo:v1");
        assert_eq!(ready.name, "Model One");
        assert_eq!(ready.source, "plugin");
        assert_eq!(ready.plugin_id.as_deref(), Some("demo"));
        assert_eq!(ready.plugin_name.as_deref(), Some("Demo Plugin"));
        assert_eq!(ready.state, "ready");
        assert_eq!(ready.downloaded_bytes, 0);
        assert_eq!(ready.total_bytes, 0);
        assert!(!ready.runtime_available);
        // No minScore in options: the plugin floor (0.5), not the built-in 0.8.
        assert_eq!(ready.min_score, Some(PLUGIN_MIN_SCORE_FLOOR as f32));
        assert_eq!(
            ready.path.as_deref(),
            Some(weights_path.to_string_lossy().as_ref())
        );
        assert!(ready.error.is_none());

        let missing = &catalog.models[2];
        assert_eq!(missing.id, "plugin:demo:v2");
        assert_eq!(missing.state, "error");
        assert_eq!(missing.error.as_deref(), Some("weights_missing"));

        // Fixed camelCase contract the frontend consumes.
        let value = serde_json::to_value(&catalog).unwrap();
        assert_eq!(value["models"][1]["pluginId"], "demo");
        assert_eq!(value["models"][1]["pluginName"], "Demo Plugin");
        assert_eq!(value["models"][1]["downloadedBytes"], 0);
        assert_eq!(value["models"][1]["totalBytes"], 0);
        assert_eq!(value["models"][1]["runtimeAvailable"], false);
        assert_eq!(value["models"][1]["minScore"], PLUGIN_MIN_SCORE_FLOOR);
        assert_eq!(value["selected"], "plugin:demo:v1");
        assert_eq!(value["errors"], json!([]));
    }

    #[test]
    fn missing_models_is_reported_and_empty_models_is_silent() {
        let root = tempfile::tempdir().unwrap();
        let plugin_dir = root.path().join("plugin");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert(
            &db,
            plugin_record("missing", "Missing Plugin", true, &plugin_dir, json!({})),
        );
        insert(
            &db,
            plugin_record(
                "empty",
                "Empty Plugin",
                true,
                &plugin_dir,
                json!({"models": []}),
            ),
        );

        let catalog = catalog(&db, root.path(), None);
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.errors, vec!["Missing Plugin: models missing"]);
    }

    #[test]
    fn invalid_plugin_options_report_a_generic_error_and_keep_other_plugins() {
        let root = tempfile::tempdir().unwrap();
        let (_weights_path, weights) = absolute_weights(root.path());
        let plugin_dir = root.path().join("plugin");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert(
            &db,
            plugin_record(
                "bad",
                "Bad Plugin",
                true,
                &plugin_dir,
                json!({"models": [{
                    "id": "v1",
                    "name": "Bad",
                    "path": "relative/secret.gguf"
                }]}),
            ),
        );
        insert(
            &db,
            plugin_record(
                "good",
                "Good Plugin",
                true,
                &plugin_dir,
                json!({"models": [{"id": "v1", "name": "Good", "path": weights}]}),
            ),
        );

        let catalog = catalog(&db, root.path(), None);
        assert_eq!(catalog.models.len(), 2);
        assert_eq!(catalog.models[1].id, "plugin:good:v1");
        assert_eq!(catalog.errors, vec!["Bad Plugin: models invalid"]);
        assert!(!catalog.errors[0].contains("relative/secret.gguf"));
    }

    #[test]
    fn malformed_model_options_invalidate_the_whole_plugin_group() {
        let root = tempfile::tempdir().unwrap();
        let (_weights_path, weights) = absolute_weights(root.path());
        let plugin_dir = root.path().join("plugin");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let long_id = "a".repeat(65);
        let cases = [
            ("models-not-array", json!({"models": "nope"})),
            ("item-not-object", json!({"models": [7]})),
            (
                "unknown-field",
                json!({"models": [{
                    "id": "v1", "name": "A", "path": weights, "extra": true
                }]}),
            ),
            (
                "uppercase-id",
                json!({"models": [{"id": "V1", "name": "A", "path": weights}]}),
            ),
            (
                "empty-id",
                json!({"models": [{"id": "", "name": "A", "path": weights}]}),
            ),
            (
                "long-id",
                json!({"models": [{"id": long_id, "name": "A", "path": weights}]}),
            ),
            (
                "blank-name",
                json!({"models": [{"id": "v1", "name": "   ", "path": weights}]}),
            ),
            (
                "duplicate-id",
                json!({"models": [
                    {"id": "v1", "name": "One", "path": weights},
                    {"id": "v1", "name": "Two", "path": weights}
                ]}),
            ),
            (
                "bad-revision",
                json!({"models": [{
                    "id": "v1", "name": "A", "path": weights, "revision": 7
                }]}),
            ),
            (
                "score-too-low",
                json!({"models": [{
                    "id": "v1", "name": "A", "path": weights, "minScore": 0.49
                }]}),
            ),
            (
                "score-one",
                json!({"models": [{
                    "id": "v1", "name": "A", "path": weights, "minScore": 1.0
                }]}),
            ),
            (
                "score-string",
                json!({"models": [{
                    "id": "v1", "name": "A", "path": weights, "minScore": "0.8"
                }]}),
            ),
            (
                "relative-path",
                json!({"models": [{"id": "v1", "name": "A", "path": "model.gguf"}]}),
            ),
        ];

        for (name, options) in cases {
            let db = SqliteDbState::in_memory_for_test().unwrap();
            insert(&db, plugin_record(name, name, true, &plugin_dir, options));
            let catalog = catalog(&db, root.path(), None);
            assert_eq!(
                catalog.models.len(),
                1,
                "{name} must not register any model"
            );
            assert_eq!(
                catalog.errors,
                vec![format!("{name}: models invalid")],
                "{name}"
            );
        }
    }

    #[test]
    fn min_score_zero_floor_and_valid_range_are_accepted() {
        let root = tempfile::tempdir().unwrap();
        let (_weights_path, weights) = absolute_weights(root.path());
        let plugin_dir = root.path().join("plugin");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert(
            &db,
            plugin_record(
                "scores",
                "Scores",
                true,
                &plugin_dir,
                json!({"models": [
                    {"id": "zero-int", "name": "Zero Int", "path": weights, "minScore": 0},
                    {"id": "zero-float", "name": "Zero Float", "path": weights, "minScore": 0.0},
                    {"id": "floor", "name": "Floor", "path": weights, "minScore": 0.5},
                    {"id": "high", "name": "High", "path": weights, "minScore": 0.99}
                ]}),
            ),
        );

        let catalog = catalog(&db, root.path(), None);
        assert!(catalog.errors.is_empty(), "{:?}", catalog.errors);
        let ids = catalog
            .models
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec![
                "astrlink-guard",
                "plugin:scores:zero-int",
                "plugin:scores:zero-float",
                "plugin:scores:floor",
                "plugin:scores:high",
            ]
        );
        let score = |id: &str| {
            catalog
                .models
                .iter()
                .find(|entry| entry.id == id)
                .and_then(|entry| entry.min_score)
        };
        assert_eq!(score("plugin:scores:zero-int"), Some(0.5));
        assert_eq!(score("plugin:scores:zero-float"), Some(0.5));
        assert_eq!(score("plugin:scores:floor"), Some(0.5));
        assert_eq!(score("plugin:scores:high"), Some(0.99));
    }

    #[test]
    fn two_plugins_may_use_the_same_model_id() {
        let root = tempfile::tempdir().unwrap();
        let (_weights_path, weights) = absolute_weights(root.path());
        let plugin_dir = root.path().join("plugin");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        for (id, display) in [("alpha", "Alpha"), ("beta", "Beta")] {
            insert(
                &db,
                plugin_record(
                    id,
                    display,
                    true,
                    &plugin_dir,
                    json!({"models": [{"id": "v1", "name": display, "path": weights}]}),
                ),
            );
        }

        let catalog = catalog(&db, root.path(), None);
        assert!(catalog.errors.is_empty());
        let ids = catalog
            .models
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec!["astrlink-guard", "plugin:alpha:v1", "plugin:beta:v1"]
        );
        assert_eq!(catalog.models[1].name, "Alpha");
        assert_eq!(catalog.models[2].name, "Beta");
    }

    #[test]
    fn old_records_without_a_launcher_register_nothing() {
        let root = tempfile::tempdir().unwrap();
        let (_weights_path, weights) = absolute_weights(root.path());
        let record: InstalledPluginRecord = serde_json::from_value(json!({
            "id": "old",
            "spec": "old",
            "packageName": "old",
            "displayName": "Old",
            "version": "1.0.0",
            "kind": "provider",
            "enabled": true,
            "sourceType": "local",
            "localPath": root.path().join("old"),
            "options": {"models": [{"id": "v1", "name": "Old", "path": weights}]}
        }))
        .unwrap();
        assert!(record.contributions.privacy_models.is_none());

        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert(&db, record);
        let catalog = catalog(&db, root.path(), None);
        assert_eq!(catalog.models.len(), 1);
        assert!(catalog.errors.is_empty());
    }

    // -----------------------------------------------------------------------
    // M4b: plugin process manager

    use std::io::Cursor;
    use std::time::{Duration, Instant};

    fn test_config() -> PluginManagerConfig {
        PluginManagerConfig {
            // Generous timeouts: the test binary runs many tests in parallel,
            // and only the hang tests are supposed to hit a budget.
            load_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(10 * 60),
            cooldown: Duration::from_secs(5),
        }
    }

    /// Most scans only need to prove the happy path; a generous budget keeps
    /// them from racing a loaded test machine without slowing success.
    const TEST_SCAN_BUDGET: Duration = Duration::from_secs(30);

    fn stub_manager(
        root: &Path,
        config: PluginManagerConfig,
    ) -> (PluginModelManager, SqliteDbState) {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        (
            PluginModelManager::with_config(db.clone(), PluginPaths::new(root), config),
            db,
        )
    }

    fn insert_stub_plugin(
        db: &SqliteDbState,
        root: &Path,
        plugin_id: &str,
        model_id: &str,
        mode: &str,
    ) -> String {
        let plugin_dir = root.join(format!("plugin-{plugin_id}"));
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let weights = root.join(format!("{plugin_id}-{model_id}.gguf"));
        std::fs::write(&weights, b"weights").unwrap();
        let mut record = plugin_record(
            plugin_id,
            plugin_id,
            true,
            &plugin_dir,
            json!({"models": [{"id": model_id, "name": model_id, "path": weights}]}),
        );
        record.contributions.privacy_models = Some(PluginPrivacyModelsLauncher {
            command: test_support::stub_executable()
                .to_string_lossy()
                .to_string(),
            args: vec![mode.to_string()],
        });
        insert(db, record);
        format!("plugin:{plugin_id}:{model_id}")
    }

    fn spec_with(command: &str, plugin_dir: &Path) -> PluginModelSpec {
        PluginModelSpec {
            model_id: "plugin:demo:v1".to_string(),
            command: command.to_string(),
            args: vec!["serve".to_string()],
            plugin_dir: plugin_dir.to_path_buf(),
            weights_path: Some(plugin_dir.join("weights.bin")),
            min_score: PLUGIN_MIN_SCORE_FLOOR as f32,
            label_kinds: None,
            rule_pack: None,
        }
    }

    fn response_frame(spans: &[(i32, i32, f32, &[u8])]) -> Vec<u8> {
        let mut frame = Vec::new();
        frame.extend_from_slice(&0_u32.to_le_bytes());
        frame.extend_from_slice(&(spans.len() as u32).to_le_bytes());
        for (start, end, score, label) in spans {
            frame.extend_from_slice(&start.to_le_bytes());
            frame.extend_from_slice(&end.to_le_bytes());
            frame.extend_from_slice(&score.to_le_bytes());
            frame.push(label.len() as u8);
            frame.extend_from_slice(label);
        }
        frame
    }

    #[test]
    fn plugin_manager_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PluginModelManager>();
    }

    #[test]
    fn launcher_resolution_stays_inside_the_plugin_directory() {
        let root = tempfile::tempdir().unwrap();
        let plugin_dir = root.path().join("plugin");
        std::fs::create_dir_all(plugin_dir.join("bin")).unwrap();
        std::fs::write(plugin_dir.join("bin").join("detector"), b"stub").unwrap();
        let outside_dir = root.path().join("outside");
        std::fs::create_dir_all(&outside_dir).unwrap();
        let outside = outside_dir.join("detector");
        std::fs::write(&outside, b"stub").unwrap();

        let inside = spec_with("bin/detector", &plugin_dir);
        let plan = plan_launcher(&inside).unwrap();
        assert_eq!(
            plan.program,
            LauncherProgram::Path(
                plugin_dir
                    .join("bin")
                    .join("detector")
                    .canonicalize()
                    .unwrap()
            )
        );
        assert_eq!(
            plan.args,
            vec![
                OsString::from("serve"),
                OsString::from(inside.weights_path.as_ref().unwrap())
            ]
        );

        let escape = spec_with("../outside/detector", &plugin_dir);
        assert!(plan_launcher(&escape).is_err());

        let absolute = spec_with(&outside.to_string_lossy(), &plugin_dir);
        assert_eq!(
            plan_launcher(&absolute).unwrap().program,
            LauncherProgram::Path(outside.clone())
        );

        let bare = spec_with("node", &plugin_dir);
        assert_eq!(
            plan_launcher(&bare).unwrap().program,
            LauncherProgram::Name("node".to_string())
        );

        let empty = spec_with("   ", &plugin_dir);
        assert!(plan_launcher(&empty).is_err());
    }

    #[test]
    fn codec_round_trips_a_multi_text_batch() {
        let texts = ["first Alice", "second bob@example.com"];
        let frame = encode_scan_requests(&texts);
        let mut expected = Vec::new();
        expected.extend_from_slice(&2_u32.to_le_bytes());
        for text in texts {
            expected.extend_from_slice(&(text.len() as u32).to_le_bytes());
            expected.extend_from_slice(text.as_bytes());
        }
        assert_eq!(frame, expected);

        let mut response = Vec::new();
        response.extend_from_slice(&0_u32.to_le_bytes());
        // Group one: one span covering "Alice".
        response.extend_from_slice(&1_u32.to_le_bytes());
        response.extend_from_slice(&6_i32.to_le_bytes());
        response.extend_from_slice(&11_i32.to_le_bytes());
        response.extend_from_slice(&0.9_f32.to_le_bytes());
        response.push(b"email".len() as u8);
        response.extend_from_slice(b"email");
        // Group two: the second text is clean.
        response.extend_from_slice(&0_u32.to_le_bytes());

        let groups = decode_scan_responses(&mut Cursor::new(response), &texts).unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(
            groups[0],
            vec![WireSpan {
                start: 6,
                end: 11,
                score: 0.9,
                label: "email".to_string(),
            }]
        );
        assert!(groups[1].is_empty());
    }

    #[test]
    fn codec_decodes_success_and_rejects_malformed_frames() {
        let text = "hello Alice";
        let mut success = Cursor::new(response_frame(&[(6, 11, 0.9, b"private_person")]));
        assert_eq!(
            decode_scan_response(&mut success, text).unwrap(),
            vec![WireSpan {
                start: 6,
                end: 11,
                score: 0.9,
                label: "private_person".to_string(),
            }]
        );

        let mut error = Vec::new();
        error.extend_from_slice(&1_u32.to_le_bytes());
        error.extend_from_slice(&4_u32.to_le_bytes());
        error.extend_from_slice(b"boom");
        assert!(decode_scan_response(&mut Cursor::new(error), text).is_err());

        let mut truncated = Vec::new();
        truncated.extend_from_slice(&0_u32.to_le_bytes());
        truncated.extend_from_slice(&1_u32.to_le_bytes());
        assert!(decode_scan_response(&mut Cursor::new(truncated), text).is_err());

        let mut huge_count = Vec::new();
        huge_count.extend_from_slice(&0_u32.to_le_bytes());
        huge_count.extend_from_slice(&(MAX_RESPONSE_SPANS + 1).to_le_bytes());
        assert!(decode_scan_response(&mut Cursor::new(huge_count), text).is_err());

        let mut huge_message = Vec::new();
        huge_message.extend_from_slice(&1_u32.to_le_bytes());
        huge_message.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_scan_response(&mut Cursor::new(huge_message), text).is_err());

        let mut unknown_status = Vec::new();
        unknown_status.extend_from_slice(&2_u32.to_le_bytes());
        assert!(decode_scan_response(&mut Cursor::new(unknown_status), text).is_err());

        let invalid_utf8 = response_frame(&[(0, 5, 0.9, &b"\xff"[..])]);
        assert!(decode_scan_response(&mut Cursor::new(invalid_utf8), text).is_err());

        for (start, end) in [(0, 12), (5, 4), (-1, 5)] {
            let frame = response_frame(&[(start, end, 0.9, b"email")]);
            assert!(
                decode_scan_response(&mut Cursor::new(frame), text).is_err(),
                "bounds {start}..{end}"
            );
        }

        // `é` is two bytes; offset 1 is not a character boundary.
        let unicode = "é";
        let frame = response_frame(&[(0, 1, 0.9, b"email")]);
        assert!(decode_scan_response(&mut Cursor::new(frame), unicode).is_err());

        for score in [1.5_f32, -0.1, f32::NAN, f32::INFINITY] {
            let frame = response_frame(&[(0, 5, score, b"email")]);
            assert!(
                decode_scan_response(&mut Cursor::new(frame), text).is_err(),
                "score {score}"
            );
        }
    }

    #[test]
    fn codec_encodes_one_text_count_and_byte_length() {
        let frame = encode_scan_request("héllo");
        assert_eq!(&frame[0..4], &1_u32.to_le_bytes());
        assert_eq!(&frame[4..8], &("héllo".len() as u32).to_le_bytes());
        assert_eq!(&frame[8..], "héllo".as_bytes());
    }

    #[test]
    fn span_mapping_drops_unknown_labels_and_applies_the_host_threshold() {
        let spans = map_plugin_spans(
            vec![
                WireSpan {
                    start: 0,
                    end: 1,
                    score: 0.9,
                    label: "url".to_string(),
                },
                WireSpan {
                    start: 0,
                    end: 1,
                    score: 0.9,
                    label: "email".to_string(),
                },
                WireSpan {
                    start: 2,
                    end: 3,
                    score: 0.4,
                    label: "private_person".to_string(),
                },
            ],
            0.5,
        );
        assert_eq!(
            spans,
            vec![models::ModelSpan {
                start: 0,
                end: 1,
                kind: "EMAIL".to_string(),
                score: 0.9,
            }]
        );
    }

    #[test]
    fn span_mapping_accepts_magpie_canonical_plugin_labels() {
        // A `pf-serve` plugin may emit Magpie's canonical labels; decode the
        // wire frame and map it exactly as the request path does.
        let text = "phone email account secret";
        let frame = response_frame(&[
            (0, 5, 0.9, b"private_phone"),
            (6, 11, 0.9, b"private_email"),
            (12, 19, 0.9, b"account_number"),
            (20, 26, 0.9, b"secret"),
        ]);
        let spans = decode_scan_response(&mut Cursor::new(frame), text).unwrap();
        let mapped = map_plugin_spans(spans, 0.5);
        assert_eq!(
            mapped.iter().map(|span| span.kind.as_str()).collect::<Vec<_>>(),
            vec!["PHONE", "EMAIL", "ACCOUNT", "SECRET"]
        );
        assert_eq!(&text[mapped[0].start..mapped[0].end], "phone");
    }

    #[test]
    fn plugin_manager_scans_with_the_real_stub() {
        let root = tempfile::tempdir().unwrap();
        let (manager, db) = stub_manager(root.path(), test_config());
        let model = insert_stub_plugin(&db, root.path(), "demo", "v1", "ok");

        let text = "Hello Alice and Bob";
        let scan = manager.scan(&model, text, 0.5, TEST_SCAN_BUDGET).unwrap();
        assert!(!scan.timed_out);
        assert!(!scan.truncated);
        assert_eq!(scan.spans.len(), 1);
        let span = &scan.spans[0];
        assert_eq!(span.kind, "PRIVATE_PERSON");
        assert_eq!(&text[span.start..span.end], "Alice");
        assert!((span.score - 0.98).abs() < f32::EPSILON);
        assert!(manager.is_ready(&model));

        // The host filters once more even if the plugin ignored min_score.
        let scan = manager.scan(&model, text, 0.99, TEST_SCAN_BUDGET).unwrap();
        assert!(scan.spans.is_empty());
        assert!(manager.is_ready(&model));
    }

    #[test]
    fn plugin_manager_load_hang_keeps_loading_after_budget() {
        let root = tempfile::tempdir().unwrap();
        let config = PluginManagerConfig {
            load_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(60),
            cooldown: Duration::from_secs(5),
        };
        let (manager, db) = stub_manager(root.path(), config);
        let model = insert_stub_plugin(&db, root.path(), "loadhang", "v1", "loadhang");

        let error = manager
            .scan(&model, "Alice", 0.5, Duration::from_millis(200))
            .unwrap_err();
        assert_eq!(error, models::PrivacyModelError::Timeout);
        assert!(!manager.is_ready(&model));
        {
            let shared = manager.inner.lock();
            let process = shared.process.as_ref().expect("process is still loading");
            assert_eq!(process.status, ProcessStatus::Loading);
        }
        manager.stop();
        assert!(!manager.is_ready(&model));
        assert!(manager.inner.lock().process.is_none());
    }

    #[test]
    fn plugin_manager_load_error_reports_load_and_cools_down() {
        let root = tempfile::tempdir().unwrap();
        let (manager, db) = stub_manager(root.path(), test_config());
        let model = insert_stub_plugin(&db, root.path(), "loaderror", "v1", "loaderror");

        let error = manager
            .scan(&model, "Alice", 0.5, TEST_SCAN_BUDGET)
            .unwrap_err();
        assert_eq!(
            error,
            models::PrivacyModelError::Load("plugin failed to load".into())
        );
        assert!(!manager.is_ready(&model));

        let started = Instant::now();
        let error = manager
            .scan(&model, "Alice", 0.5, Duration::from_secs(5))
            .unwrap_err();
        assert!(matches!(
            error,
            models::PrivacyModelError::RuntimeUnavailable(_)
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn plugin_manager_request_hang_times_out_kills_and_cools_down() {
        let root = tempfile::tempdir().unwrap();
        let (manager, db) = stub_manager(root.path(), test_config());
        let model = insert_stub_plugin(&db, root.path(), "hang", "v1", "hang");

        // A loaded test machine can spend the first budget while the stub is
        // still starting. Keep retrying: once it is ready the request is sent,
        // hangs, and the scan kills the process.
        let overall_deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let error = manager
                .scan(&model, "Alice", 0.5, Duration::from_secs(1))
                .unwrap_err();
            assert_eq!(error, models::PrivacyModelError::Timeout);
            if manager.inner.lock().process.is_none() {
                break;
            }
            assert!(
                Instant::now() < overall_deadline,
                "the hanging request was never sent"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!manager.is_ready(&model));

        let error = manager
            .scan(&model, "Alice", 0.5, TEST_SCAN_BUDGET)
            .unwrap_err();
        assert!(matches!(
            error,
            models::PrivacyModelError::RuntimeUnavailable(_)
        ));
    }

    #[test]
    fn plugin_manager_crash_and_bad_frame_are_inference_errors_with_cooldown() {
        for mode in ["crash", "badframe"] {
            let root = tempfile::tempdir().unwrap();
            let (manager, db) = stub_manager(root.path(), test_config());
            let model = insert_stub_plugin(&db, root.path(), mode, "v1", mode);

            let error = manager
                .scan(&model, "Alice", 0.5, TEST_SCAN_BUDGET)
                .unwrap_err();
            assert_eq!(error, inference_error(), "{mode}");
            assert!(!manager.is_ready(&model), "{mode}");

            let error = manager
                .scan(&model, "Alice", 0.5, TEST_SCAN_BUDGET)
                .unwrap_err();
            assert!(
                matches!(error, models::PrivacyModelError::RuntimeUnavailable(_)),
                "{mode}: {error:?}"
            );
        }
    }

    #[test]
    fn plugin_manager_never_exposes_stderr() {
        let root = tempfile::tempdir().unwrap();
        let (manager, db) = stub_manager(root.path(), test_config());
        let model = insert_stub_plugin(&db, root.path(), "stderr", "v1", "stderr");

        let scan = manager
            .scan(&model, "Hello Alice", 0.5, TEST_SCAN_BUDGET)
            .unwrap();
        assert_eq!(scan.spans.len(), 1);

        // Kill the child behind the worker so the next scan fails while the
        // secret is still sitting in the stderr pipe.
        let child = manager
            .inner
            .lock()
            .process
            .as_ref()
            .map(|process| Arc::clone(&process.child))
            .expect("ready process");
        let _ = child.lock().unwrap().kill();

        let error = manager
            .scan(&model, "Hello Alice", 0.5, Duration::from_secs(2))
            .unwrap_err();
        let rendered = format!("{error} {error:?}");
        assert!(!rendered.contains("SECRET-STDERR"), "{rendered}");
    }

    #[test]
    fn plugin_manager_unloads_an_idle_process() {
        let root = tempfile::tempdir().unwrap();
        let config = PluginManagerConfig {
            load_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_millis(100),
            cooldown: Duration::from_secs(5),
        };
        let (manager, db) = stub_manager(root.path(), config);
        let model = insert_stub_plugin(&db, root.path(), "idle", "v1", "ok");

        manager
            .scan(&model, "Alice", 0.5, TEST_SCAN_BUDGET)
            .unwrap();
        assert!(manager.is_ready(&model));

        let deadline = Instant::now() + Duration::from_secs(5);
        while manager.is_ready(&model) {
            assert!(
                Instant::now() < deadline,
                "the idle plugin process was not unloaded"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(manager.inner.lock().process.is_none());
    }

    #[test]
    fn plugin_manager_switches_models_without_leaving_the_old_process() {
        let root = tempfile::tempdir().unwrap();
        let (manager, db) = stub_manager(root.path(), test_config());
        let first = insert_stub_plugin(&db, root.path(), "alpha", "v1", "ok");
        let second = insert_stub_plugin(&db, root.path(), "beta", "v1", "ok");

        manager
            .scan(&first, "Alice", 0.5, TEST_SCAN_BUDGET)
            .unwrap();
        assert!(manager.is_ready(&first));

        manager
            .scan(&second, "Alice", 0.5, TEST_SCAN_BUDGET)
            .unwrap();
        assert!(manager.is_ready(&second));
        assert!(!manager.is_ready(&first));

        manager
            .scan(&first, "Alice", 0.5, TEST_SCAN_BUDGET)
            .unwrap();
        assert!(manager.is_ready(&first));
        assert!(!manager.is_ready(&second));
    }

    #[test]
    fn plugin_manager_truncates_oversized_text_without_starting_a_process() {
        let root = tempfile::tempdir().unwrap();
        let (manager, db) = stub_manager(root.path(), test_config());
        let model = insert_stub_plugin(&db, root.path(), "big", "v1", "ok");
        let text = "a".repeat(MAX_SCAN_TEXT_BYTES + 1);

        let scan = manager.scan(&model, &text, 0.5, TEST_SCAN_BUDGET).unwrap();
        assert!(scan.truncated);
        assert!(scan.spans.is_empty());
        assert!(!scan.timed_out);
        assert!(manager.inner.lock().process.is_none());
    }

    #[test]
    fn plugin_manager_requires_weights_and_respects_plugin_state() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let plugin_dir = root.path().join("plugin");
        std::fs::create_dir_all(&plugin_dir).unwrap();

        let mut missing = plugin_record(
            "missing",
            "Missing",
            true,
            &plugin_dir,
            json!({"models": [{
                "id": "v1",
                "name": "Missing",
                "path": root.path().join("missing.gguf")
            }]}),
        );
        missing.contributions.privacy_models = Some(PluginPrivacyModelsLauncher {
            command: test_support::stub_executable()
                .to_string_lossy()
                .to_string(),
            args: vec!["ok".to_string()],
        });
        insert(&db, missing);

        let (_weights_path, weights) = absolute_weights(root.path());
        let mut disabled = plugin_record(
            "disabled",
            "Disabled",
            false,
            &plugin_dir,
            json!({"models": [{"id": "v1", "name": "Disabled", "path": weights}]}),
        );
        disabled.contributions.privacy_models = Some(PluginPrivacyModelsLauncher {
            command: test_support::stub_executable()
                .to_string_lossy()
                .to_string(),
            args: vec!["ok".to_string()],
        });
        insert(&db, disabled);

        let manager = PluginModelManager::new(db, PluginPaths::new(root.path()));
        assert_eq!(
            manager.scan("plugin:missing:v1", "Alice", 0.5, Duration::from_secs(1)),
            Err(models::PrivacyModelError::NotDownloaded)
        );
        for model in ["plugin:disabled:v1", "plugin:none:v1", models::MODEL_NAME] {
            let error = manager
                .scan(model, "Alice", 0.5, Duration::from_secs(1))
                .unwrap_err();
            assert!(
                matches!(error, models::PrivacyModelError::RuntimeUnavailable(_)),
                "{model}: {error:?}"
            );
        }
    }

    #[test]
    fn plugin_manager_stop_ends_the_process_and_can_start_again() {
        let root = tempfile::tempdir().unwrap();
        let (manager, db) = stub_manager(root.path(), test_config());
        let model = insert_stub_plugin(&db, root.path(), "restart", "v1", "ok");

        manager
            .scan(&model, "Alice", 0.5, TEST_SCAN_BUDGET)
            .unwrap();
        assert!(manager.is_ready(&model));
        manager.stop();
        assert!(!manager.is_ready(&model));
        assert!(manager.inner.lock().process.is_none());

        manager
            .scan(&model, "Alice", 0.5, TEST_SCAN_BUDGET)
            .unwrap();
        assert!(manager.is_ready(&model));
    }

    fn rule_category(id: &str, name: PluginLocalizedText, label: &str, on: bool) -> PluginPrivacyRuleCategory {
        PluginPrivacyRuleCategory {
            id: id.to_string(),
            name,
            summary: PluginLocalizedText::from_text(format!("Summary for {label}")),
            label: label.to_string(),
            on,
        }
    }

    fn rule_manifest(command: &str) -> PluginPrivacyRulesManifest {
        PluginPrivacyRulesManifest {
            command: command.to_string(),
            args: vec!["--quiet".to_string(), "--rules".to_string()],
            name: PluginLocalizedText::from_text("Rules Pack"),
            summary: PluginLocalizedText::from_text("Detects regulated ids"),
            categories: vec![
                rule_category(
                    "uscc",
                    PluginLocalizedText(BTreeMap::from([
                        ("zh".to_string(), "统一社会信用代码".to_string()),
                        ("en".to_string(), "USCC".to_string()),
                    ])),
                    "USCC",
                    true,
                ),
                rule_category("plate", PluginLocalizedText(BTreeMap::new()), "PLATE", false),
            ],
        }
    }

    fn rule_record(
        id: &str,
        package_name: &str,
        display_name: &str,
        enabled: bool,
        plugin_dir: &Path,
        command: &str,
    ) -> InstalledPluginRecord {
        InstalledPluginRecord {
            id: id.to_string(),
            spec: format!("local:{id}"),
            package_name: package_name.to_string(),
            display_name: display_name.to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Extension,
            enabled,
            source_type: "local".to_string(),
            local_path: plugin_dir.to_string_lossy().to_string(),
            contributions: PluginContributions {
                has_privacy_rules: true,
                ..PluginContributions::default()
            },
            privacy_rules: Some(rule_manifest(command)),
            ..InstalledPluginRecord::default()
        }
    }

    #[test]
    fn catalog_lists_enabled_rule_packs_with_categories_and_keeps_them_out_of_models() {
        let root = tempfile::tempdir().unwrap();
        let (_weights_path, weights) = absolute_weights(root.path());
        let rules_dir = root.path().join("rules");
        std::fs::create_dir_all(&rules_dir).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();

        insert(
            &db,
            rule_record(
                "rules",
                "privacy-rules-demo",
                "Rules Plugin",
                true,
                &rules_dir,
                "bin/detect",
            ),
        );
        insert(
            &db,
            rule_record(
                "disabled-rules",
                "disabled-rules",
                "Disabled Rules",
                false,
                &rules_dir,
                "bin/detect",
            ),
        );
        insert(
            &db,
            rule_record(
                "fallback-rules",
                "Bad Package!",
                "Fallback Rules",
                true,
                &rules_dir,
                "bin/detect",
            ),
        );
        // A record that still carries privacyModels next to privacyRules is a
        // rule pack, not a model, matching Magpie.
        let mut combined = plugin_record(
            "combo",
            "Combo Plugin",
            true,
            &rules_dir,
            json!({"models": [{"id": "v1", "name": "Ignored", "path": weights}]}),
        );
        combined.package_name = "combo-pack".to_string();
        combined.privacy_rules = Some(rule_manifest("bin/detect"));
        combined.contributions.has_privacy_rules = true;
        insert(&db, combined);
        insert(
            &db,
            plugin_record(
                "model",
                "Model Plugin",
                true,
                &rules_dir,
                json!({"models": [{"id": "v1", "name": "Model One", "path": weights}]}),
            ),
        );

        let catalog = catalog(&db, root.path(), None);
        assert_eq!(catalog.models.len(), 2, "{:?}", catalog.models);
        assert_eq!(catalog.models[1].id, "plugin:model:v1");

        let ids: Vec<&str> = catalog.rule_packs.iter().map(|pack| pack.id.as_str()).collect();
        assert!(ids.contains(&"plugin:privacy-rules-demo"), "{ids:?}");
        assert!(ids.contains(&"plugin:combo-pack"), "{ids:?}");
        assert!(!ids.contains(&"plugin:disabled-rules"), "{ids:?}");
        assert_eq!(catalog.rule_packs.len(), 3, "{ids:?}");
        let fallback = catalog
            .rule_packs
            .iter()
            .find(|pack| pack.id.starts_with("plugin:path-"))
            .expect("package fallback identity");
        assert_eq!(fallback.id.len(), "plugin:path-".len() + 16);

        let pack = catalog
            .rule_packs
            .iter()
            .find(|pack| pack.id == "plugin:privacy-rules-demo")
            .expect("enabled pack");
        assert_eq!(pack.plugin_id, "rules");
        assert_eq!(pack.plugin_name, "Rules Plugin");
        assert_eq!(pack.name.get("en").map(String::as_str), Some("Rules Pack"));
        assert_eq!(pack.summary.get("en").map(String::as_str), Some("Detects regulated ids"));
        assert_eq!(pack.categories.len(), 2);
        assert_eq!(pack.categories[0].id, "plugin:privacy-rules-demo:uscc");
        assert_eq!(pack.categories[0].label, "USCC");
        assert!(pack.categories[0].on);
        assert_eq!(
            pack.categories[0].name.get("zh").map(String::as_str),
            Some("统一社会信用代码")
        );
        assert_eq!(pack.categories[1].id, "plugin:privacy-rules-demo:plate");
        // Missing localized category names fall back to the label on `en`.
        assert_eq!(pack.categories[1].name.get("en").map(String::as_str), Some("PLATE"));
        assert!(!pack.categories[1].on);

        let value = serde_json::to_value(&catalog).unwrap();
        assert_eq!(value["rulePacks"][0]["pluginId"], "rules");
        assert_eq!(value["rulePacks"][0]["pluginName"], "Rules Plugin");
        assert_eq!(
            value["rulePacks"][0]["categories"][0]["id"],
            "plugin:privacy-rules-demo:uscc"
        );
        assert_eq!(value["rulePacks"][0]["categories"][0]["on"], true);
        assert_eq!(value["rulePacks"][0]["categories"][1]["on"], false);
    }

    #[test]
    fn rule_pack_launcher_is_confined_to_the_plugin_directory_and_weightless() {
        let root = tempfile::tempdir().unwrap();
        let plugin_dir = root.path().join("plugin");
        std::fs::create_dir_all(plugin_dir.join("bin")).unwrap();
        std::fs::write(plugin_dir.join("bin").join("detect"), b"stub").unwrap();
        let outside_dir = root.path().join("outside");
        std::fs::create_dir_all(&outside_dir).unwrap();
        let outside = outside_dir.join("detect");
        std::fs::write(&outside, b"stub").unwrap();

        let labels = HashMap::from([("USCC".to_string(), "USCC".to_string())]);
        let mut spec = PluginModelSpec {
            model_id: "rules:plugin:demo".to_string(),
            command: "bin/detect".to_string(),
            args: vec!["--quiet".to_string(), "--rules".to_string()],
            plugin_dir: plugin_dir.clone(),
            weights_path: None,
            min_score: PLUGIN_MIN_SCORE_FLOOR as f32,
            label_kinds: Some(labels),
            rule_pack: None,
        };
        let plan = plan_launcher(&spec).unwrap();
        assert_eq!(
            plan.program,
            LauncherProgram::Path(
                plugin_dir.join("bin").join("detect").canonicalize().unwrap()
            )
        );
        assert_eq!(
            plan.args,
            vec![OsString::from("--quiet"), OsString::from("--rules")]
        );

        for rejected in [
            outside.to_string_lossy().to_string(),
            "../outside/detect".to_string(),
            "bin/missing".to_string(),
            "node".to_string(),
            "   ".to_string(),
        ] {
            spec.command = rejected.clone();
            assert!(plan_launcher(&spec).is_err(), "command {rejected:?}");
        }
    }

    #[test]
    fn rule_pack_span_mapping_keeps_only_declared_labels() {
        let spec = PluginModelSpec {
            model_id: "rules:plugin:demo".to_string(),
            command: "bin/detect".to_string(),
            args: Vec::new(),
            plugin_dir: PathBuf::new(),
            weights_path: None,
            min_score: PLUGIN_MIN_SCORE_FLOOR as f32,
            label_kinds: Some(HashMap::from([(
                "PRIVATE_PERSON".to_string(),
                "PRIVATE_PERSON".to_string(),
            )])),
            rule_pack: None,
        };
        let spans = map_plugin_spans_raw(
            vec![
                WireSpan {
                    start: 0,
                    end: 5,
                    score: 0.9,
                    label: "PRIVATE_PERSON".to_string(),
                },
                WireSpan {
                    start: 6,
                    end: 11,
                    score: 0.8,
                    label: "private_person".to_string(),
                },
                WireSpan {
                    start: 12,
                    end: 17,
                    score: 0.9,
                    label: "EMAIL".to_string(),
                },
                WireSpan {
                    start: 18,
                    end: 20,
                    score: 0.9,
                    label: "USCC".to_string(),
                },
            ],
            &spec,
        );
        assert_eq!(
            spans,
            vec![
                models::ModelSpan {
                    start: 0,
                    end: 5,
                    kind: "PRIVATE_PERSON".to_string(),
                    score: 0.9,
                },
                models::ModelSpan {
                    start: 6,
                    end: 11,
                    kind: "PRIVATE_PERSON".to_string(),
                    score: 0.8,
                },
            ]
        );
    }

    #[test]
    fn duplicate_rule_pack_ids_fail_closed_while_still_listed_once() {
        let root = tempfile::tempdir().unwrap();
        let rules_dir = root.path().join("rules");
        std::fs::create_dir_all(rules_dir.join("bin")).unwrap();
        std::fs::write(rules_dir.join("bin").join("detect"), b"stub").unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert(
            &db,
            rule_record("one", "same-pack", "One", true, &rules_dir, "bin/detect"),
        );
        insert(
            &db,
            rule_record("two", "same-pack", "Two", true, &rules_dir, "bin/detect"),
        );

        let catalog = catalog(&db, root.path(), None);
        assert_eq!(catalog.rule_packs.len(), 1);
        assert_eq!(catalog.rule_packs[0].id, "plugin:same-pack");
        assert_eq!(catalog.rule_packs[0].categories.len(), 2);

        let specs = load_plugin_specs(&db, &PluginPaths::new(root.path()));
        let pack_spec = specs
            .iter()
            .find(|spec| spec.model_id == "rules:plugin:same-pack")
            .expect("rule pack spec");
        assert!(pack_spec.command.is_empty(), "conflict must fail closed");

        let manager = PluginModelManager::new(db, PluginPaths::new(root.path()));
        let error = manager
            .scan(
                "rules:plugin:same-pack",
                "Alice",
                PLUGIN_MIN_SCORE_FLOOR as f32,
                Duration::from_secs(1),
            )
            .unwrap_err();
        assert!(matches!(error, models::PrivacyModelError::RuntimeUnavailable(_)));
    }

}
