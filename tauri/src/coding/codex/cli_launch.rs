//! Launch Codex CLI for one provider with in-memory `-c` overrides.
//!
//! Codex's `--profile <name>` reads a `.config.toml` file from disk; since
//! Codex v0.179.0 `/clear` re-reads that file and silently falls back to the
//! base config when the temp file is missing. Instead we pass the provider's
//! settings as `-c key=value` overrides (Codex's in-memory `SessionFlags`
//! layer, highest precedence and never re-read from disk), keep the API key
//! off the command line via `env_key = "AI_TOOLBOX_CODEX_API_KEY"` plus a
//! process-scoped environment variable, and point `model_catalog_json` at a
//! unique absolute temp file when a launch catalog is needed.
//!
//! The live `config.toml` is read only to neutralize keys left behind by the
//! currently applied provider (because `-c` merges per key and cannot delete
//! top-level keys). A launch never modifies `config.toml`, `auth.json` or
//! `is_applied`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
#[cfg(target_os = "windows")]
use std::process::{Command, Stdio};

use serde_json::Value;
use toml_edit::{DocumentMut, Item, Table, TableLike, Value as TomlValue};

use super::commands::{
    build_codex_launch_catalog, codex_feature_overrides_for_tool_profile,
    derive_codex_model_catalog_url, extract_codex_model_discovery_enabled,
    resolve_codex_requires_openai_auth_mode, CodexCatalogToolProfile, RequiresOpenaiAuthMode,
};
use crate::coding::cli_launch_terminal::{launch_local, CliLaunchSpec};
#[cfg(target_os = "windows")]
use crate::coding::cli_launch_terminal::launch_wsl;
use crate::coding::cli_resolver::resolve_local_codex_program;
use crate::coding::runtime_location::{RuntimeLocationInfo, RuntimeLocationMode};

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Environment variable name used as the provider table's `env_key` so the
/// managed API key never appears on the command line or on disk.
pub(crate) const AI_TOOLBOX_CODEX_API_KEY: &str = "AI_TOOLBOX_CODEX_API_KEY";

/// Maximum number of `-c` overrides that can be carried through Windows batch
/// variables (`AI_TOOLBOX_CODEX_C0`..).
pub(crate) const CODEX_OVERRIDE_BATCH_VAR_LIMIT: usize = 24;

/// Fallback reasoning effort when the live config has one and the launched
/// provider has no catalog entry for its model. `-c` cannot express "unset";
/// `medium` is broadly accepted and safer than carrying over the previous
/// provider's `xhigh`.
const CODEX_DEFAULT_EFFORT: &str = "medium";
/// Fallback verbosity, same reasoning as [`CODEX_DEFAULT_EFFORT`].
const CODEX_DEFAULT_VERBOSITY: &str = "medium";

/// Top-level keys Codex 0.177+ rejects in `-c` (`unknown configuration
/// field`). They may stay in `config.toml` where they are ignored, but must
/// never be passed on the command line.
const CLI_REJECTED_TOP: &[&str] = &["model_supports_reasoning_summaries"];

/// Top-level keys owned by the applied provider ("floor" keys). If the live
/// config has one and the launched provider does not set it, we either ignore
/// it (routing is overridden or Codex ignores it), neutralize it, or refuse
/// to launch.
const CODEX_FLOOR_TOP: &[&str] = &[
    "model_provider",
    "openai_base_url",
    "model",
    "review_model",
    "model_reasoning_effort",
    "plan_mode_reasoning_effort",
    "disable_response_storage",
    "model_catalog_json",
    "experimental_bearer_token",
    "base_url",
    "wire_api",
];

/// Nested keys inside user-owned tables that still name the applied
/// provider's models/effort.
const CODEX_FLOOR_NESTED: &[&[&str]] = &[
    &["agents", "default_subagent_model"],
    &["agents", "default_subagent_reasoning_effort"],
    &["memories", "extract_model"],
    &["memories", "consolidation_model"],
];

/// Top-level provider-exclusive keys that can leak across providers.
const CODEX_EXCLUSIVE_TOP: &[&str] = &[
    "web_search",
    "model_context_window",
    "model_auto_compact_token_limit",
    "model_supports_reasoning_summaries",
    "model_verbosity",
];

/// Client retry/timeout keys in a live provider table that are harmless even
/// when the provider table override does not include them.
const PROXY_KEPT_CLIENT_KEYS: &[&str] = &[
    "request_max_retries",
    "stream_max_retries",
    "stream_idle_timeout_ms",
    "websocket_connect_timeout_ms",
];

/// Top-level `[model_providers.<id>]` fields accepted by Codex 0.179's frozen
/// `-c/--config` whitelist (`codex-rs/utils/cli/src/legacy_fields.rs`). Other
/// keys are rejected by `-c` with `unknown configuration field`.
const MODEL_PROVIDER_CLI_KEYS: &[&str] = &[
    "auth",
    "aws",
    "base_url",
    "capabilities",
    "credential_file",
    "env_http_headers",
    "env_key",
    "env_key_instructions",
    "experimental_bearer_token",
    "gateway_oauth",
    "http_headers",
    "location",
    "model_catalog_url",
    "name",
    "project_id",
    "query_params",
    "request_max_retries",
    "requires_openai_auth",
    "stream_idle_timeout_ms",
    "stream_max_retries",
    "supports_standalone_web_search",
    "supports_websockets",
    "websocket_connect_timeout_ms",
    "wire_api",
];

/// Free-form string-map subtables: every key is forwarded verbatim.
const MODEL_PROVIDER_FREE_MAP_CLI_KEYS: &[&str] =
    &["http_headers", "env_http_headers", "query_params"];

/// Restricted nested `[model_providers.<id>.*]` subtables in the `-c`
/// whitelist.
const MODEL_PROVIDER_AUTH_CLI_KEYS: &[&str] = &[
    "args",
    "command",
    "cwd",
    "refresh_interval_ms",
    "timeout_ms",
];
const MODEL_PROVIDER_AWS_CLI_KEYS: &[&str] =
    &["auth_refresh", "credential_export", "profile", "region"];
const MODEL_PROVIDER_COMMAND_CLI_KEYS: &[&str] = &["args", "command", "timeout_ms"];
const MODEL_PROVIDER_CAPABILITIES_CLI_KEYS: &[&str] = &[
    "cyber_access_programs",
    "external_web_access",
    "remote_compaction",
];
const MODEL_PROVIDER_GATEWAY_OAUTH_CLI_KEYS: &[&str] = &[
    "authorization_url",
    "client_id",
    "credential_export",
    "credentials_store",
    "delivery",
    "device_authorization_url",
    "redirect_port",
    "resource",
    "scopes",
    "token_url",
];
const MODEL_PROVIDER_GATEWAY_OAUTH_DELIVERY_CLI_KEYS: &[&str] = &["kind", "name", "scheme"];

/// Real `ModelProviderInfo` fields that exist in `config.toml` but are not in
/// the `-c` frozen whitelist. A live leftover bearing one of these still
/// belongs to the applied provider and must be refused.
const MODEL_PROVIDER_KNOWN_NON_CLI_KEYS: &[&str] = &["usage_url", "include_internal_metadata"];

/// Provider-card top-level keys forwarded as `-c` overrides. Every key here
/// is also accepted by Codex 0.179's `-c` whitelist.
const PROVIDER_MANAGED_TOP_KEYS: &[&str] = &[
    "model",
    "review_model",
    "model_reasoning_effort",
    "plan_mode_reasoning_effort",
    "web_search",
    "model_context_window",
    "model_auto_compact_token_limit",
    "model_verbosity",
    "approval_policy",
    "sandbox_mode",
];

/// Provider-card top-level keys intentionally skipped without a warning.
const PROVIDER_SKIPPED_TOP_KEYS: &[&str] = &[
    "model_provider",
    "model_providers",
    "model_catalog_json",
    "model_supports_reasoning_summaries",
];

