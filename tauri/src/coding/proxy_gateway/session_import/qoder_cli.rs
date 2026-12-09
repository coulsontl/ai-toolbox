//! Qoder CLI and Qoder CN Agent transcripts.
//!
//! Both editions write Claude-Code-shaped JSONL under `~/.qoder/projects` and
//! `~/.qoder-cn/projects`; the CN edition is a separate tool key so the two
//! accounts never merge. Each assistant item is one model call, keyed by the
//! provider's `usage.request_id` — that id is stable across the parent file and
//! its `subagents/` children, so a shared request is counted once.
//!
//! **The four token buckets are zero on local-only routing.** Qoder's own agent
//! does not write token counts to disk; every observed row carries
//! `input_tokens: 0, output_tokens: 0, cache_read_input_tokens: 0,
//! cache_creation_input_tokens: 0` and only a non-zero `credits` value. Those
//! calls are still recorded (the request happened), but the token counters stay
//! zero rather than being invented. `cache_creation` may appear either as a flat
//! `cache_creation_input_tokens` field or as the nested
//! `cache_creation.{ephemeral_5m,ephemeral_1h}_input_tokens` pair; the flat
//! field wins when present, matching the reference collector. The transcript's
//! `input_tokens` includes both cache buckets, so the fresh input stored here
//! is `input - cache_read - cache_creation`.

use super::parsers::{
    is_zstd_path, native_record, number, read_jsonl_lenient_from_reader, session_duration_ms,
    string, timestamp, timestamp_millis, ParsedSession,
};
use super::qoder_context::{ide_tool_for, QoderAppContext};
use super::{GatewayUsageTool, SessionUsageGranularity, SessionUsageRecord, TokenUsage};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

const MODEL_SELECTOR_PREFIX: &str = "modelSelector.item.";

/// Routing tiers that describe a Qoder selection mode rather than a concrete
/// underlying model; keep these verbatim if they ever appear as a model key.
fn is_qoder_strategy_key(key: &str) -> bool {
    matches!(
        key,
        "auto"
            | "fast"
            | "lite"
            | "efficient"
            | "performance"
            | "ultimate"
            | "experts-auto"
            | "experts-ultimate"
            | "quest-auto"
            | "quest-ultimate"
    )
}

/// Reads Qoder's cached `<config_dir>/.auth/dynamic-texts.json` to map opaque
/// internal keys (`qfmodel`, `dfmodel`, `kmodel_latest`, ...) to Qoder's own
/// model display names (`Qwen3.8-Flash`, `DeepSeek-Flash`, `Kimi-K3`, ...).
///
/// Older catalogs keep the labels under a top-level `texts` object; current
/// catalogs (schemaVersion 3) group them by locale under
/// `locales.<locale>`. The model labels themselves are locale-independent, so
/// `en` is preferred and any other locale is used only as a fallback. When the
/// file is absent or carries no usable entry the caller keeps the raw internal
/// key instead of inventing a name from a built-in table.
pub(super) fn load_dynamic_model_labels(config_dir: &Path) -> HashMap<String, String> {
    let path = config_dir.join(".auth").join("dynamic-texts.json");
    match std::fs::read_to_string(path) {
        Ok(text) => parse_dynamic_model_labels_str(&text),
        Err(_) => HashMap::new(),
    }
}

/// Parse the catalog text a reader stream supplied.
pub(super) fn parse_dynamic_model_labels_str(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return map;
    };
    let texts = value
        .get("texts")
        .and_then(Value::as_object)
        .or_else(|| {
            let locales = value.get("locales").and_then(Value::as_object)?;
            locales
                .get("en")
                .and_then(Value::as_object)
                .or_else(|| locales.values().find_map(Value::as_object))
        });
    let Some(texts) = texts else {
        return map;
    };
    for (full_key, label) in texts {
        let Some(model_key) = full_key.strip_prefix(MODEL_SELECTOR_PREFIX) else {
            continue;
        };
        if model_key.is_empty()
            || model_key.contains('.')
            || is_qoder_strategy_key(&model_key.to_ascii_lowercase())
        {
            continue;
        }
        if let Some(label) = label.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            map.insert(model_key.to_ascii_lowercase(), label.to_string());
        }
    }
    map
}

