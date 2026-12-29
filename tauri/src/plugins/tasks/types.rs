//! Declarative task-script, scheduled-task and notification DTOs.
//!
//! Everything here is `camelCase` on the wire, matching the plugin frontend and
//! the Agent2API task-plugin format. Values are stored in `plugin_entity` rows,
//! so unknown fields are tolerated by serde and no schema migration is needed.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::settings::proxy_pool::ProxySelection;

use super::cron;

pub const HEADER_MARKER: &str = "@ai-toolbox-task-plugin";
/// Header marker used by Agent2API task plugins. Files from either project can
/// be imported; export always writes [`HEADER_MARKER`].
pub const LEGACY_HEADER_MARKER: &str = "@agent2api-task-plugin";
pub const MAX_SCRIPT_BYTES: usize = 256 * 1024;
pub const MAX_FIELDS: usize = 64;
pub const MAX_ACTIONS: usize = 16;
pub const MAX_STATUS_FIELDS: usize = 16;
pub const MAX_DOMAINS: usize = 32;
pub const DEFAULT_TIMEOUT_SECS: u32 = 60;
pub const DEFAULT_TELEGRAM_API_BASE: &str = "https://api.telegram.org";
pub const DEFAULT_BARK_SERVER_URL: &str = "https://api.day.app";
pub const DEFAULT_CAPTCHA_TIMEOUT_SECS: u32 = 60;
pub const MIN_CAPTCHA_TIMEOUT_SECS: u32 = 10;
pub const MAX_CAPTCHA_TIMEOUT_SECS: u32 = 180;
/// Upper bound for the user-managed notification channel list.
pub const MAX_NOTIFY_CHANNELS: usize = 30;
/// Upper bound for automatic retries after a scheduled failure.
pub const MAX_TASK_RETRIES: u32 = 5;
/// Default delay between a failed scheduled run and its automatic retry.
pub const DEFAULT_RETRY_DELAY_MINUTES: u32 = 10;
/// Lower bound for the retry delay in minutes.
pub const MIN_RETRY_DELAY_MINUTES: u32 = 1;
/// Upper bound for the retry delay in minutes.
pub const MAX_RETRY_DELAY_MINUTES: u32 = 180;
/// Upper bound for the random scheduling offset (`jitterMinutes`) in minutes.
pub const MAX_JITTER_MINUTES: u32 = 60;

fn default_version() -> String {
    "0.1.0".to_string()
}

fn default_true() -> bool {
    true
}

fn default_timeout_secs() -> u32 {
    DEFAULT_TIMEOUT_SECS
}

fn default_retry_delay_minutes() -> u32 {
    DEFAULT_RETRY_DELAY_MINUTES
}

fn default_group() -> String {
    "basic".to_string()
}

fn default_variant() -> String {
    "outline".to_string()
}

fn default_placement() -> String {
    "footer".to_string()
}

fn default_telegram_api_base() -> String {
    DEFAULT_TELEGRAM_API_BASE.to_string()
}

fn default_bark_server_url() -> String {
    DEFAULT_BARK_SERVER_URL.to_string()
}