/// `[features]` keys owned by the launch path.
const PROVIDER_MANAGED_FEATURE_KEYS: &[&str] =
    &["untrusted_as_tool_output", "api_key_model_discovery"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct CodexLaunchPlan {
    /// `-c key=value` override values.
    overrides: Vec<String>,
    /// Process-scoped environment variables (API key).
    env: Vec<(String, String)>,
    /// Launch-scoped catalog JSON, written to a unique temp file and pointed
    /// at by `model_catalog_json` in `overrides`.
    catalog_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CodexLaunchInvocation {
    args: Vec<String>,
    windows_args: Option<Vec<String>>,
    batch_vars: Vec<(String, String)>,
}

#[derive(Debug, Default)]
struct ProviderOverrides {
    top: Vec<String>,
    nested: Vec<String>,
    top_keys: Vec<String>,
    nested_paths: Vec<Vec<String>>,
}

fn sanitize_provider_id_for_filename(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn managed_api_key(settings_config: &Value) -> Option<&str> {
    settings_config
        .get("auth")
        .and_then(|auth| auth.get("OPENAI_API_KEY"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
}

fn extract_top_level_string(document: &DocumentMut, key: &str) -> Option<String> {
    document
        .get(key)
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn take_table(document: &mut DocumentMut, key: &str) -> Option<Table> {
    match document.as_table_mut().remove(key)? {
        Item::Table(table) => Some(table),
        Item::Value(TomlValue::InlineTable(inline)) => Some(inline.into_table()),
        _ => None,
    }
}

fn item_to_table(item: Item) -> Option<Table> {
    match item {
        Item::Table(table) => Some(table),
        Item::Value(TomlValue::InlineTable(inline)) => Some(inline.into_table()),
        _ => None,
    }
}

fn live_provider_table<'a>(document: &'a DocumentMut, id: &str) -> Option<&'a dyn TableLike> {
    document
        .get("model_providers")?
        .as_table_like()?
        .get(id)?
        .as_table_like()
}

/// Apply the `NativeSafe` feature overrides to the provider config document
/// before its top-level keys are rendered as `-c` overrides.
fn apply_provider_feature_overrides(
    document: &mut DocumentMut,
    overrides: &[(&'static str, bool)],
) {
    if overrides.is_empty() {
        return;
    }
    let Some(features) = document
        .as_table_mut()
        .entry("features")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
    else {
        log::warn!(
            "[Codex] launch provider [features] is not a table; managed feature overrides skipped"
        );
        return;
    };
    for (key, enabled) in overrides {
        features.insert(*key, toml_edit::value(*enabled));
    }
}

fn collect_provider_overrides(provider_doc: &DocumentMut) -> ProviderOverrides {
    let mut collected = ProviderOverrides::default();
    for (key, item) in provider_doc.as_table().iter() {
        if PROVIDER_SKIPPED_TOP_KEYS.contains(&key) {
            continue;
        }
        match key {
            "features" => {
                let Some(features) = item.as_table_like() else {
                    log::warn!("[Codex] launch provider [features] is not a table; skipped");
                    continue;
                };
                for (feature_key, feature_item) in features.iter() {
                    if !PROVIDER_MANAGED_FEATURE_KEYS.contains(&feature_key) {
                        log::warn!(
                            "[Codex] launch skips unmanaged provider feature key: features.{feature_key}"
                        );
                        continue;
                    }
                    if let Some(rendered) = render_item(feature_item) {
                        collected.top.push(format!(
                            "features.{}={rendered}",
                            toml_key(feature_key)
                        ));
                    }
                }
            }
            "agents" | "memories" => {
                let Some(table) = item.as_table_like() else {
                    continue;
                };
                for (nested_key, nested_item) in table.iter() {
                    let managed = CODEX_FLOOR_NESTED.iter().any(|segments| {
                        segments.len() == 2 && segments[0] == key && segments[1] == nested_key
                    });
                    if !managed {
                        log::warn!(
                            "[Codex] launch skips unmanaged provider config key: {key}.{nested_key}"
                        );
                        continue;
                    }
                    if let Some(rendered) = render_item(nested_item) {
                        collected.nested.push(format!(
                            "{}.{}={rendered}",
                            key,
                            toml_key(nested_key)
                        ));
                        collected
                            .nested_paths
                            .push(vec![key.to_string(), nested_key.to_string()]);
                    }
                }
            }
            _ if PROVIDER_MANAGED_TOP_KEYS.contains(&key) => {
                if let Some(rendered) = render_item(item) {
                    collected
                        .top
                        .push(format!("{}={rendered}", toml_key(key)));
                    collected.top_keys.push(key.to_string());
                }
            }
            _ => {
                log::warn!("[Codex] launch skips unmanaged provider config key: {key}");
            }
        }
    }
    collected
}

fn render_item(item: &Item) -> Option<String> {
    match item {
        Item::Value(value) => Some(render_value(value)),
        Item::Table(table) => Some(render_table(table)),
        _ => None,
    }
}

/// TOML string: prefer a single-quoted literal (Windows `.bat` cannot pass
/// double quotes), fall back to a basic double-quoted string when the text
/// contains `'` or a control character.
fn toml_string(text: &str) -> String {
    let literal_ok = !text.contains('\'') && !text.chars().any(|c| c.is_control() && c != '\t');
    if literal_ok {
        format!("'{text}'")
    } else {
        let mut value = TomlValue::from(text);
        value.decor_mut().clear();
        value.to_string()
    }
}

fn toml_key(key: &str) -> String {
    let bare = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if bare {
        key.to_string()
    } else {
        toml_string(key)
    }
}

fn render_value(value: &TomlValue) -> String {
    match value {
        TomlValue::String(text) => toml_string(text.value()),
        TomlValue::Array(array) => {
            let items: Vec<String> = array.iter().map(render_value).collect();
            format!("[{}]", items.join(","))
        }
        TomlValue::InlineTable(table) => render_table(table),
        other => {
            let mut other = other.clone();
            other.decor_mut().clear();
            other.to_string()
        }
    }
}

fn render_table(table: &dyn TableLike) -> String {
    let entries: Vec<String> = table
        .iter()
        .filter_map(|(key, item)| {
            let value = match item {
                Item::Value(value) => render_value(value),
                Item::Table(table) => render_table(table),
                _ => return None,
            };
            Some(format!("{}={value}", toml_key(key)))
        })
        .collect();
    format!("{{{}}}", entries.join(","))
}

fn catalog_entry<'a>(catalog: &'a Value, model: &str) -> Option<&'a Value> {
    catalog
        .get("models")?
        .as_array()?
        .iter()
        .find(|entry| entry.get("slug").and_then(Value::as_str) == Some(model))
}

fn value_at<'a>(root: &'a Table, segments: &[&str]) -> Option<&'a TomlValue> {
    let (last, parents) = segments.split_last()?;
    let mut current: &dyn TableLike = root;
    for segment in parents {
        current = current.get(segment)?.as_table_like()?;
    }
    current.get(last)?.as_value()
}

#[derive(Clone, Copy)]
enum ProviderCliTableKind {
    Root,
    Auth,
    Aws,
    AwsCommand,
    Capabilities,
    GatewayOAuth,
    GatewayOAuthCommand,
    GatewayOAuthDelivery,
}

/// Drop `[model_providers.<id>]` keys that Codex 0.179's `-c` frozen
/// whitelist rejects. Only the launch payload is filtered; the database and
/// live `config.toml` stay untouched. Unknown keys are warned by path only,
/// never by value.
fn filter_provider_table_for_cli(provider_id: &str, provider_table: &mut Table) {
    let prefix = format!("model_providers.{provider_id}");
    filter_provider_cli_table(provider_table, &prefix, ProviderCliTableKind::Root);
}

fn filter_provider_cli_table(table: &mut dyn TableLike, prefix: &str, kind: ProviderCliTableKind) {
    let allowed_keys: &[&str] = match kind {
        ProviderCliTableKind::Root => MODEL_PROVIDER_CLI_KEYS,
        ProviderCliTableKind::Auth => MODEL_PROVIDER_AUTH_CLI_KEYS,
        ProviderCliTableKind::Aws => MODEL_PROVIDER_AWS_CLI_KEYS,
        ProviderCliTableKind::AwsCommand => MODEL_PROVIDER_COMMAND_CLI_KEYS,
        ProviderCliTableKind::Capabilities => MODEL_PROVIDER_CAPABILITIES_CLI_KEYS,
        ProviderCliTableKind::GatewayOAuth => MODEL_PROVIDER_GATEWAY_OAUTH_CLI_KEYS,
        ProviderCliTableKind::GatewayOAuthCommand => MODEL_PROVIDER_COMMAND_CLI_KEYS,
        ProviderCliTableKind::GatewayOAuthDelivery => {
            MODEL_PROVIDER_GATEWAY_OAUTH_DELIVERY_CLI_KEYS
        }
    };
    let keys: Vec<String> = table.iter().map(|(key, _)| key.to_string()).collect();
    for key in keys {
        if !allowed_keys.contains(&key.as_str()) {
            log::warn!("[Codex] launch skips unsupported -c provider field: {prefix}.{key}");
            table.remove(&key);
            continue;
        }
        if matches!(kind, ProviderCliTableKind::Root)
            && MODEL_PROVIDER_FREE_MAP_CLI_KEYS.contains(&key.as_str())
        {
            continue;
        }
        let child_kind = match (kind, key.as_str()) {
            (ProviderCliTableKind::Root, "auth") => Some(ProviderCliTableKind::Auth),
            (ProviderCliTableKind::Root, "aws") => Some(ProviderCliTableKind::Aws),
            (ProviderCliTableKind::Root, "capabilities") => {
                Some(ProviderCliTableKind::Capabilities)
            }
            (ProviderCliTableKind::Root, "gateway_oauth") => {
                Some(ProviderCliTableKind::GatewayOAuth)
            }
            (ProviderCliTableKind::Aws, "auth_refresh")
            | (ProviderCliTableKind::Aws, "credential_export") => {
                Some(ProviderCliTableKind::AwsCommand)
            }
            (ProviderCliTableKind::GatewayOAuth, "credential_export") => {
                Some(ProviderCliTableKind::GatewayOAuthCommand)
            }
            (ProviderCliTableKind::GatewayOAuth, "delivery") => {
                Some(ProviderCliTableKind::GatewayOAuthDelivery)
            }
            _ => None,
        };
        if let Some(child_kind) = child_kind {
            if let Some(child_table) = table.get_mut(&key).and_then(Item::as_table_like_mut) {
                let child_prefix = format!("{prefix}.{key}");
                filter_provider_cli_table(child_table, &child_prefix, child_kind);
            }
        }
    }
}

/// Keys in the live provider table that our `-c` provider table override
/// cannot cover. `root` is true for the provider table itself.
fn uncovered_keys(
    base: &dyn TableLike,
    ours: &dyn TableLike,
    prefix: &str,
    root: bool,
    out: &mut Vec<String>,
) {
    for (key, item) in base.iter() {
        let path = format!("{prefix}.{key}");
        match ours.get(key) {
            Some(mine) => {
                if let (Some(base_table), Some(mine_table)) =
                    (item.as_table_like(), mine.as_table_like())
                {
                    uncovered_keys(base_table, mine_table, &path, false, out);
                }
            }
            None => {
                // Unknown keys outside the `-c` whitelist and unknown to
                // `ModelProviderInfo` are also ignored by Codex when loading
                // `config.toml`, so they cannot leak into this launch.
                let harmless_unknown = root
                    && !MODEL_PROVIDER_CLI_KEYS.contains(&key)
                    && !MODEL_PROVIDER_KNOWN_NON_CLI_KEYS.contains(&key);
                let neutralized = root
                    && ((key == "experimental_bearer_token" && ours.contains_key("env_key"))
                        || PROXY_KEPT_CLIENT_KEYS.contains(&key));
                if !harmless_unknown && !neutralized {
                    out.push(path);
                }
            }
        }
    }
}

/// How a live key left behind by the applied provider is handled.
enum Leftover {
    /// Harmless for this launch (routing is overridden or Codex ignores it).
    Ignore,
    /// Write this value so the effective state matches "unset".
    Set(String),
    /// No equivalent override is possible.
    Uncovered,
}

struct Neutral<'a> {
    model: Option<&'a str>,
    /// Catalog entry for `model` in the generated launch catalog, if any.
    entry: Option<&'a Value>,
    /// Whether a launch catalog was generated (so `model_catalog_json` will
    /// be overridden by us).
    catalog: bool,
}

impl Neutral<'_> {
    fn entry_str(&self, field: &str) -> Option<&str> {
        self.entry?.get(field)?.as_str()
    }

    fn model(&self) -> Leftover {
        self.model.map_or(Leftover::Uncovered, |model| {
            Leftover::Set(toml_string(model))
        })
    }

    fn effort(&self) -> Leftover {
        let effort = self
            .entry_str("default_reasoning_level")
            .unwrap_or(CODEX_DEFAULT_EFFORT);
        Leftover::Set(toml_string(effort))
    }

    fn top(&self, key: &str) -> Leftover {
        match key {
            // Routing is overridden; `experimental_bearer_token` / `base_url` /
            // `wire_api` are legacy top-level forms Codex ignores;
            // `disable_response_storage` was removed upstream; `web_search` is
            // just a tool toggle.
            "model_provider"
            | "openai_base_url"
            | "experimental_bearer_token"
            | "base_url"
            | "wire_api"
            | "disable_response_storage"
            | "web_search" => Leftover::Ignore,
            "model_catalog_json" if self.catalog => Leftover::Ignore,
            "model_catalog_json" => Leftover::Uncovered,
            "model" => Leftover::Uncovered,
            "review_model" => self.model(),
            "model_reasoning_effort" | "plan_mode_reasoning_effort" => self.effort(),
            key if CLI_REJECTED_TOP.contains(&key) => Leftover::Ignore,
            "model_verbosity" => Leftover::Set(toml_string(
                self.entry_str("default_verbosity")
                    .unwrap_or(CODEX_DEFAULT_VERBOSITY),
            )),
            "model_context_window" => self
                .entry
                .and_then(|entry| entry.get("context_window"))
                .and_then(Value::as_u64)
                .map_or(Leftover::Uncovered, |window| {
                    Leftover::Set(window.to_string())
                }),
            "model_auto_compact_token_limit" => self.auto_compact_token_limit(),
            _ => Leftover::Uncovered,
        }
    }

    fn auto_compact_token_limit(&self) -> Leftover {
        let limit = self
            .entry
            .and_then(|entry| entry.get("auto_compact_token_limit"))
            .and_then(Value::as_u64)
            .filter(|limit| *limit > 0)
            .or_else(|| {
                self.entry
                    .and_then(|entry| entry.get("context_window"))
                    .and_then(Value::as_u64)
                    .filter(|window| *window > 0)
                    .map(|window| (u128::from(window) * 9 / 10) as u64)
            });
        limit.map_or(Leftover::Uncovered, |limit| {
            Leftover::Set(limit.to_string())
        })
    }

    fn nested(&self, segments: &[&str]) -> Leftover {
        match segments.last().copied() {
            Some("default_subagent_reasoning_effort") => self.effort(),
            // Subagent/memory models default to the main model when unset.
            Some(_) => self.model(),
            None => Leftover::Uncovered,
        }
    }
}