fn config_dir_for_transcript(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "projects"))
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

pub(super) fn resolve_model_name(
    raw: &str,
    dynamic_labels: Option<&HashMap<String, String>>,
) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "unknown".to_string();
    }
    let lowered = trimmed.to_ascii_lowercase();
    if is_qoder_strategy_key(&lowered) {
        return trimmed.to_string();
    }
    if let Some(label) = dynamic_labels.and_then(|map| map.get(&lowered)) {
        return label.clone();
    }
    trimmed.to_string()
}

fn cache_creation(usage: &Value) -> u64 {
    if let Some(value) = usage.get("cache_creation_input_tokens") {
        return value.as_u64().unwrap_or(0);
    }
    usage
        .get("cache_creation")
        .filter(|value| value.is_object())
        .map(|value| {
            number(value, &["ephemeral_5m_input_tokens"])
                + number(value, &["ephemeral_1h_input_tokens"])
        })
        .unwrap_or(0)
}

/// The provider's own Credit charge for one reply. Qoder's built-in routing
/// writes zero token buckets, so this is the only usage measure it records.
fn credits_of(message: &Value) -> Option<f64> {
    let usage = message.get("usage").filter(|value| value.is_object())?;
    ["credits", "original_credits"]
        .iter()
        .find_map(|key| usage.get(*key).and_then(Value::as_f64))
        .filter(|value| value.is_finite() && *value > 0.0)
}

/// Normalizes Qoder token buckets into the gateway's fresh-input + cache
/// representation.
///
/// Qoder transcripts store `input_tokens` as the total prompt count (already
/// including `cache_read` and `cache_creation`), so fresh input is
/// `input - cache_read - cache_creation`. When a log source emits Anthropic's
/// split convention (`input_tokens < cache_read + cache_creation`), keep the
/// fresh input and cache counts intact instead of clamping cache buckets down.
pub(super) fn normalize_token_usage(
    input: u64,
    output: u64,
    cache_read: u64,
    cache_creation: u64,
) -> TokenUsage {
    let total_cache = cache_read.saturating_add(cache_creation);
    let (fresh_input, norm_read, norm_creation) = if input >= total_cache {
        (input.saturating_sub(total_cache), cache_read, cache_creation)
    } else {
        (input, cache_read, cache_creation)
    };
    TokenUsage {
        input_tokens: Some(fresh_input),
        output_tokens: Some(output),
        cache_read_tokens: Some(norm_read),
        cache_creation_tokens: Some(norm_creation),
        ..Default::default()
    }
}

fn usage_of(message: &Value) -> Option<TokenUsage> {
    let usage = message.get("usage").filter(|value| value.is_object())?;
    let input = number(usage, &["input_tokens"]);
    let cache_read = number(usage, &["cache_read_input_tokens"]).min(input);
    let cache_creation = cache_creation(usage).min(input.saturating_sub(cache_read));
    Some(TokenUsage {
        // The transcript's `input_tokens` is the provider's prompt count and
        // already contains both cache buckets (the reference collector derives
        // `in = raw_in - cr - cw` for exactly this reason, and the gateway
        // parser's Claude path does the same). Storing the raw value would
        // count cached tokens a second time in fresh input.
        input_tokens: Some(
            input
                .saturating_sub(cache_read)
                .saturating_sub(cache_creation),
        ),
        output_tokens: Some(number(usage, &["output_tokens"])),
        cache_read_tokens: Some(cache_read),
        cache_creation_tokens: Some(cache_creation),
        ..Default::default()
    })
}

/// Product identifier carried on `user` rows under `businessIdentity.product`.
///
/// `entrypoint` is `"cli"` for both Qoder App and Qoder CLI and must never be
/// used to distinguish them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QoderProduct {
    App,
    Cli,
}

fn business_identity_product(value: &Value) -> Option<QoderProduct> {
    let raw = string(value, &["/businessIdentity/product"])?;
    match raw.to_ascii_lowercase().as_str() {
        "app" => Some(QoderProduct::App),
        "cli" => Some(QoderProduct::Cli),
        _ => None,
    }
}