fn default_captcha_timeout_secs() -> u32 {
    DEFAULT_CAPTCHA_TIMEOUT_SECS
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldOption {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldCondition {
    pub key: String,
    pub equals: String,
}

/// One declarative form field of a task script.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFieldDef {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub field_type: String,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
    /// Secret fields are encrypted at rest and never returned as plain values.
    #[serde(default)]
    pub secret: bool,
    #[serde(default = "default_group")]
    pub group: String,
    #[serde(default)]
    pub default_value: Option<Value>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub options: Vec<FieldOption>,
    #[serde(default)]
    pub when: Option<FieldCondition>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskActionDef {
    pub id: String,
    pub label: String,
    #[serde(default = "default_variant")]
    pub variant: String,
    #[serde(default = "default_placement")]
    pub placement: String,
    #[serde(default)]
    pub attach_to_field: Option<String>,
    #[serde(default)]
    pub confirm: Option<String>,
    #[serde(default)]
    pub cooldown_seconds: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatusFieldDef {
    pub key: String,
    pub label: String,
}

/// How a task is scheduled. Cron expressions use exactly five fields and are
/// evaluated in the configured IANA timezone, or the local timezone when none
/// is set; intervals are pure fixed delays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TaskSchedule {
    Cron {
        expr: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    Interval {
        minutes: u32,
    },
}

impl Default for TaskSchedule {
    fn default() -> Self {
        Self::Cron {
            expr: "0 9 * * *".to_string(),
            timezone: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskRunner {
    #[default]
    Sandbox,
    Host,
    Event,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskSource {
    #[default]
    Script,
    Manifest,
    Dynamic,
}

/// Declarative contract for the task-level persistent built-in browser session.
///
/// A task that declares `browserCapture` can open an isolated persistent
/// WebView window, let the user sign in, and capture cookies / user agent /
/// selected `localStorage` entries for the task script.
pub const MAX_BROWSER_CAPTURE_STORAGE_KEYS: usize = 16;
pub const MAX_BROWSER_CAPTURE_STORAGE_KEY_LEN: usize = 64;
pub const MAX_BROWSER_CAPTURE_ENTRY_PATH_LEN: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskBrowserCaptureConfig {
    /// Form field key holding the target site base URL (default `baseUrl`).
    pub url_field: String,
    /// Relative path opened in the built-in browser (default `/console`).
    pub entry_path: String,
    /// `localStorage` keys captured from the target origin.
    pub local_storage_keys: Vec<String>,
    /// Task action invoked automatically after the user closes the window.
    pub on_capture_action: String,
}

impl Default for TaskBrowserCaptureConfig {
    fn default() -> Self {
        Self {
            url_field: "baseUrl".to_string(),
            entry_path: "/console".to_string(),
            local_storage_keys: Vec::new(),
            on_capture_action: "sync_browser_session".to_string(),
        }
    }
}

impl TaskBrowserCaptureConfig {
    /// Validate and normalize the manifest-provided browser capture contract.
    pub fn validate_and_normalize(&mut self) -> Result<(), String> {
        self.url_field = self.url_field.trim().to_string();
        if !valid_identifier(&self.url_field) {
            return Err(format!(
                "browserCapture.urlField is invalid: {}",
                self.url_field
            ));
        }
        self.entry_path = self.entry_path.trim().to_string();
        if self.entry_path.is_empty()
            || !self.entry_path.starts_with('/')
            || self.entry_path.chars().count() > MAX_BROWSER_CAPTURE_ENTRY_PATH_LEN
            || self.entry_path.chars().any(char::is_control)
            || self.entry_path.contains("..")
        {
            return Err(
                "browserCapture.entryPath must start with \"/\", be at most 256 characters and must not contain \"..\" or control characters"
                    .to_string(),
            );
        }
        if self.local_storage_keys.len() > MAX_BROWSER_CAPTURE_STORAGE_KEYS {
            return Err(format!(
                "browserCapture.localStorageKeys may declare at most {MAX_BROWSER_CAPTURE_STORAGE_KEYS} keys"
            ));
        }
        let mut keys = Vec::new();
        for raw in &self.local_storage_keys {
            let key = raw.trim().to_string();
            if key.is_empty()
                || key.chars().count() > MAX_BROWSER_CAPTURE_STORAGE_KEY_LEN
                || key.chars().any(char::is_control)
            {
                return Err(format!(
                    "Invalid browserCapture.localStorageKeys entry: {raw}"
                ));
            }
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        self.local_storage_keys = keys;
        self.on_capture_action = self.on_capture_action.trim().to_string();
        if !valid_identifier(&self.on_capture_action) {
            return Err(format!(
                "browserCapture.onCaptureAction is invalid: {}",
                self.on_capture_action
            ));
        }
        Ok(())
    }
}

/// A local or imported declarative task script.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskScriptRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub default_schedule: TaskSchedule,
    #[serde(default = "default_timeout_secs")]
    pub default_timeout_secs: u32,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub declares_notify: bool,
    #[serde(default)]
    pub declares_captcha: bool,
    #[serde(default = "default_true")]
    pub notify_allowed: bool,
    #[serde(default)]
    pub fields: Vec<TaskFieldDef>,
    #[serde(default)]
    pub actions: Vec<TaskActionDef>,
    #[serde(default)]
    pub status_fields: Vec<TaskStatusFieldDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_capture: Option<TaskBrowserCaptureConfig>,
    #[serde(default)]
    pub script_body: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

impl Default for TaskScriptRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            version: default_version(),
            enabled: true,
            icon: String::new(),
            default_schedule: TaskSchedule::default(),
            default_timeout_secs: DEFAULT_TIMEOUT_SECS,
            domains: Vec::new(),
            declares_notify: false,
            declares_captcha: false,
            notify_allowed: true,
            fields: Vec::new(),
            actions: Vec::new(),
            status_fields: Vec::new(),
            browser_capture: None,
            script_body: String::new(),
            created_at: 0,
            updated_at: 0,
        }
    }
}

fn valid_slug(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

fn valid_identifier(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if matches!(key, "__proto__" | "prototype" | "constructor" | "signal") {
        return false;
    }
    (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-')
}

/// Normalize one domain allow-list entry (`example.com`, `*.example.com`).
pub fn normalize_domain(raw: &str) -> Result<String, String> {
    let mut text = raw.trim().to_ascii_lowercase();
    if text.is_empty() {
        return Err("Domain allow-list entries cannot be empty".to_string());
    }
    if text == "*" {
        return Ok("*".to_string());
    }
    if let Some(rest) = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
    {
        text = rest.to_string();
    }
    if let Some((host, _)) = text.split_once('/') {
        text = host.to_string();
    }
    if let Some((host, _)) = text.split_once(':') {
        text = host.to_string();
    }
    let wildcard = text.starts_with("*.");
    let check_host = if wildcard { &text[2..] } else { text.as_str() };
    if check_host.is_empty()
        || !check_host.contains('.')
        || check_host.len() > 253
        || check_host == "localhost"
        || check_host.ends_with(".local")
        || !check_host.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
        })
    {
        return Err(format!("Invalid domain allow-list entry: {raw}"));
    }
    Ok(text)
}

/// Validate and normalize a parsed task script in place.
pub fn validate_and_normalize_script(script: &mut TaskScriptRecord) -> Result<(), String> {
    script.id = script.id.trim().to_ascii_lowercase();
    if !valid_slug(&script.id) {
        return Err(
            "Task script id must start with a lowercase letter and contain only lowercase letters, digits and hyphens (1-64 characters)"
                .to_string(),
        );
    }
    script.name = script.name.trim().chars().take(100).collect();
    if script.name.is_empty() {
        return Err("Task script name cannot be empty".to_string());
    }
    script.description = script.description.trim().chars().take(2000).collect();
    script.version = script.version.trim().chars().take(40).collect();
    if script.version.is_empty() {
        script.version = default_version();
    }
    script.default_schedule = cron::normalize_schedule(&script.default_schedule)?;
    if !(1..=300).contains(&script.default_timeout_secs) {
        return Err("Default timeout must be between 1 and 300 seconds".to_string());
    }
    if script.script_body.len() > MAX_SCRIPT_BYTES {
        return Err("Task script body exceeds the 256 KiB limit".to_string());
    }
    if script.domains.len() > MAX_DOMAINS {
        return Err(format!(
            "A task script may declare at most {MAX_DOMAINS} domains"
        ));
    }
    let mut domains = Vec::new();
    for raw in &script.domains {
        let normalized = normalize_domain(raw)?;
        if !domains.contains(&normalized) {
            domains.push(normalized);
        }
    }
    script.domains = domains;

    if script.fields.len() > MAX_FIELDS {
        return Err(format!(
            "A task script may declare at most {MAX_FIELDS} form fields"
        ));
    }
    let mut field_keys = HashSet::new();
    for field in &mut script.fields {
        field.key = field.key.trim().to_string();
        if !valid_identifier(&field.key) {
            return Err(format!("Invalid form field key: {}", field.key));
        }
        if !field_keys.insert(field.key.clone()) {
            return Err(format!("Duplicate form field key: {}", field.key));
        }
        field.label = field.label.trim().chars().take(80).collect();
        if field.label.is_empty() {
            field.label = field.key.clone();
        }
        if !matches!(
            field.field_type.as_str(),
            "text"
                | "password"
                | "textarea"
                | "number"
                | "switch"
                | "select"
                | "segmented"
                | "multiselect"
        ) {
            return Err(format!("Unsupported form field type: {}", field.field_type));
        }
        if field.field_type == "password" {
            field.secret = true;
        }
        if field.secret {
            field.default_value = None;
        }
        if field.group != "advanced" {
            field.group = default_group();
        }
        if matches!(
            field.field_type.as_str(),
            "select" | "segmented" | "multiselect"
        ) {
            if field.options.is_empty() {
                return Err(format!(
                    "Select field \"{}\" needs at least one option",
                    field.label
                ));
            }
            let mut seen_options = HashSet::new();
            for option in &mut field.options {
                option.value = option.value.trim().to_string();
                if option.value.is_empty() || !seen_options.insert(option.value.clone()) {
                    return Err(format!(
                        "Select field \"{}\" has an empty or duplicate option",
                        field.label
                    ));
                }
                if option.label.trim().is_empty() {
                    option.label = option.value.clone();
                }
            }
        }
    }
    for field in &script.fields {
        if let Some(when) = &field.when {
            if !field_keys.contains(&when.key) {
                return Err(format!(
                    "Form field \"{}\" references an unknown condition field: {}",
                    field.label, when.key
                ));
            }
        }
    }

    if script.actions.len() > MAX_ACTIONS {
        return Err(format!(
            "A task script may declare at most {MAX_ACTIONS} actions"
        ));
    }
    let mut action_ids = HashSet::new();
    for action in &mut script.actions {
        action.id = action.id.trim().to_string();
        if !valid_identifier(&action.id) {
            return Err(format!("Invalid action id: {}", action.id));
        }
        if !action_ids.insert(action.id.clone()) {
            return Err(format!("Duplicate action id: {}", action.id));
        }
        action.label = action.label.trim().chars().take(60).collect();
        if action.label.is_empty() {
            action.label = action.id.clone();
        }
        if !matches!(
            action.variant.as_str(),
            "default" | "outline" | "destructive"
        ) {
            action.variant = default_variant();
        }
        if action.placement != "inline" {
            action.placement = default_placement();
            action.attach_to_field = None;
        } else if let Some(key) = &action.attach_to_field {
            if !field_keys.contains(key) {
                action.attach_to_field = None;
                action.placement = default_placement();
            }
        }
        if let Some(cooldown) = action.cooldown_seconds {
            if cooldown > 3600 {
                action.cooldown_seconds = Some(3600);
            }
        }
    }

    if script.status_fields.len() > MAX_STATUS_FIELDS {
        return Err(format!(
            "A task script may declare at most {MAX_STATUS_FIELDS} status fields"
        ));
    }
    let mut status_keys = HashSet::new();
    for status in &mut script.status_fields {
        status.key = status.key.trim().to_string();
        if !valid_identifier(&status.key) || !status_keys.insert(status.key.clone()) {
            return Err(format!(
                "Invalid or duplicate status field key: {}",
                status.key
            ));
        }
        status.label = status.label.trim().chars().take(40).collect();
        if status.label.is_empty() {
            status.label = status.key.clone();
        }
    }
    if let Some(browser_capture) = &mut script.browser_capture {
        browser_capture.validate_and_normalize()?;
    }
    Ok(())
}

/// Serialize a script as a shareable single file.
///
/// The header only carries the declared shape. Saved form values, secrets and
/// runtime state never reach this output.
pub fn serialize_single_file(script: &TaskScriptRecord) -> String {
    let mut header = json!({
        "id": script.id,
        "name": script.name,
        "version": script.version,
        "description": script.description,
        "icon": script.icon,
        "defaultSchedule": script.default_schedule,
        "defaultTimeoutSecs": script.default_timeout_secs,
        "permissions": {
            "domains": script.domains,
            "notify": script.declares_notify,
            "captcha": script.declares_captcha,
        },
        "fields": script.fields,
        "actions": script.actions,
        "statusFields": script.status_fields,
    });
    if let Some(browser_capture) = &script.browser_capture {
        header["browserCapture"] = json!(browser_capture);
    }
    let pretty = serde_json::to_string_pretty(&header).unwrap_or_else(|_| "{}".to_string());
    format!(
        "/* {HEADER_MARKER}\n{pretty}\n*/\n\n{}",
        script.script_body.trim_start()
    )
}

/// Parse a single-file task script.
///
/// Both `@ai-toolbox-task-plugin` and `@agent2api-task-plugin` headers are
/// accepted. Legacy `defaultCron` / `defaultTimezone` / `defaultTimeout` and
/// `permissions.{domains,notify}` fields are mapped onto the native shape.
pub fn parse_single_file(raw: &str) -> Result<TaskScriptRecord, String> {
    if raw.len() > MAX_SCRIPT_BYTES + 64 * 1024 {
        return Err("Task script file is too large".to_string());
    }
    let start = raw.find("/*").ok_or_else(|| {
        "Missing header block: start the file with /* @ai-toolbox-task-plugin ... */".to_string()
    })?;
    let after_open = &raw[start + 2..];
    let header_start = after_open.trim_start();
    if !header_start.starts_with(HEADER_MARKER) && !header_start.starts_with(LEGACY_HEADER_MARKER) {
        return Err(format!(
            "Header block must start with {HEADER_MARKER} or {LEGACY_HEADER_MARKER}"
        ));
    }

    // A JSON string may itself contain `*/` (a `*/15 * * * *` cron expression
    // is the common case), so the first closing marker is not necessarily the
    // end of the header. Try each candidate until one parses as JSON.
    let mut search_from = 0;
    let mut parsed_header: Option<(Value, usize)> = None;
    let mut first_error: Option<String> = None;
    while let Some(offset) = after_open[search_from..].find("*/") {
        let end = search_from + offset;
        let block = after_open[..end].trim();
        if let Some(json_text) = block
            .strip_prefix(HEADER_MARKER)
            .or_else(|| block.strip_prefix(LEGACY_HEADER_MARKER))
        {
            match serde_json::from_str::<Value>(json_text.trim()) {
                Ok(value) => {
                    parsed_header = Some((value, end));
                    break;
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error.to_string());
                    }
                }
            }
        }
        search_from = end + 2;
    }
    let Some((meta, end_relative)) = parsed_header else {
        return Err(match first_error {
            Some(error) => format!("Header JSON is invalid: {error}"),
            None => "Header block is not closed (missing */)".to_string(),
        });
    };
    let body = after_open[end_relative + 2..].trim_start().to_string();

    let fields = match meta.get("fields") {
        Some(value) if !value.is_null() => serde_json::from_value(value.clone())
            .map_err(|error| format!("Form field declarations are invalid: {error}"))?,
        _ => Vec::new(),
    };
    let actions = match meta.get("actions") {
        Some(value) if !value.is_null() => serde_json::from_value(value.clone())
            .map_err(|error| format!("Action declarations are invalid: {error}"))?,
        _ => Vec::new(),
    };
    let status_fields = match meta.get("statusFields") {
        Some(value) if !value.is_null() => serde_json::from_value(value.clone())
            .map_err(|error| format!("Status field declarations are invalid: {error}"))?,
        _ => Vec::new(),
    };
    let browser_capture = match meta.get("browserCapture") {
        Some(value) if !value.is_null() => Some(
            serde_json::from_value::<TaskBrowserCaptureConfig>(value.clone())
                .map_err(|error| format!("browserCapture declaration is invalid: {error}"))?,
        ),
        _ => None,
    };
    let domains = meta
        .pointer("/permissions/domains")
        .or_else(|| meta.get("domains"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let declares_notify = meta
        .pointer("/permissions/notify")
        .or_else(|| meta.get("declaresNotify"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let declares_captcha = meta
        .pointer("/permissions/captcha")
        .or_else(|| meta.get("declaresCaptcha"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let default_schedule = match meta.get("defaultSchedule") {
        Some(value) if !value.is_null() => serde_json::from_value(value.clone())
            .map_err(|error| format!("defaultSchedule is invalid: {error}"))?,
        _ => {
            let expr = meta
                .get("defaultCron")
                .and_then(Value::as_str)
                .unwrap_or("0 9 * * *")
                .to_string();
            let timezone = meta
                .get("defaultTimezone")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            TaskSchedule::Cron { expr, timezone }
        }
    };
    let default_timeout_secs = meta
        .get("defaultTimeoutSecs")
        .or_else(|| meta.get("defaultTimeout"))
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(DEFAULT_TIMEOUT_SECS);

    let mut script = TaskScriptRecord {
        id: meta["id"].as_str().unwrap_or("").to_string(),
        name: meta["name"].as_str().unwrap_or("").to_string(),
        description: meta["description"].as_str().unwrap_or("").to_string(),
        version: meta["version"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(default_version),
        enabled: true,
        icon: meta["icon"].as_str().unwrap_or("").to_string(),
        default_schedule,
        default_timeout_secs,
        domains,
        declares_notify,
        declares_captcha,
        notify_allowed: true,
        fields,
        actions,
        status_fields,
        browser_capture,
        script_body: body,
        created_at: 0,
        updated_at: 0,
    };
    validate_and_normalize_script(&mut script)?;
    Ok(script)
}

/// A persisted scheduled task. `secretsEnc` never leaves the backend.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskRecord {
    pub id: String,
    #[serde(default)]
    pub source: TaskSource,
    #[serde(default)]
    pub runner: TaskRunner,
    #[serde(default)]
    pub plugin_id: Option<String>,
    #[serde(default)]
    pub plugin_task_id: Option<String>,
    #[serde(default)]
    pub script_id: Option<String>,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub tab_id: Option<String>,
    pub name: String,
    /// Whether the user renamed or duplicated a manifest task so manifest sync
    /// preserves their chosen title instead of resetting it to the default.
    #[serde(default)]
    pub name_customized: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub schedule: TaskSchedule,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub notify_allowed: bool,
    /// Host-level failure alert switch for scheduled runs.
    #[serde(default = "default_true")]
    pub notify_on_failure: bool,
    /// Automatic retry count for failed scheduled runs (clamped to 0..=5).
    #[serde(default)]
    pub max_retries: u32,
    /// Delay in minutes before an automatic retry (clamped to 1..=180).
    #[serde(default = "default_retry_delay_minutes")]
    pub retry_delay_minutes: u32,
    /// Consecutive scheduled failures since the last success.
    #[serde(default)]
    pub consecutive_failures: u32,
    /// Retries already consumed in the current failure streak.
    #[serde(default)]
    pub retry_attempts: u32,
    /// Random scheduling offset in minutes around the nominal time (clamped to 0..=60).
    #[serde(default)]
    pub jitter_minutes: u32,
    /// `None` means inherit the global app proxy (subject to plugin follow_app_proxy).
    /// `inherit` is normalized away to `None` on save.
    #[serde(default)]
    pub proxy_selection: Option<ProxySelection>,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    /// Encrypted `BTreeMap<String, String>`; empty when no secrets are saved.
    #[serde(default)]
    pub secrets_enc: String,
    #[serde(default)]
    pub status_summary: BTreeMap<String, String>,
    #[serde(default)]
    pub last_run_at: Option<i64>,
    #[serde(default)]
    pub next_run_at: Option<i64>,
    /// Internal nominal (unjittered) schedule time for the pending cycle; keeps
    /// an early jittered run from firing twice in the same cycle.
    #[serde(default)]
    pub next_nominal_at: Option<i64>,
    #[serde(default)]
    pub last_status: Option<String>,
    #[serde(default)]
    pub last_duration_ms: Option<i64>,
    #[serde(default)]
    pub last_message: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

impl ScheduledTaskRecord {
    pub fn to_view(&self, saved_secrets: BTreeMap<String, bool>) -> ScheduledTaskView {
        ScheduledTaskView {
            id: self.id.clone(),
            source: self.source,
            runner: self.runner,
            plugin_id: self.plugin_id.clone(),
            plugin_task_id: self.plugin_task_id.clone(),
            script_id: self.script_id.clone(),
            entry: self.entry.clone(),
            tab_id: self.tab_id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            schedule: self.schedule.clone(),
            timeout_secs: self.timeout_secs,
            enabled: self.enabled,
            notify_allowed: self.notify_allowed,
            notify_on_failure: self.notify_on_failure,
            max_retries: self.max_retries,
            retry_delay_minutes: self.retry_delay_minutes,
            consecutive_failures: self.consecutive_failures,
            jitter_minutes: self.jitter_minutes,
            proxy_selection: self
                .proxy_selection
                .clone()
                .unwrap_or_else(ProxySelection::inherit),
            domains: self.domains.clone(),
            values: self.values.clone(),
            saved_secrets,
            status_summary: self.status_summary.clone(),
            last_run_at: self.last_run_at,
            next_run_at: self.next_run_at,
            last_status: self.last_status.clone(),
            last_duration_ms: self.last_duration_ms,
            last_message: self.last_message.clone(),
            last_error: self.last_error.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// Public scheduled-task DTO. Secrets are reduced to key-presence flags.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskView {
    pub id: String,
    pub source: TaskSource,
    pub runner: TaskRunner,
    pub plugin_id: Option<String>,
    pub plugin_task_id: Option<String>,
    pub script_id: Option<String>,
    pub entry: Option<String>,
    pub tab_id: Option<String>,
    pub name: String,
    pub description: String,
    pub schedule: TaskSchedule,
    pub timeout_secs: u32,
    pub enabled: bool,
    pub notify_allowed: bool,
    pub notify_on_failure: bool,
    pub max_retries: u32,
    pub retry_delay_minutes: u32,
    pub consecutive_failures: u32,
    pub jitter_minutes: u32,
    /// Always present; `inherit` when no explicit task proxy is stored.
    pub proxy_selection: ProxySelection,
    pub domains: Vec<String>,
    pub values: BTreeMap<String, Value>,
    pub saved_secrets: BTreeMap<String, bool>,
    pub status_summary: BTreeMap<String, String>,
    pub last_run_at: Option<i64>,
    pub next_run_at: Option<i64>,
    pub last_status: Option<String>,
    pub last_duration_ms: Option<i64>,
    pub last_message: Option<String>,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskUpsertInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub source: TaskSource,
    #[serde(default)]
    pub runner: TaskRunner,
    #[serde(default)]
    pub plugin_id: Option<String>,
    #[serde(default)]
    pub plugin_task_id: Option<String>,
    #[serde(default)]
    pub script_id: Option<String>,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub tab_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub schedule: TaskSchedule,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub notify_allowed: bool,
    #[serde(default = "default_true")]
    pub notify_on_failure: bool,
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default = "default_retry_delay_minutes")]
    pub retry_delay_minutes: u32,
    #[serde(default)]
    pub jitter_minutes: u32,
    /// Explicit per-task proxy selection; `inherit` collapses to `None`.
    #[serde(default)]
    pub proxy_selection: Option<ProxySelection>,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    /// New plaintext secrets; empty values keep the stored value.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    #[serde(default)]
    pub clear_secrets: Vec<String>,
}

impl Default for ScheduledTaskUpsertInput {
    fn default() -> Self {
        Self {
            id: None,
            source: TaskSource::default(),
            runner: TaskRunner::default(),
            plugin_id: None,
            plugin_task_id: None,
            script_id: None,
            entry: None,
            tab_id: None,
            name: String::new(),
            description: String::new(),
            schedule: TaskSchedule::default(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            enabled: true,
            notify_allowed: true,
            notify_on_failure: true,
            max_retries: 0,
            retry_delay_minutes: DEFAULT_RETRY_DELAY_MINUTES,
            jitter_minutes: 0,
            proxy_selection: None,
            domains: Vec::new(),
            values: BTreeMap::new(),
            secrets: BTreeMap::new(),
            clear_secrets: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskPatchInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub schedule: Option<TaskSchedule>,
    #[serde(default)]
    pub timeout_secs: Option<u32>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub notify_allowed: Option<bool>,
    #[serde(default)]
    pub notify_on_failure: Option<bool>,
    #[serde(default)]
    pub max_retries: Option<u32>,
    #[serde(default)]
    pub retry_delay_minutes: Option<u32>,
    #[serde(default)]
    pub jitter_minutes: Option<u32>,
    /// Explicit per-task proxy selection; `inherit` clears the stored override.
    #[serde(default)]
    pub proxy_selection: Option<ProxySelection>,
    #[serde(default)]
    pub domains: Option<Vec<String>>,
    #[serde(default)]
    pub values: Option<BTreeMap<String, Value>>,
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    #[serde(default)]
    pub clear_secrets: Vec<String>,
}

/// One persisted execution trace.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRunRecord {
    pub id: String,
    pub task_id: String,
    /// `schedule` | `manual` | `action`.
    pub trigger: String,
    #[serde(default)]
    pub action_id: Option<String>,
    pub started_at: i64,
    pub finished_at: i64,
    pub duration_ms: i64,
    /// `success` | `failed` | `cancelled` | `skipped`.
    pub status: String,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub output: String,
}

/// Uniform result returned by every task runner.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskExecutionOutcome {
    pub success: bool,
    pub status: String,
    /// Filled by the event runner when a page reports its result; pages do not
    /// know the elapsed time and send 0.
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub qr_text: Option<String>,
    #[serde(default)]
    pub qr_svg: Option<String>,
    #[serde(default)]
    pub image_data_url: Option<String>,
    #[serde(default)]
    pub status_patch: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub patch_form: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing)]
    pub storage_dirty: bool,
    /// Never serialize encrypted task storage into run/action responses;
    /// preview mode clones this field explicitly onto `TaskScriptPreviewResult`.
    #[serde(default, skip_serializing)]
    pub new_storage: BTreeMap<String, String>,
}

// ---- notification settings -------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifyDesktopSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for TaskNotifyDesktopSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifyWebhookSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers_enc: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifyTelegramSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub bot_token_enc: String,
    #[serde(default)]
    pub chat_id: String,
    #[serde(default = "default_telegram_api_base")]
    pub api_base: String,
}

impl Default for TaskNotifyTelegramSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            bot_token_enc: String::new(),
            chat_id: String::new(),
            api_base: default_telegram_api_base(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifyBarkSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_bark_server_url")]
    pub server_url: String,
    #[serde(default)]
    pub device_key_enc: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub sound: String,
}

impl Default for TaskNotifyBarkSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            server_url: default_bark_server_url(),
            device_key_enc: String::new(),
            group: String::new(),
            sound: String::new(),
        }
    }
}

/// Supported notification channel types. Multiple channels of the same kind
/// may be configured at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskNotifyChannelKind {
    Wecom,
    Dingtalk,
    #[default]
    Webhook,
    Telegram,
    Bark,
}

/// Message body format for chat-bot channels (WeCom, DingTalk).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskNotifyMessageFormat {
    #[default]
    Markdown,
    Text,
}

/// One persisted notification channel. Credential fields are AES-256-GCM
/// envelopes and never leave the backend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskNotifyChannelRecord {
    pub id: String,
    pub kind: TaskNotifyChannelKind,
    pub name: String,
    pub enabled: bool,
    #[serde(default)]
    pub message_format: TaskNotifyMessageFormat,
    #[serde(default = "default_true")]
    pub strip_markdown: bool,
    pub url: String,
    pub secret_enc: String,
    pub headers_enc: String,
    pub header_names: Vec<String>,
    pub bot_token_enc: String,
    pub chat_id: String,
    pub api_base: String,
    pub server_url: String,
    pub device_key_enc: String,
    pub group: String,
    pub sound: String,
}

impl Default for TaskNotifyChannelRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: TaskNotifyChannelKind::default(),
            name: String::new(),
            enabled: false,
            message_format: TaskNotifyMessageFormat::Markdown,
            strip_markdown: true,
            url: String::new(),
            secret_enc: String::new(),
            headers_enc: String::new(),
            header_names: Vec::new(),
            bot_token_enc: String::new(),
            chat_id: String::new(),
            api_base: default_telegram_api_base(),
            server_url: default_bark_server_url(),
            device_key_enc: String::new(),
            group: String::new(),
            sound: String::new(),
        }
    }
}