/// Build the launch plan (overrides, env, optional catalog) for one provider.
///
/// `live_config_toml` is the current runtime root's `config.toml` (empty when
/// missing); it is only read to detect and neutralize leftover keys.
/// `catalog_file_path` must be an absolute path because `-c` relative paths
/// resolve against the process cwd, not `CODEX_HOME`.
fn build_launch_plan(
    provider_name: &str,
    category: &str,
    settings_config: &str,
    catalog_tool_profile: CodexCatalogToolProfile,
    live_config_toml: &str,
    catalog_file_path: &str,
) -> Result<CodexLaunchPlan, String> {
    let parsed: Value = serde_json::from_str(settings_config)
        .map_err(|error| format!("Failed to parse provider settings: {error}"))?;
    let config_toml = parsed
        .get("config")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    let live = if live_config_toml.trim().is_empty() {
        DocumentMut::new()
    } else {
        live_config_toml
            .parse::<DocumentMut>()
            .map_err(|error| format!("Codex 的 config.toml 无法解析：{error}"))?
    };
    if live.get("profile").and_then(Item::as_str).is_some() {
        return Err(
            "Codex 的 config.toml 选择了 profile，其设置会盖过启动参数。请先切换渠道后再启动 CLI"
                .to_string(),
        );
    }

    let is_official = category == "official";
    let model_discovery_enabled =
        !is_official && extract_codex_model_discovery_enabled(&parsed);
    let live_is_official = matches!(
        extract_top_level_string(&live, "model_provider").as_deref(),
        None | Some("openai")
    ) && live.get("model_catalog_json").is_none()
        && live.get("openai_base_url").is_none();
    if is_official
        && !live_is_official
        && (live.get("model_catalog_json").is_some() || live.get("openai_base_url").is_some())
    {
        return Err(
            "当前生效配置包含第三方模型目录或地址覆盖，请先应用官方账号后再启动 CLI".to_string(),
        );
    }

    let mut provider_doc = if config_toml.is_empty() {
        DocumentMut::new()
    } else {
        config_toml
            .parse::<DocumentMut>()
            .map_err(|error| format!("Failed to parse provider config: {error}"))?
    };
    apply_provider_feature_overrides(
        &mut provider_doc,
        codex_feature_overrides_for_tool_profile(catalog_tool_profile),
    );
    if model_discovery_enabled {
        apply_provider_feature_overrides(&mut provider_doc, &[("api_key_model_discovery", true)]);
    }

    let model = extract_top_level_string(&provider_doc, "model");
    let mut plan = CodexLaunchPlan {
        overrides: Vec::new(),
        env: Vec::new(),
        catalog_json: None,
    };
    let mut uncovered: Vec<String> = Vec::new();

    if is_official {
        plan.overrides
            .push(format!("model_provider={}", toml_string("openai")));
    } else {
        let providers = take_table(&mut provider_doc, "model_providers").ok_or_else(|| {
            "This provider has no model provider configuration to launch with".to_string()
        })?;
        let selector = extract_top_level_string(&provider_doc, "model_provider");
        let provider_id = selector
            .or_else(|| providers.iter().next().map(|(key, _)| key.to_string()))
            .ok_or_else(|| {
                "This provider has no model provider configuration to launch with".to_string()
            })?;
        let provider_item = providers.get(&provider_id).cloned().ok_or_else(|| {
            format!("Provider table '{provider_id}' is missing from this provider's config")
        })?;
        let mut provider_table = item_to_table(provider_item)
            .ok_or_else(|| format!("Provider table '{provider_id}' is not a table"))?;

        // Codex decides `ModelProviderInfo::is_openai()` by exact name match.
        // Leaving the template's `name = "OpenAI"` would make a third-party
        // provider take the official OpenAI path. Use the display name and
        // fall back when it would still collide with the built-in one.
        let trimmed_name = provider_name.trim();
        let display_name = if trimmed_name.is_empty() || trimmed_name.eq_ignore_ascii_case("OpenAI")
        {
            "AI Toolbox"
        } else {
            trimmed_name
        };
        provider_table.insert("name", toml_edit::value(display_name));

        // A managed API key travels through the process environment and is
        // referenced by the provider table's `env_key`. `env_key` outranks a
        // leftover `experimental_bearer_token` in the live table, so the old
        // bearer token cannot leak into this launch.
        if let Some(api_key) = managed_api_key(&parsed) {
            let _ = provider_table.remove("experimental_bearer_token");
            provider_table.insert(
                "env_key",
                toml_edit::value(AI_TOOLBOX_CODEX_API_KEY),
            );
            plan.env
                .push((AI_TOOLBOX_CODEX_API_KEY.to_string(), api_key.to_string()));
        }

        // Side-channel launch never rewrites `auth.json`, so `Auto`/`Strip`
        // both mean "do not read the global auth.json"; only an explicit
        // `keep` asks Codex to treat the provider as first-party-auth-backed.
        let requires_openai_auth_mode = parsed
            .as_object()
            .map(resolve_codex_requires_openai_auth_mode)
            .unwrap_or(RequiresOpenaiAuthMode::Auto);
        provider_table.insert(
            "requires_openai_auth",
            toml_edit::value(requires_openai_auth_mode == RequiresOpenaiAuthMode::Keep),
        );
        // Fill defaults explicitly so a live same-named table cannot leak its
        // `wire_api` / websocket settings into this launch.
        if !provider_table.contains_key("wire_api") {
            provider_table.insert("wire_api", toml_edit::value("responses"));
        }
        if !provider_table.contains_key("supports_websockets") {
            provider_table.insert("supports_websockets", toml_edit::value(false));
        }

        if model_discovery_enabled {
            let has_explicit_catalog_url = provider_table
                .get("model_catalog_url")
                .and_then(|item| item.as_str())
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false);
            if !has_explicit_catalog_url {
                if let Some(url) = provider_table
                    .get("base_url")
                    .and_then(|item| item.as_str())
                    .and_then(derive_codex_model_catalog_url)
                {
                    provider_table.insert("model_catalog_url", toml_edit::value(url));
                }
            }
        }

        filter_provider_table_for_cli(&provider_id, &mut provider_table);

        if let Some(base) = live_provider_table(&live, &provider_id) {
            uncovered_keys(
                base,
                &provider_table,
                &format!("model_providers.{provider_id}"),
                true,
                &mut uncovered,
            );
        }

        plan.overrides
            .push(format!("model_provider={}", toml_string(&provider_id)));
        plan.overrides.push(format!(
            "model_providers.{}={}",
            toml_key(&provider_id),
            render_table(&provider_table)
        ));
    }

    let provider_overrides = collect_provider_overrides(&provider_doc);
    for entry in &provider_overrides.top {
        plan.overrides.push(entry.clone());
    }

    if is_official && live_is_official {
        // The live config already belongs to the official channel, so its
        // keys (`model`, `model_context_window`, `review_model`, `[agents].*`,
        // …) are this session's own settings, not leftovers from another
        // provider. Pin the live model when the official provider card itself
        // sets none, so a later switch of the global applied provider to a
        // third-party channel cannot leak into this window on `/clear`.
        if !provider_overrides
            .top_keys
            .iter()
            .any(|key| key == "model")
        {
            if let Some(live_model) = extract_top_level_string(&live, "model") {
                plan.overrides
                    .push(format!("model={}", toml_string(&live_model)));
            }
        }
        for entry in &provider_overrides.nested {
            plan.overrides.push(entry.clone());
        }
        return Ok(plan);
    }

    // Generate a launch-scoped catalog so `/model` lists this provider's
    // models instead of the applied provider's catalog. Official providers
    // keep the built-in catalog; model discovery uses Codex's own `/models`
    // query instead of a launch catalog.
    let catalog_value: Option<Value> = if is_official || model_discovery_enabled {
        None
    } else {
        build_codex_launch_catalog(&parsed, config_toml, catalog_tool_profile)
    };
    let catalog_generated = catalog_value.is_some();
    let entry = catalog_value
        .as_ref()
        .and_then(|catalog| model.as_deref().and_then(|model| catalog_entry(catalog, model)));
    let neutral = Neutral {
        model: model.as_deref(),
        entry,
        catalog: catalog_generated,
    };

    for key in CODEX_FLOOR_TOP.iter().chain(CODEX_EXCLUSIVE_TOP.iter()) {
        if live.get(key).is_none()
            || provider_overrides
                .top_keys
                .iter()
                .any(|set_key| set_key == key)
        {
            continue;
        }
        match neutral.top(key) {
            Leftover::Ignore => {}
            Leftover::Set(value) => plan.overrides.push(format!("{key}={value}")),
            Leftover::Uncovered => uncovered.push((*key).to_string()),
        }
    }

    for entry in &provider_overrides.nested {
        plan.overrides.push(entry.clone());
    }
    for segments in CODEX_FLOOR_NESTED {
        let targeted = provider_overrides
            .nested_paths
            .iter()
            .any(|path| path.iter().map(String::as_str).eq(segments.iter().copied()));
        if targeted || value_at(live.as_table(), segments).is_none() {
            continue;
        }
        let path = segments.join(".");
        match neutral.nested(segments) {
            Leftover::Ignore => {}
            Leftover::Set(value) => plan.overrides.push(format!("{path}={value}")),
            Leftover::Uncovered => uncovered.push(path),
        }
    }

    if let Some(catalog) = catalog_value {
        let catalog_json = serde_json::to_string_pretty(&catalog)
            .map_err(|error| format!("Failed to serialize launch model catalog: {error}"))?;
        plan.overrides.push(format!(
            "model_catalog_json={}",
            toml_string(catalog_file_path)
        ));
        plan.catalog_json = Some(catalog_json);
    }

    if !uncovered.is_empty() {
        let keys = uncovered.join(", ");
        return Err(format!(
            "Codex 的 config.toml 里残留了当前已应用渠道的配置项：{keys}，命令行参数无法覆盖，可能把它的设置带给「{provider_name}」。请先「应用」该供应商后再启动 CLI"
        ));
    }

    Ok(plan)
}