pub(super) fn parse(
    tool: GatewayUsageTool,
    path: &Path,
    fallback: i64,
) -> Result<ParsedSession, String> {
    let dynamic_labels = config_dir_for_transcript(path)
        .map(|dir| load_dynamic_model_labels(&dir))
        .unwrap_or_default();
    let file = File::open(path).map_err(|error| error.to_string())?;
    parse_from_reader_with_context(
        tool,
        path,
        Box::new(BufReader::new(file)),
        &dynamic_labels,
        None,
        fallback,
    )
}

/// Parse one transcript from a stream a `SourceReaderSession` supplied.
#[allow(dead_code)]
pub(super) fn parse_from_reader(
    tool: GatewayUsageTool,
    path: &Path,
    reader: Box<dyn BufRead>,
    dynamic_labels: &HashMap<String, String>,
    fallback: i64,
) -> Result<ParsedSession, String> {
    parse_from_reader_with_context(tool, path, reader, dynamic_labels, None, fallback)
}

/// Parse one transcript stream with preloaded Desktop metadata context.
///
/// The parser itself never touches the host filesystem, preserving plugin
/// source-reader sandboxing while still attributing App turns, legacy
/// `businessIdentity`-less transcripts, and missing session `cwd`/`model`.
pub(super) fn parse_from_reader_with_context(
    tool: GatewayUsageTool,
    path: &Path,
    reader: Box<dyn BufRead>,
    dynamic_labels: &HashMap<String, String>,
    app_context: Option<&QoderAppContext>,
    fallback: i64,
) -> Result<ParsedSession, String> {
    let mut session_fallback = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut configured_model: Option<String> = None;
    let mut items = Vec::new();
    // The user turn that sent the current reply; Qoder's usage rows carry no
    // timing of their own, so this pair brackets the call end to end.
    let mut trigger_ms: Option<i64> = None;
    // Compaction rewrites the transcript in place, so a broken row in the middle
    // must not fail the whole read.
    let pending = read_jsonl_lenient_from_reader(reader, is_zstd_path(path), |line, value| {
        match value.get("type").and_then(Value::as_str) {
            // Keep `runtime-config` in chronological order so mid-session model
            // switches only affect subsequent rows that omit `message.model`.
            Some("runtime-config") => {
                items.push((line, value));
            }
            Some("user") | Some("assistant") => {
                if let Some(id) = value.get("sessionId").and_then(Value::as_str) {
                    session_fallback = id.to_string();
                }
                items.push((line, value));
            }
            _ => {}
        }
    })?;

    // If every explicit `businessIdentity.product` seen in this file agrees,
    // use it as the fallback for any leading assistant row that precedes the
    // first attributed user row (e.g. after in-place compaction).
    let mut saw_app = false;
    let mut saw_cli = false;
    for (_, item) in &items {
        if item.get("type").and_then(Value::as_str) == Some("user") {
            match business_identity_product(item) {
                Some(QoderProduct::App) => saw_app = true,
                Some(QoderProduct::Cli) => saw_cli = true,
                None => {}
            }
        }
    }
    let file_fallback_product = match (saw_app, saw_cli) {
        (true, false) => Some(QoderProduct::App),
        (false, true) => Some(QoderProduct::Cli),
        _ => None,
    };

    let mut records = BTreeMap::<String, SessionUsageRecord>::new();
    let mut session_project: Option<String> = None;
    let mut turn_product: Option<QoderProduct> = None;
    for (line, item) in items {
        if item.get("type").and_then(Value::as_str) == Some("runtime-config") {
            if let Some(model) = item.get("model").and_then(Value::as_str) {
                configured_model = Some(model.to_string());
            }
            continue;
        }
        if item.get("type").and_then(Value::as_str) == Some("user") {
            if let Some(at) = timestamp_millis(&item) {
                trigger_ms = Some(at);
            }
            // Tool-result `user` rows often omit `businessIdentity`; only
            // overwrite `turn_product` when the row explicitly declares one.
            if let Some(product) = business_identity_product(&item) {
                turn_product = Some(product);
            }
            if session_project.is_none() {
                if let Some(project) = string(&item, &["/cwd", "/working_directory"]) {
                    session_project = Some(project);
                }
            }
            continue;
        }
        if item.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(message) = item.get("message").filter(|value| value.is_object()) else {
            continue;
        };
        // The credit-limit notice is not a model reply and carries no usage.
        if message.get("model").and_then(Value::as_str) == Some("<synthetic>") {
            continue;
        }
        let Some(usage) = usage_of(message) else {
            continue;
        };
        let session = string(&item, &["/sessionId"]).unwrap_or_else(|| session_fallback.clone());
        let provider_request_id = string(&item, &["/message/usage/request_id"]);
        // Guard against native↔native double counting if an older session
        // appears in both legacy `local.db` and `.qoder/projects`.
        if let (Some(ctx), Some(raw_req_id)) = (app_context, provider_request_id.as_deref()) {
            if ctx.has_legacy_request(raw_req_id) {
                continue;
            }
        }
        // `request_id` is the provider response id, shared by the parent
        // transcript and its subagent children; the message id is only unique
        // inside one file. The line number keeps a transcript without provider
        // ids importable, at the cost of a new identity when it is rewritten.
        let identity = provider_request_id
            .or_else(|| string(&item, &["/message/id"]))
            .map(|id| format!("request:{id}"))
            .unwrap_or_else(|| format!("line:{line}"));
        let raw_model = string(&item, &["/message/model"])
            .or_else(|| configured_model.clone())
            .or_else(|| {
                app_context
                    .and_then(|ctx| ctx.session_model(&session))
                    .map(str::to_string)
            });
        let model = raw_model
            .as_deref()
            .map(|value| resolve_model_name(value, Some(dynamic_labels)))
            .unwrap_or_else(|| "unknown".to_string());

        // Resolve target tool per turn:
        // 1. Explicit `businessIdentity.product` on the owning `user` turn;
        // 2. Consistent file-level product (compacted leading assistant rows);
        // 3. Historical fallback: session in `main.sqlite` or legacy `local.db`
        //    belongs to Desktop App (`qoder_ide` / `qoder_ide_cn`), else CLI.
        let effective_product = turn_product.or(file_fallback_product);
        let target_tool = match effective_product {
            Some(QoderProduct::App) => ide_tool_for(tool),
            Some(QoderProduct::Cli) => tool,
            None => {
                if app_context.is_some_and(|ctx| ctx.is_app_session(&session)) {
                    ide_tool_for(tool)
                } else {
                    tool
                }
            }
        };

        // Keep `request_id` anchored on the shared transcript tool spelling
        // (`SESSION:qodercli:...`) so historical rows reclassify in place via
        // `ON CONFLICT(request_id) DO UPDATE SET app_type = excluded.app_type`
        // instead of inserting duplicate rows under a new prefix.
        let mut record = native_record(
            tool,
            &session,
            &identity,
            Some(model),
            usage,
            timestamp(&item).unwrap_or(fallback),
        );
        record.cli_key = target_tool;
        // Every snapshot of one reply is bracketed by the same user (or tool
        // result) turn, so the trigger stays until the next turn replaces it.
        record.duration_ms = match (trigger_ms, timestamp_millis(&item)) {
            (Some(start), Some(end)) => session_duration_ms(start, end),
            _ => None,
        };
        record.metadata.granularity = SessionUsageGranularity::Request;
        record.metadata.call_count = Some(1);
        record.credits = credits_of(message);
        // Every user/assistant row repeats the working directory; keep the
        // first one seen so a row that omits it still lands in its project.
        // Fall back to `main.sqlite.chat_sessions.cwd` when the transcript
        // omits working directory metadata.
        if let Some(project) = string(&item, &["/cwd", "/working_directory"]) {
            session_project = Some(project.clone());
            record.project_path = Some(project);
        } else if let Some(project) = session_project.clone() {
            record.project_path = Some(project);
        } else if let Some(project) = app_context.and_then(|ctx| ctx.session_cwd(&session)) {
            record.project_path = Some(project.to_string());
        }
        // A streamed reply may be written over several rows. Keep the larger
        // counters; the project and identity do not change between them. With
        // every bucket zero this keeps the first row seen.
        let seen = records
            .get(&record.request_id)
            .map(|existing| existing.usage.total_tokens().unwrap_or(0));
        if seen.is_some_and(|seen| seen >= record.usage.total_tokens().unwrap_or(0)) {
            continue;
        }
        records.insert(record.request_id.clone(), record);
    }
    Ok(ParsedSession {
        records: records.into_values().collect(),
        pending,
        ..Default::default()
    })
}