/// Persisted notification settings. Secret fields are AES-256-GCM envelopes.
///
/// The legacy `webhook` / `telegram` / `bark` singletons stay in the record so
/// existing installs keep working without a schema migration; they are cleared
/// as soon as an explicit `channels` list is saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifySettingsRecord {
    #[serde(default)]
    pub desktop: TaskNotifyDesktopSettings,
    #[serde(default)]
    pub webhook: TaskNotifyWebhookSettings,
    #[serde(default)]
    pub telegram: TaskNotifyTelegramSettings,
    #[serde(default)]
    pub bark: TaskNotifyBarkSettings,
    #[serde(default)]
    pub channels: Vec<TaskNotifyChannelRecord>,
}

impl Default for TaskNotifySettingsRecord {
    fn default() -> Self {
        Self {
            desktop: TaskNotifyDesktopSettings::default(),
            webhook: TaskNotifyWebhookSettings::default(),
            telegram: TaskNotifyTelegramSettings::default(),
            bark: TaskNotifyBarkSettings::default(),
            channels: Vec::new(),
        }
    }
}

/// Result of one direct or plugin-initiated notification send.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifySendResult {
    pub sent: bool,
    pub channels: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifyDesktopView {
    pub enabled: bool,
}

/// Public notification channel DTO; credentials are reduced to presence flags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifyChannelView {
    pub id: String,
    pub kind: TaskNotifyChannelKind,
    pub name: String,
    pub enabled: bool,
    pub message_format: TaskNotifyMessageFormat,
    pub strip_markdown: bool,
    pub url: String,
    pub has_secret: bool,
    pub has_headers: bool,
    pub header_names: Vec<String>,
    pub chat_id: String,
    pub api_base: String,
    pub has_bot_token: bool,
    pub server_url: String,
    pub group: String,
    pub sound: String,
    pub has_device_key: bool,
}