/// Convert plan overrides into CLI args and (Windows `.bat` only) batch
/// variables. The batch path rejects characters cmd cannot pass safely
/// through `call` plus `%VAR%` expansion.
fn build_launch_invocation(
    overrides: &[String],
    full_access: bool,
    windows_batch: bool,
) -> Result<CodexLaunchInvocation, String> {
    if windows_batch {
        if overrides.len() > CODEX_OVERRIDE_BATCH_VAR_LIMIT {
            return Err(format!(
                "该供应商需要覆盖的 Codex 配置项过多（{} 项，上限 {} 项），Windows 终端无法传递；请先「应用」该供应商后再启动 CLI",
                overrides.len(),
                CODEX_OVERRIDE_BATCH_VAR_LIMIT
            ));
        }
        if let Some(offending) = overrides.iter().find(|value| value.contains(['"', '%', '^'])) {
            let offending_key = offending.split('=').next().unwrap_or("override");
            return Err(format!(
                "该供应商的 Codex 配置里有 Windows 终端无法安全传递的字符（\" % ^），请先「应用」该供应商后再启动 CLI（配置项：{offending_key}）"
            ));
        }
    }

    let mut args = Vec::new();
    let mut windows_args = windows_batch.then(Vec::new);
    let mut batch_vars = Vec::new();
    for (index, value) in overrides.iter().enumerate() {
        args.push("-c".to_string());
        args.push(value.clone());
        if let Some(rendered) = windows_args.as_mut() {
            let variable = format!("AI_TOOLBOX_CODEX_C{index}");
            rendered.push("-c".to_string());
            rendered.push(format!("\"%{variable}%\""));
            batch_vars.push((variable, value.clone()));
        }
    }
    if full_access {
        args.push("--dangerously-bypass-approvals-and-sandbox".to_string());
        if let Some(rendered) = windows_args.as_mut() {
            rendered.push("--dangerously-bypass-approvals-and-sandbox".to_string());
        }
    }

    Ok(CodexLaunchInvocation {
        args,
        windows_args,
        batch_vars,
    })
}

fn write_local_temp_file(path: &Path, content: &str) -> Result<(), String> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("Failed to create temporary Codex file: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("Failed to set temporary Codex file permissions: {error}"))?;
    }
    file.write_all(content.as_bytes())
        .map_err(|error| format!("Failed to write temporary Codex file: {error}"))
}

#[cfg(target_os = "windows")]
fn write_wsl_temp_file(distro: &str, linux_path: &str, content: &str) -> Result<(), String> {
    let mut child = Command::new("wsl")
        .args([
            "-d",
            distro,
            "--exec",
            "sh",
            "-c",
            "umask 077 && cat > \"$1\" && chmod 600 \"$1\"",
            "sh",
            linux_path,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| format!("Failed to create WSL temp file: {error}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Failed to open WSL temp file stdin".to_string())?;
    if let Err(error) = stdin.write_all(content.as_bytes()) {
        let _ = child.kill();
        return Err(format!("Failed to write WSL temp file: {error}"));
    }
    drop(stdin);

    let output = child
        .wait_with_output()
        .map_err(|error| format!("Failed to finish WSL temp file write: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Failed to write WSL temp file: {stderr}"));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn remove_wsl_file(distro: &str, linux_path: &str) {
    let _ = Command::new("wsl")
        .args(["-d", distro, "--exec", "rm", "-f", linux_path])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

/// Convert the user-selected folder into a Linux path for the WSL shell.
/// The folder picker returns a Windows path, but `cd` runs inside the distro.
#[cfg(target_os = "windows")]
fn wsl_launch_cwd(cwd: Option<&Path>) -> Option<PathBuf> {
    cwd.map(|path| {
        let windows_path = path.to_string_lossy();
        let linux_path = crate::coding::wsl::windows_to_wsl_path(&windows_path)
            .unwrap_or_else(|_| {
                crate::coding::runtime_location::parse_wsl_unc_path(&windows_path)
                    .map(|info| info.linux_path)
                    .unwrap_or_else(|| windows_path.to_string())
            });
        PathBuf::from(linux_path)
    })
}

/// Launch a Codex session for one provider without touching the live config.
pub(crate) async fn launch_codex_provider_cli_session(
    runtime_location: &RuntimeLocationInfo,
    provider_id: &str,
    provider_name: &str,
    category: &str,
    settings_config: &str,
    catalog_tool_profile: CodexCatalogToolProfile,
    full_access: bool,
    cwd: Option<&Path>,
    preferred_terminal: Option<&str>,
) -> Result<(), String> {
    let config_path = runtime_location.host_path.join("config.toml");
    let live_config_toml =
        crate::coding::file_io::read_text_file_with_timeout(config_path, "Codex config.toml")
            .await?;

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let short_suffix = &suffix[..12];
    let catalog_file_path = match runtime_location.mode {
        RuntimeLocationMode::LocalWindows => std::env::temp_dir()
            .join(format!("aitb-codex-catalog-{short_suffix}.json"))
            .to_string_lossy()
            .to_string(),
        RuntimeLocationMode::WslDirect => format!("/tmp/aitb-codex-catalog-{short_suffix}.json"),
    };

    let plan = build_launch_plan(
        provider_name,
        category,
        settings_config,
        catalog_tool_profile,
        &live_config_toml,
        &catalog_file_path,
    )?;

    let banner =
        "Using temporary Codex launch overrides (does not change applied config)".to_string();
    let safe_id = sanitize_provider_id_for_filename(provider_id);

    match runtime_location.mode {
        RuntimeLocationMode::LocalWindows => {
            let root = &runtime_location.host_path;
            // Git Bash receives normal POSIX args; other Windows terminals run
            // the `.bat` and need batch variables for safe `-c` passing.
            let windows_batch = cfg!(target_os = "windows")
                && preferred_terminal.map(str::trim) != Some("gitbash");
            let invocation =
                build_launch_invocation(&plan.overrides, full_access, windows_batch)?;

            let mut cleanup_paths = Vec::new();
            if let Some(catalog_json) = plan.catalog_json.as_deref() {
                let catalog_path = PathBuf::from(&catalog_file_path);
                write_local_temp_file(&catalog_path, catalog_json)?;
                cleanup_paths.push(catalog_path);
            }

            let program = resolve_local_codex_program().path.to_string_lossy().to_string();
            let mut env = plan.env;
            env.push((
                "CODEX_HOME".to_string(),
                root.to_string_lossy().to_string(),
            ));
            let spec = CliLaunchSpec {
                program,
                args: invocation.args,
                env,
                cwd: cwd.map(Path::to_path_buf),
                cleanup_paths: cleanup_paths.clone(),
                banner,
                safe_id,
                preferred_terminal: preferred_terminal.map(str::to_string),
                batch_vars: invocation.batch_vars,
                windows_args: invocation.windows_args,
            };
            let result = launch_local(&spec);
            if result.is_err() {
                // The launcher never ran, so nothing will delete the file.
                for path in &cleanup_paths {
                    let _ = fs::remove_file(path);
                }
            }
            result
        }
        // On non-Windows the arm returns before the Windows-only tail; that
        // tail is intentionally unreachable there but must still type-check.
        #[cfg_attr(not(target_os = "windows"), allow(unreachable_code))]
        RuntimeLocationMode::WslDirect => {
            let wsl = runtime_location
                .wsl
                .as_ref()
                .ok_or_else(|| "Missing WSL runtime metadata for Codex CLI launch".to_string())?;

            #[cfg(target_os = "windows")]
            {
                let invocation = build_launch_invocation(&plan.overrides, full_access, false)?;
                let mut cleanup_paths = Vec::new();
                if let Some(catalog_json) = plan.catalog_json.as_deref() {
                    write_wsl_temp_file(&wsl.distro, &catalog_file_path, catalog_json)?;
                    cleanup_paths.push(PathBuf::from(&catalog_file_path));
                }
                let mut env = plan.env;
                env.push(("CODEX_HOME".to_string(), wsl.linux_path.clone()));
                let spec = CliLaunchSpec {
                    program: "codex".to_string(),
                    args: invocation.args,
                    env,
                    cwd: wsl_launch_cwd(cwd),
                    cleanup_paths,
                    banner,
                    safe_id,
                    preferred_terminal: preferred_terminal.map(str::to_string),
                    batch_vars: invocation.batch_vars,
                    windows_args: invocation.windows_args,
                };
                let result = launch_wsl(&wsl.distro, &spec);
                if result.is_err() && plan.catalog_json.is_some() {
                    remove_wsl_file(&wsl.distro, &catalog_file_path);
                }
                result
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = (wsl, plan, full_access, cwd, preferred_terminal, banner, safe_id);
                Err("WSL Direct Codex CLI launch is only supported on Windows".to_string())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_launch_invocation, build_launch_plan, sanitize_provider_id_for_filename,
        CodexCatalogToolProfile, CodexLaunchPlan, Leftover, Neutral, AI_TOOLBOX_CODEX_API_KEY,
        CODEX_OVERRIDE_BATCH_VAR_LIMIT,
    };

    const TEST_CATALOG_PATH: &str = "/tmp/aitb-codex-catalog-test.json";

    const RELAY_CONFIG: &str = r#"
model = "gpt-5"
model_provider = "custom"

[model_providers.custom]
name = "Relay"
base_url = "https://relay.example/v1"
wire_api = "responses"
env_key = "OPENAI_API_KEY"
"#;

    const KIMI_CONFIG: &str = r#"
model = "kimi-k2"
model_provider = "custom"

[model_providers.custom]
name = "Kimi"
base_url = "https://api.moonshot.cn/v1"
wire_api = "responses"
"#;

    fn settings(config: &str, api_key: Option<&str>) -> String {
        let auth = match api_key {
            Some(key) => format!(r#""auth": {{"OPENAI_API_KEY": "{key}"}}"#),
            None => r#""auth": {}"#.to_string(),
        };
        format!(
            r#"{{"config": {}, {auth}}}"#,
            serde_json::to_string(config).unwrap()
        )
    }

    fn settings_with_catalog(config: &str, models: serde_json::Value) -> String {
        serde_json::json!({
            "config": config,
            "auth": {},
            "modelCatalog": { "models": models }
        })
        .to_string()
    }

    fn settings_with_model_discovery(config: &str, models: serde_json::Value) -> String {
        serde_json::json!({
            "config": config,
            "auth": {},
            "modelCatalog": { "models": models },
            "modelDiscoveryEnabled": true
        })
        .to_string()
    }

    fn settings_with_requires_mode(config: &str, mode: &str) -> String {
        serde_json::json!({
            "config": config,
            "auth": {},
            "requiresOpenaiAuthMode": mode
        })
        .to_string()
    }

    fn build_plan(
        name: &str,
        category: &str,
        settings_config: &str,
        profile: CodexCatalogToolProfile,
        live: &str,
    ) -> Result<CodexLaunchPlan, String> {
        build_launch_plan(
            name,
            category,
            settings_config,
            profile,
            live,
            TEST_CATALOG_PATH,
        )
    }

    fn provider_table_override<'a>(plan: &'a CodexLaunchPlan, id: &str) -> &'a str {
        let prefix = format!("model_providers.{id}=");
        plan.overrides
            .iter()
            .find_map(|item| item.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("missing provider table override for {id}"))
    }

    #[test]
    fn third_party_provider_uses_provider_id_and_env_key() {
        let plan = build_plan(
            "Relay",
            "custom",
            &settings(RELAY_CONFIG, Some("sk-test")),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(plan.overrides.contains(&"model_provider='custom'".to_string()));
        let table = provider_table_override(&plan, "custom");
        assert!(table.contains("name='Relay'"));
        assert!(table.contains("base_url='https://relay.example/v1'"));
        assert!(table.contains("wire_api='responses'"));
        assert!(table.contains("env_key='AI_TOOLBOX_CODEX_API_KEY'"));
        assert!(table.contains("requires_openai_auth=false"));
        assert!(table.contains("supports_websockets=false"));
        assert!(!table.contains("experimental_bearer_token"));
        assert_eq!(
            plan.env,
            vec![(AI_TOOLBOX_CODEX_API_KEY.to_string(), "sk-test".to_string())]
        );
        assert!(plan.overrides.iter().all(|item| !item.contains("sk-test")));
        assert!(plan
            .overrides
            .iter()
            .all(|item| !item.contains("aitb-launch")));
        assert!(plan.overrides.contains(&"model='gpt-5'".to_string()));
        assert!(plan.overrides.iter().all(|item| !item.contains('"')));
    }

    #[test]
    fn requires_openai_auth_mode_keep_is_written_explicitly() {
        let keep = build_plan(
            "Kimi",
            "custom",
            &settings_with_requires_mode(KIMI_CONFIG, "keep"),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(provider_table_override(&keep, "custom").contains("requires_openai_auth=true"));

        let strip = build_plan(
            "Kimi",
            "custom",
            &settings_with_requires_mode(KIMI_CONFIG, "strip"),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(provider_table_override(&strip, "custom").contains("requires_openai_auth=false"));

        let auto = build_plan(
            "Kimi",
            "custom",
            &settings(KIMI_CONFIG, None),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(provider_table_override(&auto, "custom").contains("requires_openai_auth=false"));
    }

    #[test]
    fn custom_provider_id_from_provider_config_is_preserved() {
        let config = r#"
model = "kimi-k2"
model_provider = "kimi"

[model_providers.kimi]
name = "Kimi"
base_url = "https://api.moonshot.cn/v1"
wire_api = "responses"
"#;
        let plan = build_plan(
            "Kimi",
            "custom",
            &settings(config, Some("sk-kimi")),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(plan.overrides.contains(&"model_provider='kimi'".to_string()));
        assert!(plan
            .overrides
            .iter()
            .any(|item| item.starts_with("model_providers.kimi=")));
        assert!(plan
            .overrides
            .iter()
            .all(|item| !item.contains("aitb-launch")));
    }

    #[test]
    fn safe_profile_launch_disables_untrusted_as_tool_output() {
        let config = r#"
model = "doubao-seed-2-1-pro"
model_provider = "custom"

[model_providers.custom]
name = "DouBao"
base_url = "https://ark.cn-beijing.volces.com/api/v3"
wire_api = "responses"
"#;
        let safe = build_plan(
            "DouBao",
            "custom",
            &settings(config, None),
            CodexCatalogToolProfile::NativeSafe,
            "",
        )
        .unwrap();
        assert!(safe
            .overrides
            .contains(&"features.untrusted_as_tool_output=false".to_string()));

        let full = build_plan(
            "DouBao",
            "custom",
            &settings(config, None),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(!full
            .overrides
            .iter()
            .any(|item| item.starts_with("features.untrusted_as_tool_output")));
    }

    #[test]
    fn model_discovery_launch_skips_catalog_and_injects_feature() {
        let config = r#"
model = "vendor-model"
model_provider = "custom"

[model_providers.custom]
name = "Local Relay"
base_url = "http://127.0.0.1:37123/openai/v1"
wire_api = "responses"
"#;
        let settings = settings_with_model_discovery(
            config,
            serde_json::json!([{ "model": "vendor-model", "displayName": "Vendor Model" }]),
        );
        let plan = build_plan(
            "Local Relay",
            "custom",
            &settings,
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(plan.catalog_json.is_none());
        assert!(plan
            .overrides
            .iter()
            .all(|item| !item.starts_with("model_catalog_json=")));
        assert!(plan
            .overrides
            .contains(&"features.api_key_model_discovery=true".to_string()));
        assert!(provider_table_override(&plan, "custom")
            .contains("model_catalog_url='http://127.0.0.1:37123/openai/v1/models'"));
        assert!(plan
            .overrides
            .iter()
            .all(|item| !item.starts_with("model_providers.custom.model_catalog_url=")));
    }

    #[test]
    fn model_discovery_launch_https_without_query_keeps_builtin_catalog_url() {
        let settings = settings_with_model_discovery(
            RELAY_CONFIG,
            serde_json::json!([{ "model": "gpt-5", "displayName": "GPT-5" }]),
        );
        let plan = build_plan(
            "Relay",
            "custom",
            &settings,
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(plan.catalog_json.is_none());
        assert!(plan
            .overrides
            .contains(&"features.api_key_model_discovery=true".to_string()));
        let table = provider_table_override(&plan, "custom");
        assert!(!table.contains("model_catalog_url"));
        assert!(plan
            .overrides
            .iter()
            .all(|item| !item.starts_with("model_providers.custom.model_catalog_url=")));
    }

    #[test]
    fn model_discovery_launch_query_base_derives_url_without_query() {
        let config = r#"
model = "vendor-model"
model_provider = "custom"

[model_providers.custom]
name = "Query Relay"
base_url = "https://relay.example/v1?api-version=2025-01-01"
wire_api = "responses"
"#;
        let settings = settings_with_model_discovery(
            config,
            serde_json::json!([{ "model": "vendor-model" }]),
        );
        let plan = build_plan(
            "Query Relay",
            "custom",
            &settings,
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(provider_table_override(&plan, "custom")
            .contains("model_catalog_url='https://relay.example/v1/models'"));
        assert!(plan
            .overrides
            .iter()
            .all(|item| !item.starts_with("model_providers.custom.model_catalog_url=")));
    }

    #[test]
    fn model_discovery_launch_keeps_explicit_catalog_url() {
        let config = r#"
model = "vendor-model"
model_provider = "custom"

[model_providers.custom]
name = "Explicit Relay"
base_url = "http://127.0.0.1:8080/v1"
model_catalog_url = "https://explicit.example/catalog"
wire_api = "responses"
"#;
        let settings = settings_with_model_discovery(
            config,
            serde_json::json!([{ "model": "vendor-model" }]),
        );
        let plan = build_plan(
            "Explicit Relay",
            "custom",
            &settings,
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(provider_table_override(&plan, "custom")
            .contains("model_catalog_url='https://explicit.example/catalog'"));
        assert!(plan
            .overrides
            .iter()
            .all(|item| !item.contains("http://127.0.0.1:8080/v1/models")));
    }

    #[test]
    fn model_discovery_launch_rejects_live_catalog_pointer() {
        let live = "model_catalog_json = \"/old/catalog.json\"\n";
        let settings = settings_with_model_discovery(
            RELAY_CONFIG,
            serde_json::json!([{ "model": "gpt-5" }]),
        );
        let error = build_plan(
            "Relay",
            "custom",
            &settings,
            CodexCatalogToolProfile::Full,
            live,
        )
        .unwrap_err();
        assert!(error.contains("model_catalog_json"), "error={error}");
        assert!(error.contains("请先「应用」该供应商后再启动 CLI"), "error={error}");
    }

    #[test]
    fn model_discovery_launch_official_ignores_flag() {
        let settings = serde_json::json!({
            "config": "model = \"gpt-5.4\"\n",
            "auth": {},
            "modelDiscoveryEnabled": true
        })
        .to_string();
        let plan = build_plan(
            "OpenAI",
            "official",
            &settings,
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(plan
            .overrides
            .iter()
            .all(|item| item != "features.api_key_model_discovery=true"));
    }

    #[test]
    fn native_safe_launch_catalog_omits_private_tool_types() {
        let config = r#"
model = "doubao-seed-2-1-pro"
model_provider = "custom"

[model_providers.custom]
name = "OpenAI"
base_url = "https://ark.cn-beijing.volces.com/api/v3"
wire_api = "responses"
"#;
        let settings = settings_with_catalog(
            config,
            serde_json::json!([
                { "model": "doubao-seed-2-1-pro", "displayName": "Doubao Seed 2.1 Pro" }
            ]),
        );
        let plan = build_plan(
            "Doubao",
            "custom",
            &settings,
            CodexCatalogToolProfile::NativeSafe,
            "",
        )
        .unwrap();
        let catalog: serde_json::Value =
            serde_json::from_str(plan.catalog_json.as_deref().unwrap()).unwrap();
        let model = &catalog["models"][0];
        assert!(model.get("apply_patch_tool_type").is_none());
        assert!(model.get("web_search_tool_type").is_none());
        assert_eq!(model["supports_search_tool"], serde_json::json!(false));
        assert_eq!(model["multi_agent_version"], serde_json::json!("disabled"));
        assert_eq!(model["shell_type"], serde_json::json!("unified_exec"));
        assert_eq!(model["support_verbosity"], serde_json::json!(false));
        assert_eq!(
            model["supports_parallel_tool_calls"],
            serde_json::json!(false)
        );
        assert_eq!(
            model["supports_image_detail_original"],
            serde_json::json!(false)
        );
        assert_eq!(
            model["supports_reasoning_summaries"],
            serde_json::json!(true)
        );
        assert_eq!(
            model["default_reasoning_summary"],
            serde_json::json!("none")
        );
        assert!(plan.overrides.contains(&format!(
            "model_catalog_json='{TEST_CATALOG_PATH}'"
        )));
    }

    #[test]
    fn custom_provider_launch_carries_its_own_model_catalog() {
        let config = r#"
model = "deepseek-v4.1-flash"
model_provider = "custom"

[model_providers.custom]
name = "Relay"
base_url = "https://relay.example/v1"
wire_api = "responses"
"#;
        let settings = settings_with_catalog(
            config,
            serde_json::json!([
                { "model": "deepseek-v4.1-flash", "displayName": "DeepSeek V4.1 Flash" },
                { "model": "glm-5.3", "displayName": "GLM-5.3" }
            ]),
        );
        let plan = build_plan(
            "Relay",
            "custom",
            &settings,
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(plan.overrides.contains(&format!(
            "model_catalog_json='{TEST_CATALOG_PATH}'"
        )));

        let catalog: serde_json::Value =
            serde_json::from_str(plan.catalog_json.as_deref().unwrap()).unwrap();
        let slugs: Vec<&str> = catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|model| model["slug"].as_str())
            .collect();
        assert_eq!(slugs, vec!["deepseek-v4.1-flash", "glm-5.3"]);
    }

    #[test]
    fn custom_provider_launch_seeds_session_model_without_mapping() {
        let config = r#"
model = "gpt-5"
model_provider = "custom"

[model_providers.custom]
name = "Relay"
base_url = "https://relay.example/v1"
wire_api = "responses"
"#;
        let plan = build_plan(
            "Relay",
            "custom",
            &settings(config, None),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        let catalog: serde_json::Value =
            serde_json::from_str(plan.catalog_json.as_deref().unwrap()).unwrap();
        let slugs: Vec<&str> = catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|model| model["slug"].as_str())
            .collect();
        assert_eq!(slugs, vec!["gpt-5"]);
    }

    #[test]
    fn official_provider_does_not_write_a_launch_catalog() {
        let config = "model = \"gpt-5.5\"\n";
        let plan = build_plan(
            "OpenAI",
            "official",
            &settings(config, None),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(plan.catalog_json.is_none());
        assert!(plan.env.is_empty());
        assert!(!plan
            .overrides
            .iter()
            .any(|item| item.starts_with("model_catalog_json")));
    }

    #[test]
    fn official_provider_targets_builtin_openai_provider() {
        let config = "model = \"gpt-5.5\"\n";
        let plan = build_plan(
            "OpenAI",
            "official",
            &settings(config, None),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(plan.overrides.contains(&"model_provider='openai'".to_string()));
        assert!(plan.overrides.contains(&"model='gpt-5.5'".to_string()));
        assert!(!plan
            .overrides
            .iter()
            .any(|item| item.starts_with("model_providers")));
    }

    #[test]
    fn official_provider_neutralizes_live_effort_leftovers() {
        let config = "model = \"gpt-5.5\"\n";
        let plan = build_plan(
            "OpenAI",
            "official",
            &settings(config, None),
            CodexCatalogToolProfile::Full,
            "model_provider = \"custom\"\nmodel_reasoning_effort = \"xhigh\"\n",
        )
        .unwrap();
        assert!(plan
            .overrides
            .contains(&"model_reasoning_effort='medium'".to_string()));
    }

    #[test]
    fn official_provider_reuses_live_official_config_and_pins_live_model() {
        for live in [
            "model = \"gpt-5.4\"\nmodel_context_window = 1000000\n",
            "model_provider = \"openai\"\nmodel = \"gpt-5.4\"\nmodel_context_window = 1000000\n",
        ] {
            let plan = build_plan(
                "OpenAI",
                "official",
                &settings("", None),
                CodexCatalogToolProfile::Full,
                live,
            )
            .unwrap_or_else(|error| panic!("live={live:?} error={error}"));
            assert!(plan.overrides.contains(&"model_provider='openai'".to_string()));
            assert!(plan.overrides.contains(&"model='gpt-5.4'".to_string()));
            // Live official keys are kept, not neutralized or reported uncovered.
            assert!(!plan
                .overrides
                .iter()
                .any(|item| item.starts_with("model_context_window")));
            assert!(plan.catalog_json.is_none());
        }
    }

    #[test]
    fn official_provider_rejects_third_party_live_model_leftover() {
        let live = "model_provider = \"custom\"\nmodel = \"deepseek-v4\"\n";
        let error = build_plan(
            "OpenAI",
            "official",
            &settings("", None),
            CodexCatalogToolProfile::Full,
            live,
        )
        .unwrap_err();
        assert!(error.contains("残留"), "error={error}");
        assert!(error.contains("配置项：model，"), "error={error}");
    }

    #[test]
    fn official_provider_rejects_live_third_party_catalog_or_base_url_override() {
        let config = "model = \"gpt-5.5\"\n";
        let settings = settings(config, None);
        for live in [
            "model_catalog_json = \"custom.json\"\n",
            "openai_base_url = \"https://relay.example/v1\"\n",
        ] {
            let error = build_plan(
                "OpenAI",
                "official",
                &settings,
                CodexCatalogToolProfile::Full,
                live,
            )
            .unwrap_err();
            assert!(error.contains("第三方模型目录或地址覆盖"), "error={error}");
            assert!(error.contains("请先应用官方账号"), "error={error}");
        }
    }

    #[test]
    fn live_profile_selector_refuses_launch() {
        for (settings_config, category) in [
            (settings(RELAY_CONFIG, Some("sk-test")), "custom"),
            (settings("model = \"gpt-5.5\"\n", None), "official"),
        ] {
            let error = build_plan(
                "Relay",
                category,
                &settings_config,
                CodexCatalogToolProfile::Full,
                "profile = \"work\"\n",
            )
            .unwrap_err();
            assert!(error.contains("profile"), "error={error}");
            assert!(error.contains("切换渠道"), "error={error}");
        }
    }

    #[test]
    fn custom_provider_without_table_is_rejected() {
        let config = "model = \"gpt-5\"\n";
        let error = build_plan(
            "Relay",
            "custom",
            &settings(config, None),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap_err();
        assert!(error.contains("no model provider configuration"));
    }

    #[test]
    fn custom_provider_uses_display_name_instead_of_openai_placeholder() {
        let config = r#"
model = "gpt-5"
model_provider = "custom"

[model_providers.custom]
name = "OpenAI"
base_url = "https://ark.cn-beijing.volces.com/api/v3"
wire_api = "responses"
"#;
        let plan = build_plan(
            "Volcengine Ark",
            "custom",
            &settings(config, None),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(provider_table_override(&plan, "custom").contains("name='Volcengine Ark'"));
    }

    #[test]
    fn openai_display_name_falls_back_to_ai_toolbox() {
        let config = r#"
model = "gpt-5"
model_provider = "custom"

[model_providers.custom]
name = "OpenAI"
base_url = "https://relay.example/v1"
wire_api = "responses"
"#;
        let plan = build_plan(
            "openai",
            "custom",
            &settings(config, None),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        assert!(provider_table_override(&plan, "custom").contains("name='AI Toolbox'"));
    }

    #[test]
    fn reasoning_summaries_flag_is_never_passed_on_the_command_line() {
        let card = KIMI_CONFIG.replace(
            "model_provider = \"custom\"\n",
            "model_provider = \"custom\"\nmodel_supports_reasoning_summaries = true\n",
        );
        let lives = [
            "",
            "model_supports_reasoning_summaries = true\n",
            "model_supports_reasoning_summaries = false\n",
        ];
        for config in [KIMI_CONFIG, card.as_str()] {
            for live in lives {
                let plan = build_plan(
                    "Kimi",
                    "custom",
                    &settings(config, Some("sk-kimi")),
                    CodexCatalogToolProfile::Full,
                    live,
                )
                .unwrap();
                assert!(
                    plan.overrides
                        .iter()
                        .all(|item| !item.starts_with("model_supports_reasoning_summaries")),
                    "config={config:?} live={live:?} overrides={:?}",
                    plan.overrides
                );
                assert!(plan.overrides.contains(&"model='kimi-k2'".to_string()));
            }
        }
    }

    #[test]
    fn leftover_headers_in_the_live_table_refuse_to_open() {
        let live = r#"model_provider = "custom"

[model_providers.custom]
name = "Other"
base_url = "https://other.example/v1"
http_headers = { "X-Api-Key" = "other-secret" }
"#;
        let error = build_plan(
            "Kimi",
            "custom",
            &settings(KIMI_CONFIG, Some("sk-kimi")),
            CodexCatalogToolProfile::Full,
            live,
        )
        .unwrap_err();
        assert!(error.contains("model_providers.custom.http_headers"), "error={error}");
        assert!(error.contains("应用"), "error={error}");
    }

    #[test]
    fn provider_table_is_filtered_to_codex_cli_whitelist() {
        let config = r#"
model = "kimi-k2"
model_provider = "custom"

[model_providers.custom]
name = "Kimi"
base_url = "https://api.moonshot.cn/v1"
wire_api = "responses"
model_catalog_url = "https://relay.example/catalog"
request_max_retries = 3
supports_standalone_web_search = true
http_headers = { "X-Test" = "one", "X-Other" = "two" }
env_http_headers = { "X-Env" = "ENV_VAR" }
query_params = { "api-version" = "2025-01-01", "extra" = "yes" }
retryOn429 = true

[model_providers.custom.capabilities]
remote_compaction = true
external_web_access = false
unknown_capability = "drop-me"

[model_providers.custom.auth]
command = "auth-helper"
args = ["--login"]
cwd = "/tmp"
refresh_interval_ms = 60000
timeout_ms = 5000
unknown_auth = "drop-me"

[model_providers.custom.aws]
profile = "prod"
region = "us-east-1"
unknown_aws = "drop-me"

[model_providers.custom.aws.auth_refresh]
command = "refresh-helper"
args = ["--refresh"]
timeout_ms = 1000
unknown_aws_refresh = "drop-me"

[model_providers.custom.aws.credential_export]
command = "aws-export-helper"
args = ["--export"]
timeout_ms = 2000
unknown_aws_export = "drop-me"

[model_providers.custom.gateway_oauth]
authorization_url = "https://auth.example/authorize"
client_id = "client"
credential_export = { command = "oauth-export", args = ["--x"], timeout_ms = 3000, unknown_oauth_export = "drop-me" }
credentials_store = "file"
delivery = { kind = "header", name = "X-Token", scheme = "Bearer", unknown_delivery = "drop-me" }
device_authorization_url = "https://auth.example/device"
redirect_port = 1455
resource = "https://api.example"
scopes = ["read", "write"]
token_url = "https://auth.example/token"
unknown_gateway_oauth = "drop-me"
"#;
        let plan = build_plan(
            "Kimi",
            "custom",
            &settings(config, None),
            CodexCatalogToolProfile::Full,
            "",
        )
        .unwrap();
        let table = provider_table_override(&plan, "custom");
        for expected in [
            "model_catalog_url='https://relay.example/catalog'",
            "request_max_retries=3",
            "supports_standalone_web_search=true",
            "X-Test='one'",
            "X-Other='two'",
            "X-Env='ENV_VAR'",
            "api-version='2025-01-01'",
            "extra='yes'",
            "remote_compaction=true",
            "external_web_access=false",
            "command='auth-helper'",
            "args=['--login']",
            "cwd='/tmp'",
            "refresh_interval_ms=60000",
            "timeout_ms=5000",
            "profile='prod'",
            "region='us-east-1'",
            "command='refresh-helper'",
            "args=['--refresh']",
            "command='aws-export-helper'",
            "authorization_url='https://auth.example/authorize'",
            "client_id='client'",
            "command='oauth-export'",
            "credentials_store='file'",
            "kind='header'",
            "name='X-Token'",
            "scheme='Bearer'",
            "device_authorization_url='https://auth.example/device'",
            "redirect_port=1455",
            "resource='https://api.example'",
            "scopes=['read','write']",
            "token_url='https://auth.example/token'",
        ] {
            assert!(table.contains(expected), "missing {expected}: {table}");
        }
        for dropped in [
            "retryOn429",
            "drop-me",
            "unknown_capability",
            "unknown_auth",
            "unknown_aws",
            "unknown_aws_refresh",
            "unknown_aws_export",
            "unknown_oauth_export",
            "unknown_delivery",
            "unknown_gateway_oauth",
        ] {
            assert!(!table.contains(dropped), "leaked {dropped}: {table}");
            assert!(
                plan.overrides.iter().all(|item| !item.contains(dropped)),
                "leaked {dropped} into overrides: {:?}",
                plan.overrides
            );
        }
    }

    #[test]
    fn live_provider_table_unknown_cli_keys_are_harmless_but_real_fields_refuse() {
        let live_with_unknown = r#"[model_providers.custom]
name = "Other"
base_url = "https://other.example/v1"
wire_api = "responses"
retryOn429 = true
unknown_live_field = "ignored"
"#;
        let plan = build_plan(
            "Kimi",
            "custom",
            &settings(KIMI_CONFIG, Some("sk-kimi")),
            CodexCatalogToolProfile::Full,
            live_with_unknown,
        )
        .unwrap();
        assert_eq!(
            provider_table_override(&plan, "custom")
                .matches("retryOn429")
                .count(),
            0
        );

        let live_with_real_fields = r#"[model_providers.custom]
name = "Other"
base_url = "https://other.example/v1"
wire_api = "responses"
retryOn429 = true
usage_url = "https://other.example/usage"
include_internal_metadata = true
http_headers = { "X-Api-Key" = "other-secret" }
"#;
        let error = build_plan(
            "Kimi",
            "custom",
            &settings(KIMI_CONFIG, Some("sk-kimi")),
            CodexCatalogToolProfile::Full,
            live_with_real_fields,
        )
        .unwrap_err();
        for key in [
            "model_providers.custom.usage_url",
            "model_providers.custom.include_internal_metadata",
            "model_providers.custom.http_headers",
        ] {
            assert!(error.contains(key), "missing {key}: {error}");
        }
        assert!(!error.contains("retryOn429"), "error={error}");
    }

    #[test]
    fn keyless_card_cannot_mask_a_leftover_bearer_but_managed_key_can() {
        let live = r#"[model_providers.custom]
name = "Paid"
base_url = "https://paid.example/v1"
experimental_bearer_token = "sk-paid"
request_max_retries = 5
stream_max_retries = 3
stream_idle_timeout_ms = 30000
websocket_connect_timeout_ms = 10000
"#;
        let error = build_plan(
            "Local",
            "custom",
            &settings(KIMI_CONFIG, None),
            CodexCatalogToolProfile::Full,
            live,
        )
        .unwrap_err();
        assert!(
            error.contains("model_providers.custom.experimental_bearer_token"),
            "error={error}"
        );

        let managed = build_plan(
            "Kimi",
            "custom",
            &settings(KIMI_CONFIG, Some("sk-new")),
            CodexCatalogToolProfile::Full,
            live,
        )
        .unwrap();
        let table = provider_table_override(&managed, "custom");
        assert!(table.contains("env_key='AI_TOOLBOX_CODEX_API_KEY'"));
        assert!(!table.contains("experimental_bearer_token"));
        assert!(managed
            .env
            .iter()
            .any(|(key, value)| key == AI_TOOLBOX_CODEX_API_KEY && value == "sk-new"));
        assert!(managed
            .overrides
            .iter()
            .all(|item| !item.contains("sk-new") && !item.contains("sk-paid")));
    }

    #[test]
    fn live_top_level_and_nested_leftovers_are_neutralized() {
        let live = r#"model = "other"
review_model = "other-review"
model_reasoning_effort = "xhigh"
plan_mode_reasoning_effort = "xhigh"
model_verbosity = "high"
model_context_window = 1000000

[agents]
default_subagent_model = "other-mini"
default_subagent_reasoning_effort = "xhigh"

[memories]
extract_model = "other-mem"
consolidation_model = "other-cons"
"#;
        let plan = build_plan(
            "Kimi",
            "custom",
            &settings(KIMI_CONFIG, Some("sk-kimi")),
            CodexCatalogToolProfile::Full,
            live,
        )
        .unwrap();
        let catalog: serde_json::Value =
            serde_json::from_str(plan.catalog_json.as_deref().unwrap()).unwrap();
        let entry = catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["slug"] == "kimi-k2")
            .unwrap();
        let effort = entry["default_reasoning_level"].as_str().unwrap();
        let verbosity = entry["default_verbosity"].as_str().unwrap();
        let context_window = entry["context_window"].as_u64().unwrap();

        assert!(plan
            .overrides
            .contains(&format!("model_reasoning_effort='{effort}'")));
        assert!(plan
            .overrides
            .contains(&format!("plan_mode_reasoning_effort='{effort}'")));
        assert!(plan
            .overrides
            .contains(&format!("agents.default_subagent_reasoning_effort='{effort}'")));
        assert!(plan
            .overrides
            .contains(&format!("model_verbosity='{verbosity}'")));
        assert!(plan
            .overrides
            .contains(&format!("model_context_window={context_window}")));
        assert!(plan
            .overrides
            .contains(&"review_model='kimi-k2'".to_string()));
        assert!(plan
            .overrides
            .contains(&"agents.default_subagent_model='kimi-k2'".to_string()));
        assert!(plan
            .overrides
            .contains(&"memories.extract_model='kimi-k2'".to_string()));
        assert!(plan
            .overrides
            .contains(&"memories.consolidation_model='kimi-k2'".to_string()));
    }

    #[test]
    fn native_safe_verbosity_leftover_falls_back_to_medium() {
        let config = r#"
model = "doubao-seed-2-1-pro"
model_provider = "custom"

[model_providers.custom]
name = "DouBao"
base_url = "https://ark.cn-beijing.volces.com/api/v3"
wire_api = "responses"
"#;
        let plan = build_plan(
            "DouBao",
            "custom",
            &settings(config, None),
            CodexCatalogToolProfile::NativeSafe,
            "model_verbosity = \"high\"\n",
        )
        .unwrap();
        assert!(plan
            .overrides
            .contains(&"model_verbosity='medium'".to_string()));
    }

    #[test]
    fn leftovers_without_equivalent_override_refuse_launch() {
        let config = r#"
model_provider = "custom"

[model_providers.custom]
name = "Kimi"
base_url = "https://api.moonshot.cn/v1"
wire_api = "responses"
"#;
        for (live, leftover_key) in [
            ("model_context_window = 1000000\n", "model_context_window"),
            (
                "model_auto_compact_token_limit = 500000\n",
                "model_auto_compact_token_limit",
            ),
        ] {
            let error = build_plan(
                "Kimi",
                "custom",
                &settings(config, None),
                CodexCatalogToolProfile::Full,
                live,
            )
            .unwrap_err();
            assert!(error.contains(leftover_key), "error={error}");
        }

        let live = "model_auto_compact_token_limit = 500000\n";
        let plan = build_plan(
            "Kimi",
            "custom",
            &settings(KIMI_CONFIG, Some("sk-kimi")),
            CodexCatalogToolProfile::Full,
            live,
        )
        .unwrap();
        let catalog: serde_json::Value =
            serde_json::from_str(plan.catalog_json.as_deref().unwrap()).unwrap();
        let context_window = catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["slug"] == "kimi-k2")
            .and_then(|entry| entry["context_window"].as_u64())
            .unwrap();
        let expected_limit = (u128::from(context_window) * 9 / 10) as u64;
        assert!(plan
            .overrides
            .contains(&format!("model_auto_compact_token_limit={expected_limit}")));
        assert!(!plan
            .overrides
            .iter()
            .any(|item| item == "model_auto_compact_token_limit=500000"));
    }

    #[test]
    fn auto_compact_limit_prefers_catalog_limit_then_context_window_fallback() {
        let entry_with_limit = serde_json::json!({
            "auto_compact_token_limit": 123456,
            "context_window": 1000000,
        });
        let neutral = Neutral {
            model: Some("m"),
            entry: Some(&entry_with_limit),
            catalog: true,
        };
        assert!(matches!(
            neutral.top("model_auto_compact_token_limit"),
            Leftover::Set(value) if value == "123456"
        ));

        let entry_without_limit = serde_json::json!({
            "auto_compact_token_limit": 0,
            "context_window": 1000000,
        });
        let neutral = Neutral {
            model: Some("m"),
            entry: Some(&entry_without_limit),
            catalog: true,
        };
        assert!(matches!(
            neutral.top("model_auto_compact_token_limit"),
            Leftover::Set(value) if value == "900000"
        ));

        let neutral_without_entry = Neutral {
            model: Some("m"),
            entry: None,
            catalog: false,
        };
        assert!(matches!(
            neutral_without_entry.top("model_auto_compact_token_limit"),
            Leftover::Uncovered
        ));
    }

    #[test]
    fn leftover_catalog_pointer_is_replaced_by_the_cards_own_model() {
        let live = "model_catalog_json = \"/old/catalog.json\"\n";
        let plan = build_plan(
            "Kimi",
            "custom",
            &settings(KIMI_CONFIG, Some("sk-kimi")),
            CodexCatalogToolProfile::Full,
            live,
        )
        .unwrap();
        let catalog: serde_json::Value =
            serde_json::from_str(plan.catalog_json.as_deref().unwrap()).unwrap();
        let slugs: Vec<&str> = catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["slug"].as_str())
            .collect();
        assert_eq!(slugs, vec!["kimi-k2"]);
        assert!(plan.overrides.contains(&format!(
            "model_catalog_json='{TEST_CATALOG_PATH}'"
        )));
        assert!(plan
            .overrides
            .iter()
            .all(|item| !item.contains("/old/catalog.json")));
    }

    #[test]
    fn invalid_live_config_is_rejected() {
        let error = build_plan(
            "Kimi",
            "custom",
            &settings(KIMI_CONFIG, Some("sk-kimi")),
            CodexCatalogToolProfile::Full,
            "not = [valid",
        )
        .unwrap_err();
        assert!(error.contains("config.toml"), "error={error}");
    }

    #[test]
    fn windows_batch_rejects_unsafe_override_characters() {
        for offending in [
            "model_providers.custom={name=\"a\"}",
            "model='100%'",
            "model='a^b'",
            "model_providers.custom={http_headers={Authorization=\"Bearer secret-token\"}}",
        ] {
            let overrides = vec![offending.to_string()];
            let error = build_launch_invocation(&overrides, false, true).unwrap_err();
            assert!(error.contains("Windows 终端"), "error={error}");
            // Only the config key is echoed, never the value (which may hold a token).
            assert!(!error.contains("secret-token"), "error={error}");
            // POSIX / Git Bash mode can pass these safely.
            assert!(build_launch_invocation(&overrides, false, false).is_ok());
        }
    }

    #[test]
    fn windows_batch_limits_override_count() {
        let too_many: Vec<String> = (0..=CODEX_OVERRIDE_BATCH_VAR_LIMIT)
            .map(|index| format!("k{index}=1"))
            .collect();
        assert!(build_launch_invocation(&too_many, false, true).is_err());

        let at_limit: Vec<String> = (0..CODEX_OVERRIDE_BATCH_VAR_LIMIT)
            .map(|index| format!("k{index}=1"))
            .collect();
        assert!(build_launch_invocation(&at_limit, false, true).is_ok());
    }

    #[test]
    fn windows_batch_uses_placeholder_variables_for_overrides() {
        let overrides = vec![
            "model_provider='custom'".to_string(),
            "model_providers.custom={base_url='https://relay.example/v1?a=1&b=2'}".to_string(),
        ];
        let invocation = build_launch_invocation(&overrides, true, true).unwrap();
        assert_eq!(
            invocation.batch_vars,
            vec![
                ("AI_TOOLBOX_CODEX_C0".to_string(), overrides[0].clone()),
                ("AI_TOOLBOX_CODEX_C1".to_string(), overrides[1].clone()),
            ]
        );
        assert_eq!(
            invocation.windows_args,
            Some(vec![
                "-c".to_string(),
                "\"%AI_TOOLBOX_CODEX_C0%\"".to_string(),
                "-c".to_string(),
                "\"%AI_TOOLBOX_CODEX_C1%\"".to_string(),
                "--dangerously-bypass-approvals-and-sandbox".to_string(),
            ])
        );
        assert_eq!(
            invocation.args,
            vec![
                "-c".to_string(),
                overrides[0].clone(),
                "-c".to_string(),
                overrides[1].clone(),
                "--dangerously-bypass-approvals-and-sandbox".to_string(),
            ]
        );

        let posix = build_launch_invocation(&overrides, false, false).unwrap();
        assert!(posix.windows_args.is_none());
        assert!(posix.batch_vars.is_empty());
        assert_eq!(
            posix.args,
            vec![
                "-c".to_string(),
                overrides[0].clone(),
                "-c".to_string(),
                overrides[1].clone(),
            ]
        );
    }

    #[test]
    fn provider_managed_top_and_nested_keys_are_forwarded_and_unmanaged_skipped() {
        let config = r#"
model = "kimi-k2"
model_provider = "custom"
review_model = "kimi-k2-review"
model_reasoning_effort = "high"
plan_mode_reasoning_effort = "medium"
web_search = true
model_context_window = 256000
model_auto_compact_token_limit = 200000
model_verbosity = "low"
approval_policy = "on-request"
sandbox_mode = "workspace-write"
notify = ["/bin/notify", "done"]
sandbox_workspace_write = { network_access = true }
custom_unknown_key = "ignored"

[features]
untrusted_as_tool_output = false
api_key_model_discovery = true
shell_snapshot = true
unknown_flag = true

[agents]
default_subagent_model = "kimi-k2"
default_subagent_reasoning_effort = "high"
max_depth = 3

[memories]
extract_model = "kimi-k2"
consolidation_model = "kimi-k2-mem"
unmanaged_key = true

[model_providers.custom]
name = "Kimi"
base_url = "https://api.moonshot.cn/v1"
wire_api = "responses"
"#;
        let live = r#"model_reasoning_effort = "xhigh"
model_auto_compact_token_limit = 500000

[agents]
default_subagent_model = "other-mini"
"#;
        let plan = build_plan(
            "Kimi",
            "custom",
            &settings(config, None),
            CodexCatalogToolProfile::Full,
            live,
        )
        .unwrap();
        for expected in [
            "review_model='kimi-k2-review'",
            "model_reasoning_effort='high'",
            "plan_mode_reasoning_effort='medium'",
            "web_search=true",
            "model_context_window=256000",
            "model_auto_compact_token_limit=200000",
            "model_verbosity='low'",
            "approval_policy='on-request'",
            "sandbox_mode='workspace-write'",
            "features.untrusted_as_tool_output=false",
            "features.api_key_model_discovery=true",
            "agents.default_subagent_model='kimi-k2'",
            "agents.default_subagent_reasoning_effort='high'",
            "memories.extract_model='kimi-k2'",
            "memories.consolidation_model='kimi-k2-mem'",
        ] {
            assert!(
                plan.overrides.contains(&expected.to_string()),
                "missing {expected}: {:?}",
                plan.overrides
            );
        }
        for skipped_prefix in [
            "notify=",
            "sandbox_workspace_write=",
            "custom_unknown_key=",
            "features.shell_snapshot=",
            "features.unknown_flag=",
            "agents.max_depth=",
            "memories.unmanaged_key=",
        ] {
            assert!(
                plan.overrides
                    .iter()
                    .all(|item| !item.starts_with(skipped_prefix)),
                "unmanaged key leaked {skipped_prefix}: {:?}",
                plan.overrides
            );
        }
        // Provider-declared managed keys are not duplicated by neutralization.
        for prefix in [
            "model_reasoning_effort=",
            "model_auto_compact_token_limit=",
            "agents.default_subagent_model=",
        ] {
            assert_eq!(
                plan.overrides
                    .iter()
                    .filter(|item| item.starts_with(prefix))
                    .count(),
                1,
                "duplicate neutralization for {prefix}: {:?}",
                plan.overrides
            );
        }
        // Live leftover effort is not neutralized because the card sets its own.
        assert!(!plan
            .overrides
            .contains(&"model_reasoning_effort='medium'".to_string()));
    }

    #[test]
    fn provider_id_is_sanitized_for_file_names() {
        assert_eq!(sanitize_provider_id_for_filename("a/b:c d"), "a_b_c_d");
    }
}