/// Public notification settings DTO; no plaintext secrets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifySettingsView {
    pub desktop: TaskNotifyDesktopView,
    pub channels: Vec<TaskNotifyChannelView>,
}

impl TaskNotifySettingsRecord {
    pub fn to_view(&self, channels: Vec<TaskNotifyChannelView>) -> TaskNotifySettingsView {
        TaskNotifySettingsView {
            desktop: TaskNotifyDesktopView {
                enabled: self.desktop.enabled,
            },
            channels,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifyDesktopPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// Partial update for one notification channel.
///
/// An `id` that matches a stored channel reuses it, so omitted credentials keep
/// their encrypted values. An unknown id (usually a frontend draft) or a blank
/// id creates a new channel.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskNotifyChannelPatch {
    pub id: Option<String>,
    pub kind: TaskNotifyChannelKind,
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub message_format: Option<TaskNotifyMessageFormat>,
    pub strip_markdown: Option<bool>,
    pub url: Option<String>,
    /// New plaintext secret; an empty value keeps the stored envelope.
    pub secret: Option<String>,
    pub clear_secret: Option<bool>,
    /// New plaintext headers; `None` keeps the stored encrypted map.
    pub headers: Option<BTreeMap<String, String>>,
    pub clear_headers: Option<bool>,
    pub bot_token: Option<String>,
    pub clear_bot_token: Option<bool>,
    pub chat_id: Option<String>,
    pub api_base: Option<String>,
    pub server_url: Option<String>,
    pub device_key: Option<String>,
    pub clear_device_key: Option<bool>,
    pub group: Option<String>,
    pub sound: Option<String>,
}

/// Partial update for the notification settings singleton. Omitted fields keep
/// their stored value; `channels` replaces the whole list when present and the
/// explicit `clear*` flags on one channel drop its encrypted secrets.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifySettingsPatch {
    #[serde(default)]
    pub desktop: Option<TaskNotifyDesktopPatch>,
    #[serde(default)]
    pub channels: Option<Vec<TaskNotifyChannelPatch>>,
}

// ---- CF auto-solve (captcha) settings --------------------------------------

pub const CAPTCHA_SETTINGS_SCHEMA_VERSION: u32 = 2;
pub const MAX_CAPTCHA_SERVICES: usize = 20;
pub const MIN_CAPTCHA_POLL_INTERVAL_MS: u32 = 100;
pub const MAX_CAPTCHA_POLL_INTERVAL_MS: u32 = 10_000;
pub const DEFAULT_CAPTCHA_POLL_INTERVAL_MS: u32 = 1_000;

fn default_captcha_poll_interval_ms() -> u32 {
    DEFAULT_CAPTCHA_POLL_INTERVAL_MS
}

fn default_captcha_http_method() -> String {
    "GET".to_string()
}

/// Built-in solving service presets. `custom` is the default for new records.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskCaptchaServicePreset {
    #[serde(rename = "flaresolverr")]
    FlareSolverr,
    #[default]
    Custom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskCaptchaBodyType {
    #[default]
    None,
    Json,
    Form,
    Raw,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCaptchaKeyValue {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCaptchaRequestTemplate {
    #[serde(default = "default_captcha_http_method")]
    pub method: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: Vec<TaskCaptchaKeyValue>,
    #[serde(default)]
    pub query: Vec<TaskCaptchaKeyValue>,
    #[serde(default)]
    pub body_type: TaskCaptchaBodyType,
    #[serde(default)]
    pub body: String,
}

impl Default for TaskCaptchaRequestTemplate {
    fn default() -> Self {
        Self {
            method: default_captcha_http_method(),
            url: String::new(),
            headers: Vec::new(),
            query: Vec::new(),
            body_type: TaskCaptchaBodyType::None,
            body: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCaptchaPollConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_captcha_poll_interval_ms")]
    pub interval_ms: u32,
    #[serde(default)]
    pub request: TaskCaptchaRequestTemplate,
}

impl Default for TaskCaptchaPollConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_ms: DEFAULT_CAPTCHA_POLL_INTERVAL_MS,
            request: TaskCaptchaRequestTemplate::default(),
        }
    }
}

/// JSONPath rules used to read one task result or poll response.
///
/// Field names intentionally end with `Paths` / `Values` (not `token` /
/// `secret` / `apikey`) so control-plane key redaction never treats a parse
/// rule as credential material.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskCaptchaResultParseConfig {
    pub task_id_paths: Vec<String>,
    pub status_paths: Vec<String>,
    pub success_status_values: Vec<String>,
    pub failure_status_values: Vec<String>,
    pub error_flag_paths: Vec<String>,
    pub success_flag_paths: Vec<String>,
    pub success_flag_values: Vec<String>,
    pub error_code_paths: Vec<String>,
    pub error_message_paths: Vec<String>,
    pub token_paths: Vec<String>,
    pub user_agent_paths: Vec<String>,
    pub cookie_value_paths: Vec<String>,
    pub cookie_name_paths: Vec<String>,
    pub cookie_domain_paths: Vec<String>,
    pub cookie_path_paths: Vec<String>,
    pub cookie_http_only_paths: Vec<String>,
    pub cookie_secure_paths: Vec<String>,
    pub proxy_paths: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskCaptchaActionConfig {
    pub enabled: bool,
    pub submit: TaskCaptchaRequestTemplate,
    pub poll: TaskCaptchaPollConfig,
    pub parse: TaskCaptchaResultParseConfig,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskCaptchaProbeParseConfig {
    pub error_flag_paths: Vec<String>,
    pub success_flag_paths: Vec<String>,
    pub success_flag_values: Vec<String>,
    pub error_code_paths: Vec<String>,
    pub error_message_paths: Vec<String>,
    pub balance_paths: Vec<String>,
    pub quota_total_paths: Vec<String>,
    pub quota_used_paths: Vec<String>,
    pub daily_limit_paths: Vec<String>,
    pub daily_used_paths: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskCaptchaProbeConfig {
    pub enabled: bool,
    pub request: TaskCaptchaRequestTemplate,
    pub parse: TaskCaptchaProbeParseConfig,
}

/// Persisted CF auto-solve service. `api_key_enc` is an AES-256-GCM envelope
/// and never leaves the backend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskCaptchaServiceRecord {
    pub id: String,
    pub name: String,
    pub preset: TaskCaptchaServicePreset,
    pub enabled: bool,
    pub base_url: String,
    pub api_key_enc: String,
    #[serde(default = "default_captcha_timeout_secs")]
    pub timeout_secs: u32,
    pub turnstile: TaskCaptchaActionConfig,
    pub cf_clearance: TaskCaptchaActionConfig,
    pub probe: TaskCaptchaProbeConfig,
}

impl Default for TaskCaptchaServiceRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            preset: TaskCaptchaServicePreset::Custom,
            enabled: false,
            base_url: String::new(),
            api_key_enc: String::new(),
            timeout_secs: DEFAULT_CAPTCHA_TIMEOUT_SECS,
            turnstile: TaskCaptchaActionConfig::default(),
            cf_clearance: TaskCaptchaActionConfig::default(),
            probe: TaskCaptchaProbeConfig::default(),
        }
    }
}

fn redact_service_template_headers(template: &mut TaskCaptchaRequestTemplate) {
    for header in &mut template.headers {
        if crate::control_api::redact::is_secret_header_name(&header.name)
            && !header.value.trim().is_empty()
            && !crate::plugins::channel_usage::types::is_placeholder_template_value(&header.value)
        {
            header.value = "***".to_string();
        }
    }
}

impl TaskCaptchaServiceRecord {
    /// Public service DTO: the API key becomes a presence flag and literal
    /// credentials accidentally typed into header values are masked.
    pub fn to_view(&self) -> TaskCaptchaServiceView {
        let mut turnstile = self.turnstile.clone();
        redact_service_template_headers(&mut turnstile.submit);
        redact_service_template_headers(&mut turnstile.poll.request);
        let mut cf_clearance = self.cf_clearance.clone();
        redact_service_template_headers(&mut cf_clearance.submit);
        redact_service_template_headers(&mut cf_clearance.poll.request);
        let mut probe = self.probe.clone();
        redact_service_template_headers(&mut probe.request);
        TaskCaptchaServiceView {
            id: self.id.clone(),
            name: self.name.clone(),
            preset: self.preset,
            enabled: self.enabled,
            base_url: self.base_url.clone(),
            has_api_key: !self.api_key_enc.trim().is_empty(),
            timeout_secs: self.timeout_secs,
            turnstile,
            cf_clearance,
            probe,
        }
    }
}

/// Public CF auto-solve service DTO; credentials are reduced to presence flags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCaptchaServiceView {
    pub id: String,
    pub name: String,
    pub preset: TaskCaptchaServicePreset,
    pub enabled: bool,
    pub base_url: String,
    pub has_api_key: bool,
    pub timeout_secs: u32,
    pub turnstile: TaskCaptchaActionConfig,
    pub cf_clearance: TaskCaptchaActionConfig,
    pub probe: TaskCaptchaProbeConfig,
}

/// Partial update for one CF auto-solve service.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskCaptchaServicePatch {
    pub id: Option<String>,
    pub name: Option<String>,
    pub preset: Option<TaskCaptchaServicePreset>,
    pub enabled: Option<bool>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub clear_api_key: Option<bool>,
    pub timeout_secs: Option<u32>,
    pub turnstile: Option<TaskCaptchaActionConfig>,
    pub cf_clearance: Option<TaskCaptchaActionConfig>,
    pub probe: Option<TaskCaptchaProbeConfig>,
}

/// Persisted CF auto-solve settings. Older records without schema version 2
/// are discarded instead of migrated.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCaptchaSettingsRecord {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub enabled: bool,
    /// Connection proxy for reaching the solver service URL (`None` means
    /// inherit the global app proxy). Only `system`, `direct` and `profile`
    /// are ever persisted; `inherit` is normalized away on save.
    #[serde(default)]
    pub proxy_selection: Option<ProxySelection>,
    #[serde(default)]
    pub services: Vec<TaskCaptchaServiceRecord>,
}

impl Default for TaskCaptchaSettingsRecord {
    fn default() -> Self {
        Self {
            schema_version: CAPTCHA_SETTINGS_SCHEMA_VERSION,
            enabled: false,
            proxy_selection: None,
            services: Vec::new(),
        }
    }
}

impl TaskCaptchaSettingsRecord {
    pub fn to_view(&self) -> TaskCaptchaSettingsView {
        TaskCaptchaSettingsView {
            enabled: self.enabled,
            proxy_selection: self
                .proxy_selection
                .clone()
                .unwrap_or_else(ProxySelection::inherit),
            services: self.services.iter().map(TaskCaptchaServiceRecord::to_view).collect(),
        }
    }
}

/// Public CF auto-solve settings DTO.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCaptchaSettingsView {
    pub enabled: bool,
    /// Always present; `inherit` when no explicit selection is stored.
    pub proxy_selection: ProxySelection,
    pub services: Vec<TaskCaptchaServiceView>,
}

/// Partial update for the CF auto-solve settings singleton.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskCaptchaSettingsPatch {
    pub enabled: Option<bool>,
    /// Omitted keeps the stored selection; `inherit` clears it.
    pub proxy_selection: Option<ProxySelection>,
    /// When present, replaces the whole ordered service list.
    pub services: Option<Vec<TaskCaptchaServicePatch>>,
}

/// Balance snapshot returned by the CF auto-solve service.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCaptchaBalance {
    #[serde(default)]
    pub balance: Option<f64>,
    #[serde(default)]
    pub quota_total: Option<f64>,
    #[serde(default)]
    pub quota_used: Option<f64>,
    #[serde(default)]
    pub daily_limit: Option<f64>,
    #[serde(default)]
    pub daily_used: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCaptchaTestResponse {
    pub ok: bool,
    #[serde(default)]
    pub probe_skipped: bool,
    #[serde(default)]
    pub service_id: Option<String>,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub balance: Option<TaskCaptchaBalance>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_script() -> TaskScriptRecord {
        let mut script = TaskScriptRecord {
            id: "demo-checkin".to_string(),
            name: "Demo check-in".to_string(),
            description: "  A demo task  ".to_string(),
            default_schedule: TaskSchedule::Cron {
                expr: "0 9 * * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            },
            default_timeout_secs: 30,
            domains: vec!["example.com".to_string()],
            declares_notify: true,
            fields: vec![
                TaskFieldDef {
                    key: "account".to_string(),
                    label: "Account".to_string(),
                    field_type: "text".to_string(),
                    placeholder: String::new(),
                    description: String::new(),
                    required: true,
                    secret: false,
                    group: "basic".to_string(),
                    default_value: None,
                    min: None,
                    max: None,
                    unit: String::new(),
                    options: Vec::new(),
                    when: None,
                },
                TaskFieldDef {
                    key: "password".to_string(),
                    label: "Password".to_string(),
                    field_type: "password".to_string(),
                    placeholder: String::new(),
                    description: String::new(),
                    required: true,
                    secret: false,
                    group: "advanced".to_string(),
                    default_value: Some(Value::String("must-be-dropped".to_string())),
                    min: None,
                    max: None,
                    unit: String::new(),
                    options: Vec::new(),
                    when: None,
                },
            ],
            actions: vec![TaskActionDef {
                id: "refresh".to_string(),
                label: "Refresh".to_string(),
                variant: "outline".to_string(),
                placement: "footer".to_string(),
                attach_to_field: None,
                confirm: None,
                cooldown_seconds: Some(5000),
            }],
            status_fields: vec![TaskStatusFieldDef {
                key: "balance".to_string(),
                label: "Balance".to_string(),
            }],
            script_body: "console.log('hi');\n".to_string(),
            ..TaskScriptRecord::default()
        };
        validate_and_normalize_script(&mut script).expect("valid script");
        script
    }

    #[test]
    fn script_validation_normalizes_secret_and_action_fields() {
        let script = sample_script();
        assert_eq!(script.description, "A demo task");
        assert!(script.fields[1].secret, "password fields are always secret");
        assert!(script.fields[1].default_value.is_none());
        assert_eq!(script.actions[0].cooldown_seconds, Some(3600));
        assert_eq!(script.domains, vec!["example.com"]);
    }

    #[test]
    fn script_validation_rejects_bad_shapes() {
        let mut script = sample_script();
        script.default_schedule = TaskSchedule::Cron {
            expr: "0 9 * *".to_string(),
            timezone: None,
        };
        assert!(validate_and_normalize_script(&mut script).is_err());

        let mut script = sample_script();
        script.fields[0].field_type = "color".to_string();
        assert!(validate_and_normalize_script(&mut script).is_err());

        let mut script = sample_script();
        script.fields[0].key = "password".to_string();
        assert!(validate_and_normalize_script(&mut script).is_err());
    }

    #[test]
    fn single_file_roundtrip_omits_values_and_keeps_the_schedule() {
        let script = sample_script();
        let text = serialize_single_file(&script);
        assert!(text.starts_with("/* @ai-toolbox-task-plugin"));
        assert!(!text.contains("must-be-dropped"));

        let parsed = parse_single_file(&text).expect("roundtrip");
        assert_eq!(parsed.id, script.id);
        assert_eq!(parsed.default_schedule, script.default_schedule);
        assert_eq!(parsed.default_timeout_secs, script.default_timeout_secs);
        assert_eq!(parsed.domains, script.domains);
        assert!(parsed.declares_notify);
        assert!(!parsed.declares_captcha);
        assert_eq!(parsed.script_body, script.script_body.trim_start());

        let mut with_captcha = script;
        with_captcha.declares_captcha = true;
        let text = serialize_single_file(&with_captcha);
        assert!(text.contains("\"captcha\": true"), "{text}");
        let parsed = parse_single_file(&text).expect("captcha roundtrip");
        assert!(parsed.declares_captcha);
    }

    #[test]
    fn browser_capture_config_roundtrips_single_file_and_rejects_bad_shapes() {
        let mut script = sample_script();
        script.browser_capture = Some(TaskBrowserCaptureConfig {
            url_field: "baseUrl".to_string(),
            entry_path: "/console".to_string(),
            local_storage_keys: vec!["user".to_string(), "token".to_string()],
            on_capture_action: "sync_browser_session".to_string(),
        });
        validate_and_normalize_script(&mut script).expect("valid browser capture");
        let text = serialize_single_file(&script);
        assert!(text.contains("\"browserCapture\""), "{text}");
        let parsed = parse_single_file(&text).expect("browser capture roundtrip");
        assert_eq!(parsed.browser_capture, script.browser_capture);

        let mut bad_field = TaskBrowserCaptureConfig::default();
        bad_field.url_field = "bad field".to_string();
        assert!(bad_field.validate_and_normalize().is_err());

        let mut bad_action = TaskBrowserCaptureConfig::default();
        bad_action.on_capture_action = "1bad".to_string();
        assert!(bad_action.validate_and_normalize().is_err());

        for bad_path in ["", "console", "/a/../b", "/bad\npath"] {
            let mut bad_entry = TaskBrowserCaptureConfig::default();
            bad_entry.entry_path = bad_path.to_string();
            assert!(
                bad_entry.validate_and_normalize().is_err(),
                "entryPath {bad_path:?} must be rejected"
            );
        }

        let mut too_many_keys = TaskBrowserCaptureConfig::default();
        too_many_keys.local_storage_keys =
            (0..=MAX_BROWSER_CAPTURE_STORAGE_KEYS).map(|index| format!("k{index}")).collect();
        assert!(too_many_keys.validate_and_normalize().is_err());

        let mut bad_key = TaskBrowserCaptureConfig::default();
        bad_key.local_storage_keys = vec!["bad\u{0007}key".to_string()];
        assert!(bad_key.validate_and_normalize().is_err());

        let raw = format!(
            "/* {HEADER_MARKER}\n{}\n*/\n\nrun();",
            json!({
                "id": "bad-browser-capture",
                "name": "Bad",
                "browserCapture": {"entryPath": "console"},
            })
        );
        assert!(parse_single_file(&raw).is_err());
    }

    #[test]
    fn legacy_agent2api_headers_are_accepted() {
        let raw = r#"/* @agent2api-task-plugin
{
  "id": "legacy-demo",
  "name": "Legacy demo",
  "defaultCron": "*/15 * * * *",
  "defaultTimezone": "Asia/Shanghai",
  "defaultTimeout": 45,
  "permissions": { "domains": ["https://example.com/path"], "notify": true }
}
*/

run();
"#;
        let parsed = parse_single_file(raw).expect("legacy header");
        assert_eq!(
            parsed.default_schedule,
            TaskSchedule::Cron {
                expr: "*/15 * * * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            }
        );
        assert_eq!(parsed.default_timeout_secs, 45);
        assert_eq!(parsed.domains, vec!["example.com"]);
        assert!(parsed.declares_notify);
        assert_eq!(parsed.script_body.trim(), "run();");
    }

    #[test]
    fn interval_schedule_is_supported() {
        let mut script = sample_script();
        script.default_schedule = TaskSchedule::Interval { minutes: 5 };
        validate_and_normalize_script(&mut script).expect("interval");

        script.default_schedule = TaskSchedule::Interval { minutes: 0 };
        assert!(validate_and_normalize_script(&mut script).is_err());
        script.default_schedule = TaskSchedule::Interval { minutes: 43201 };
        assert!(validate_and_normalize_script(&mut script).is_err());
    }

    #[test]
    fn notify_view_never_exposes_secret_ciphertext() {
        let record = TaskNotifySettingsRecord {
            desktop: TaskNotifyDesktopSettings { enabled: true },
            channels: vec![TaskNotifyChannelRecord {
                id: "ch-1".to_string(),
                kind: TaskNotifyChannelKind::Webhook,
                name: "Hooks".to_string(),
                enabled: true,
                message_format: TaskNotifyMessageFormat::Markdown,
                url: "https://hooks.example.com/x".to_string(),
                secret_enc: "enc:v1:secret".to_string(),
                headers_enc: "enc:v1:headers".to_string(),
                header_names: vec!["Authorization".to_string()],
                bot_token_enc: "enc:v1:token".to_string(),
                device_key_enc: "enc:v1:key".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let view = record.to_view(vec![TaskNotifyChannelView {
            id: "ch-1".to_string(),
            kind: TaskNotifyChannelKind::Webhook,
            name: "Hooks".to_string(),
            enabled: true,
            message_format: TaskNotifyMessageFormat::Markdown,
            strip_markdown: true,
            url: "https://hooks.example.com/x".to_string(),
            has_secret: true,
            has_headers: true,
            header_names: vec!["Authorization".to_string()],
            chat_id: String::new(),
            api_base: DEFAULT_TELEGRAM_API_BASE.to_string(),
            has_bot_token: true,
            server_url: DEFAULT_BARK_SERVER_URL.to_string(),
            group: String::new(),
            sound: String::new(),
            has_device_key: true,
        }]);
        let serialized = serde_json::to_string(&view).expect("json");
        for secret in [
            "enc:v1:secret",
            "enc:v1:headers",
            "enc:v1:token",
            "enc:v1:key",
        ] {
            assert!(!serialized.contains(secret), "{secret} leaked");
        }
        assert!(view.channels[0].has_secret);
        assert!(view.channels[0].has_headers);
        assert_eq!(view.channels[0].header_names, vec!["Authorization"]);
        assert!(view.channels[0].has_bot_token);
        assert!(view.channels[0].has_device_key);
    }

    #[test]
    fn notify_channel_defaults_and_legacy_fields_roundtrip() {
        let record = TaskNotifySettingsRecord {
            channels: vec![TaskNotifyChannelRecord {
                id: "ch-a".to_string(),
                kind: TaskNotifyChannelKind::Telegram,
                ..Default::default()
            }],
            ..Default::default()
        };
        let text = serde_json::to_string(&record).expect("json");
        assert!(text.contains("\"kind\":\"telegram\""));
        let parsed: TaskNotifySettingsRecord = serde_json::from_str(&text).expect("roundtrip");
        assert_eq!(parsed, record);
        assert_eq!(
            parsed.channels[0].api_base,
            DEFAULT_TELEGRAM_API_BASE.to_string()
        );
        assert_eq!(
            parsed.channels[0].server_url,
            DEFAULT_BARK_SERVER_URL.to_string()
        );

        // Legacy records without a channels list still decode.
        let legacy: TaskNotifySettingsRecord =
            serde_json::from_str(r#"{"desktop":{"enabled":false}}"#).expect("legacy");
        assert!(legacy.channels.is_empty());
        assert!(!legacy.desktop.enabled);
    }

    #[test]
    fn execution_outcome_never_serializes_internal_storage() {
        let mut storage = BTreeMap::new();
        storage.insert("sessionToken".to_string(), "secret-session-value".to_string());
        let outcome = TaskExecutionOutcome {
            success: true,
            status: "success".to_string(),
            duration_ms: 42,
            message: Some("ok".to_string()),
            storage_dirty: true,
            new_storage: storage,
            ..Default::default()
        };
        let value = serde_json::to_value(&outcome).expect("serialize outcome");
        assert!(value.get("newStorage").is_none());
        assert!(value.get("storageDirty").is_none());
        assert!(!value.to_string().contains("secret-session-value"));
    }
}
