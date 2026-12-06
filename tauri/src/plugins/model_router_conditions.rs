//! Conditional channel matching for the built-in model router.
//!
//! A route target may carry a `when` tree. Before any sticky promotion or
//! priority / load-balancer ordering happens, the gateway evaluates the tree
//! against the inbound request (source protocol, forwarded path, headers and
//! body) and drops every target whose conditions do not match. Shapes and
//! operator names follow AxonHub's model-association conditions, so condition
//! trees exported from that project translate one-to-one.
//!
//! Stored conditions are always normalized on write; the runtime evaluator
//! can therefore assume canonical field and operator spellings.

use std::cell::OnceCell;

use chrono::Timelike;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::coding::proxy_gateway::transformer::AiProtocol;

use super::model_router::PluginModelRouteRecord;

/// Maximum nesting depth of a condition tree (the root node counts as 1).
const MAX_CONDITION_DEPTH: u32 = 4;
const REQUEST_HEADER_PREFIX: &str = "request_header.";

const FIELD_PROMPT_TOKENS: &str = "prompt_tokens";
const FIELD_STREAM: &str = "stream";
const FIELD_HAS_IMAGE: &str = "has_image";
const FIELD_HAS_VIDEO: &str = "has_video";
const FIELD_HAS_DOCUMENT: &str = "has_document";
const FIELD_HAS_AUDIO: &str = "has_audio";
const FIELD_REQUEST_FORMAT: &str = "request_format";
const FIELD_REASONING_EFFORT: &str = "reasoning_effort";
const FIELD_DAILY_TIME: &str = "daily_time";

const REQUEST_FORMAT_OPENAI_CHAT: &str = "openai/chat_completions";
const REQUEST_FORMAT_OPENAI_RESPONSES: &str = "openai/responses";
const REQUEST_FORMAT_OPENAI_RESPONSES_COMPACT: &str = "openai/responses_compact";
const REQUEST_FORMAT_ANTHROPIC: &str = "anthropic/messages";
const REQUEST_FORMAT_GEMINI: &str = "gemini/contents";

const MEDIA_BLOCK_TOKENS: i64 = 128;
const DOCUMENT_TOKEN_CAP: i64 = 512;

fn default_condition_type() -> String {
    "condition".to_string()
}

// ---- persisted shape --------------------------------------------------------

/// Per-target condition switch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouteTargetWhen {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<ModelRouteCondition>,
}

/// One node of a condition tree: a leaf (`type = "condition"`) or a boolean
/// group (`type = "group"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouteCondition {
    #[serde(rename = "type", default = "default_condition_type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logic: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<ModelRouteCondition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

// ---- validation / normalization --------------------------------------------

/// Validate and normalize a target's `when` tree.
///
/// * `None` and disabled trees without any leaf condition collapse to `None`.
/// * A disabled tree that still contains leaves is kept as a draft (the
///   runtime always skips disabled trees).
/// * An enabled tree requires at least one leaf, a valid field / operator /
///   value on every leaf, and at most [`MAX_CONDITION_DEPTH`] levels.
/// * Nested groups require at least one child, so `OR [empty group, leaf]` can
///   never degrade into an always-matching branch.
pub fn normalize_target_when(
    when: Option<ModelRouteTargetWhen>,
) -> Result<Option<ModelRouteTargetWhen>, String> {
    let Some(when) = when else {
        return Ok(None);
    };
    let Some(condition) = when.condition.as_ref() else {
        if when.enabled {
            return Err(
                "Model route target condition is required when the condition is enabled"
                    .to_string(),
            );
        }
        return Ok(None);
    };
    let condition = normalize_condition(condition, 1)?;
    let leaf_count = count_leaf_conditions(&condition);
    if when.enabled {
        if leaf_count == 0 {
            return Err(
                "Model route target condition must contain at least one condition".to_string(),
            );
        }
        Ok(Some(ModelRouteTargetWhen {
            enabled: true,
            condition: Some(condition),
        }))
    } else {
        if leaf_count == 0 {
            return Ok(None);
        }
        Ok(Some(ModelRouteTargetWhen {
            enabled: false,
            condition: Some(condition),
        }))
    }
}

fn count_leaf_conditions(condition: &ModelRouteCondition) -> usize {
    if condition.kind.trim().eq_ignore_ascii_case("group") {
        condition.conditions.iter().map(count_leaf_conditions).sum()
    } else {
        1
    }
}

fn normalize_condition(
    condition: &ModelRouteCondition,
    depth: u32,
) -> Result<ModelRouteCondition, String> {
    if depth > MAX_CONDITION_DEPTH {
        return Err(format!(
            "Model route condition nesting exceeds the maximum depth of {MAX_CONDITION_DEPTH}"
        ));
    }
    let kind = condition.kind.trim().to_ascii_lowercase();
    let kind = if kind.is_empty() {
        "condition".to_string()
    } else {
        kind
    };
    match kind.as_str() {
        "condition" => normalize_leaf_condition(condition),
        "group" => normalize_group_condition(condition, depth),
        other => Err(format!(
            "Invalid model route condition type '{other}'; expected condition or group"
        )),
    }
}

fn normalize_group_condition(
    condition: &ModelRouteCondition,
    depth: u32,
) -> Result<ModelRouteCondition, String> {
    let has_leaf_fields = condition
        .field
        .as_deref()
        .is_some_and(|field| !field.trim().is_empty())
        || condition
            .operator
            .as_deref()
            .is_some_and(|operator| !operator.trim().is_empty())
        || condition.value.is_some();
    if has_leaf_fields {
        return Err(
            "Model route condition group cannot define field, operator or value".to_string(),
        );
    }
    let logic = condition
        .logic
        .as_deref()
        .map(str::trim)
        .filter(|logic| !logic.is_empty())
        .unwrap_or("and")
        .to_ascii_lowercase();
    if logic != "and" && logic != "or" {
        return Err(format!(
            "Invalid model route condition group logic '{logic}'; expected and or or"
        ));
    }
    // An empty nested group would make `OR [empty, leaf]` (and `AND [empty]`)
    // match every request; only the root group may be empty as a draft.
    if depth > 1 && condition.conditions.is_empty() {
        return Err(
            "Model route nested condition group must contain at least one condition".to_string(),
        );
    }
    let mut conditions = Vec::with_capacity(condition.conditions.len());
    for child in &condition.conditions {
        conditions.push(normalize_condition(child, depth + 1)?);
    }
    Ok(ModelRouteCondition {
        kind: "group".to_string(),
        logic: Some(logic),
        conditions,
        field: None,
        operator: None,
        value: None,
    })
}

fn normalize_leaf_condition(
    condition: &ModelRouteCondition,
) -> Result<ModelRouteCondition, String> {
    if !condition.conditions.is_empty() {
        return Err("Model route condition node cannot contain child conditions".to_string());
    }
    if condition
        .logic
        .as_deref()
        .is_some_and(|logic| !logic.trim().is_empty())
    {
        return Err("Model route condition node cannot define group logic".to_string());
    }
    let raw_field = condition
        .field
        .as_deref()
        .map(str::trim)
        .filter(|field| !field.is_empty())
        .ok_or_else(|| "Model route condition field is required".to_string())?;
    let field_lower = raw_field.to_ascii_lowercase();
    if field_lower.starts_with(REQUEST_HEADER_PREFIX) {
        let header_name = raw_field[REQUEST_HEADER_PREFIX.len()..].trim();
        validate_header_name(header_name)?;
        return normalize_request_header_condition(condition, header_name);
    }

    let operator = normalize_operator_name(condition.operator.as_deref());
    match field_lower.as_str() {
        FIELD_PROMPT_TOKENS => {
            ensure_operator(
                condition,
                &operator,
                &["lt", "lte", "gt", "gte", "eq", "ne"],
                FIELD_PROMPT_TOKENS,
            )?;
            let value = condition
                .value
                .as_ref()
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    "Model route condition prompt_tokens value must be a non-negative integer"
                        .to_string()
                })?;
            Ok(condition_leaf(
                FIELD_PROMPT_TOKENS,
                operator,
                Value::from(value),
            ))
        }
        FIELD_STREAM
        | FIELD_HAS_IMAGE
        | FIELD_HAS_VIDEO
        | FIELD_HAS_DOCUMENT
        | FIELD_HAS_AUDIO => {
            ensure_operator(condition, &operator, &["eq", "ne"], field_lower.as_str())?;
            let value = condition
                .value
                .as_ref()
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    format!("Model route condition {field_lower} value must be a boolean")
                })?;
            Ok(condition_leaf(&field_lower, operator, Value::Bool(value)))
        }
        FIELD_REQUEST_FORMAT => {
            ensure_operator(condition, &operator, &["eq", "ne"], FIELD_REQUEST_FORMAT)?;
            let raw = condition
                .value
                .as_ref()
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    "Model route condition request_format value must be a string".to_string()
                })?;
            let canonical = normalize_request_format_value(raw)?;
            Ok(condition_leaf(
                FIELD_REQUEST_FORMAT,
                operator,
                Value::String(canonical),
            ))
        }
        FIELD_REASONING_EFFORT => {
            ensure_operator(condition, &operator, &["eq", "ne"], FIELD_REASONING_EFFORT)?;
            let raw = condition
                .value
                .as_ref()
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    "Model route condition reasoning_effort value must be a non-empty string"
                        .to_string()
                })?;
            Ok(condition_leaf(
                FIELD_REASONING_EFFORT,
                operator,
                Value::String(raw.to_ascii_lowercase()),
            ))
        }
        FIELD_DAILY_TIME => {
            if operator != "within" && operator != "not_within" {
                return Err(format!(
                    "Unsupported operator '{}' for daily_time; expected within or not_within",
                    condition.operator.as_deref().unwrap_or_default()
                ));
            }
            let raw = condition
                .value
                .as_ref()
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    "Model route condition daily_time value must be a string".to_string()
                })?;
            let canonical = normalize_daily_time_range(raw)?;
            Ok(condition_leaf(
                FIELD_DAILY_TIME,
                operator,
                Value::String(canonical),
            ))
        }
        other => Err(format!(
            "Invalid model route condition field '{other}'; expected prompt_tokens, stream, has_image, has_video, has_document, has_audio, request_format, reasoning_effort, daily_time or request_header.<Name>"
        )),
    }
}

fn normalize_request_header_condition(
    condition: &ModelRouteCondition,
    header_name: &str,
) -> Result<ModelRouteCondition, String> {
    let operator = normalize_operator_name(condition.operator.as_deref());
    ensure_operator(
        condition,
        &operator,
        &[
            "eq",
            "ne",
            "contains",
            "not_contains",
            "start_with",
            "end_with",
        ],
        "request_header",
    )?;
    let value = condition
        .value
        .as_ref()
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            "Model route condition request_header value must be a non-empty string".to_string()
        })?;
    Ok(condition_leaf(
        &format!("{REQUEST_HEADER_PREFIX}{header_name}"),
        operator,
        Value::String(value.to_string()),
    ))
}

fn validate_header_name(header_name: &str) -> Result<(), String> {
    if header_name.is_empty() {
        return Err("Model route condition request_header name is required".to_string());
    }
    if header_name
        .chars()
        .any(|character| character.is_whitespace() || character == ':' || character.is_control())
    {
        return Err(
            "Model route condition request_header name cannot contain whitespace, ':' or control characters"
                .to_string(),
        );
    }
    Ok(())
}

fn ensure_operator(
    condition: &ModelRouteCondition,
    operator: &str,
    allowed: &[&str],
    field: &str,
) -> Result<(), String> {
    if allowed.contains(&operator) {
        Ok(())
    } else {
        Err(format!(
            "Unsupported operator '{}' for {field}; expected {}",
            condition.operator.as_deref().unwrap_or_default(),
            allowed.join(", ")
        ))
    }
}

fn condition_leaf(field: &str, operator: String, value: Value) -> ModelRouteCondition {
    ModelRouteCondition {
        kind: "condition".to_string(),
        logic: None,
        conditions: Vec::new(),
        field: Some(field.to_string()),
        operator: Some(operator),
        value: Some(value),
    }
}

/// Canonicalize symbolic comparisons (`<`, `==`, `<>`, ...) onto the canonical
/// operator names the evaluator understands.
fn normalize_operator_name(operator: Option<&str>) -> String {
    let operator = operator.unwrap_or_default().trim().to_ascii_lowercase();
    match operator.as_str() {
        "<" => "lt".to_string(),
        "<=" => "lte".to_string(),
        ">" => "gt".to_string(),
        ">=" => "gte".to_string(),
        "=" | "==" => "eq".to_string(),
        "!=" | "<>" => "ne".to_string(),
        other => other.to_string(),
    }
}

fn normalize_request_format_value(value: &str) -> Result<String, String> {
    let value = value.trim().to_ascii_lowercase();
    let canonical = match value.as_str() {
        "openai/chat_completions" | "openai_chat" | "openai-chat" | "chat_completions"
        | "openai/chat-completions" => REQUEST_FORMAT_OPENAI_CHAT,
        "openai/responses" | "openai_responses" | "openai-responses" => {
            REQUEST_FORMAT_OPENAI_RESPONSES
        }
        "openai/responses_compact"
        | "openai_responses_compact"
        | "openai-responses-compact"
        | "openai/responses-compact" => REQUEST_FORMAT_OPENAI_RESPONSES_COMPACT,
        "anthropic/messages" | "anthropic_messages" | "anthropic-messages" | "anthropic" => {
            REQUEST_FORMAT_ANTHROPIC
        }
        "gemini/contents" | "gemini_native" | "gemini-native" | "gemini" => REQUEST_FORMAT_GEMINI,
        _ => {
            return Err(format!(
                "Invalid model route condition request_format value '{value}'; expected openai/chat_completions, openai/responses, openai/responses_compact, anthropic/messages or gemini/contents"
            ))
        }
    };
    Ok(canonical.to_string())
}

fn normalize_daily_time_range(value: &str) -> Result<String, String> {
    let (start, end) = value.trim().split_once('-').ok_or_else(|| {
        "Model route condition daily_time must use HH:mm-HH:mm format".to_string()
    })?;
    let start = parse_clock_minutes(start.trim()).ok_or_else(|| {
        "Model route condition daily_time start must use HH:mm (00:00-23:59)".to_string()
    })?;
    let end = parse_clock_minutes(end.trim()).ok_or_else(|| {
        "Model route condition daily_time end must use HH:mm (00:00-23:59)".to_string()
    })?;
    if start == end {
        return Err("Model route condition daily_time start and end must be different".to_string());
    }
    Ok(format!(
        "{:02}:{:02}-{:02}:{:02}",
        start / 60,
        start % 60,
        end / 60,
        end % 60
    ))
}

fn parse_clock_minutes(value: &str) -> Option<u16> {
    let (hours, minutes) = value.split_once(':')?;
    if hours.is_empty()
        || hours.len() > 2
        || minutes.len() != 2
        || !hours.chars().all(|character| character.is_ascii_digit())
        || !minutes.chars().all(|character| character.is_ascii_digit())
    {
        return None;
    }
    let hours: u16 = hours.parse().ok()?;
    let minutes: u16 = minutes.parse().ok()?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some(hours * 60 + minutes)
}

// ---- runtime evaluation -----------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RequestContentFeatures {
    has_image: bool,
    has_video: bool,
    has_document: bool,
    has_audio: bool,
}

impl RequestContentFeatures {
    fn observe_mime(&mut self, mime_type: &str) {
        let mime_type = mime_type.trim().to_ascii_lowercase();
        if mime_type.is_empty() {
            return;
        }
        if mime_type.starts_with("image/") {
            self.has_image = true;
        } else if mime_type.starts_with("video/") {
            self.has_video = true;
        } else if mime_type.starts_with("audio/") {
            self.has_audio = true;
        } else {
            self.has_document = true;
        }
    }

    fn has_all(&self) -> bool {
        self.has_image && self.has_video && self.has_document && self.has_audio
    }
}

/// Lazily parsed view of one inbound request for condition evaluation.
///
/// JSON parsing, token estimation and content-feature scanning all happen on
/// first use, so a route without enabled conditions never pays for them.
pub struct ModelRouteEvalContext<'a> {
    source_protocol: Option<AiProtocol>,
    forwarded_path: &'a str,
    query: Option<&'a str>,
    headers: &'a [(String, String)],
    body: &'a [u8],
    now_minutes_since_midnight: u16,
    body_json: OnceCell<Option<Value>>,
    prompt_tokens: OnceCell<i64>,
    stream: OnceCell<bool>,
    features: OnceCell<RequestContentFeatures>,
    request_format: OnceCell<String>,
    reasoning_effort: OnceCell<String>,
}

impl<'a> ModelRouteEvalContext<'a> {
    pub fn from_http_request(
        source_protocol: Option<AiProtocol>,
        forwarded_path: &'a str,
        query: Option<&'a str>,
        headers: &'a [(String, String)],
        body: &'a [u8],
    ) -> Self {
        let now = chrono::Local::now();
        Self {
            source_protocol,
            forwarded_path,
            query,
            headers,
            body,
            now_minutes_since_midnight: (now.hour() * 60 + now.minute()) as u16,
            body_json: OnceCell::new(),
            prompt_tokens: OnceCell::new(),
            stream: OnceCell::new(),
            features: OnceCell::new(),
            request_format: OnceCell::new(),
            reasoning_effort: OnceCell::new(),
        }
    }

    /// Override the wall clock for deterministic tests (minutes since
    /// midnight, wrapped into one day).
    pub fn with_now(mut self, now_minutes_since_midnight: u16) -> Self {
        self.now_minutes_since_midnight = now_minutes_since_midnight % 1440;
        self
    }

    fn body_json(&self) -> Option<&Value> {
        self.body_json
            .get_or_init(|| serde_json::from_slice(self.body).ok())
            .as_ref()
    }

    /// Estimated prompt size in tokens (AxonHub's heuristic).
    pub fn prompt_tokens(&self) -> i64 {
        *self
            .prompt_tokens
            .get_or_init(|| estimate_prompt_tokens(self.source_protocol, self.body_json()))
    }

    /// Whether the client asked for a streaming response.
    pub fn stream(&self) -> bool {
        *self.stream.get_or_init(|| {
            if self.source_protocol == Some(AiProtocol::GeminiNative) {
                return self.forwarded_path.contains(":streamGenerateContent")
                    || query_has_alt_sse(self.query);
            }
            self.body_json()
                .and_then(|body| body.get("stream"))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
    }

    fn features(&self) -> RequestContentFeatures {
        *self.features.get_or_init(|| {
            let Some(body) = self.body_json() else {
                return RequestContentFeatures::default();
            };
            detect_content_features(self.source_protocol, body)
        })
    }

    pub fn has_image(&self) -> bool {
        self.features().has_image
    }

    pub fn has_video(&self) -> bool {
        self.features().has_video
    }

    pub fn has_document(&self) -> bool {
        self.features().has_document
    }

    pub fn has_audio(&self) -> bool {
        self.features().has_audio
    }

    /// Canonical request format derived from the source protocol and path.
    pub fn request_format(&self) -> &str {
        self.request_format
            .get_or_init(|| match self.source_protocol {
                Some(AiProtocol::OpenAiChat) => REQUEST_FORMAT_OPENAI_CHAT.to_string(),
                Some(AiProtocol::OpenAiResponses) => {
                    if self.forwarded_path.ends_with("/responses/compact") {
                        REQUEST_FORMAT_OPENAI_RESPONSES_COMPACT.to_string()
                    } else {
                        REQUEST_FORMAT_OPENAI_RESPONSES.to_string()
                    }
                }
                Some(AiProtocol::AnthropicMessages) => REQUEST_FORMAT_ANTHROPIC.to_string(),
                Some(AiProtocol::GeminiNative) => REQUEST_FORMAT_GEMINI.to_string(),
                None => String::new(),
            })
            .as_str()
    }

    /// Trimmed + lowercased reasoning effort, or `""` when the request did not
    /// carry one.
    pub fn reasoning_effort(&self) -> &str {
        self.reasoning_effort
            .get_or_init(|| {
                let Some(body) = self.body_json() else {
                    return String::new();
                };
                let paths: &[&str] = match self.source_protocol {
                    Some(AiProtocol::OpenAiChat) => &["/reasoning_effort", "/reasoning/effort"],
                    Some(AiProtocol::OpenAiResponses) => &["/reasoning/effort"],
                    Some(AiProtocol::AnthropicMessages) => &["/output_config/effort"],
                    Some(AiProtocol::GeminiNative) => &[
                        "/generationConfig/thinkingConfig/thinkingLevel",
                        "/generation_config/thinking_config/thinking_level",
                    ],
                    None => &[],
                };
                paths
                    .iter()
                    .find_map(|path| body.pointer(path).and_then(Value::as_str))
                    .map(|effort| effort.trim().to_ascii_lowercase())
                    .unwrap_or_default()
            })
            .as_str()
    }

    fn daily_time_within(&self, range: &str) -> bool {
        let Some((start, end)) = parse_daily_time_range(range) else {
            return false;
        };
        let now = self.now_minutes_since_midnight;
        if start > end {
            now >= start || now < end
        } else {
            now >= start && now < end
        }
    }

    fn header_value(&self, name: &str) -> &str {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .unwrap_or_default()
    }
}

fn query_has_alt_sse(query: Option<&str>) -> bool {
    let Some(query) = query else {
        return false;
    };
    query.split('&').any(|pair| {
        pair.split_once('=')
            .is_some_and(|(key, value)| key == "alt" && value == "sse")
    })
}

fn parse_daily_time_range(value: &str) -> Option<(u16, u16)> {
    let (start, end) = value.trim().split_once('-')?;
    let start = parse_clock_minutes(start.trim())?;
    let end = parse_clock_minutes(end.trim())?;
    if start == end {
        return None;
    }
    Some((start, end))
}

/// Whether a route carries any condition that must be evaluated at runtime.
pub fn route_has_enabled_conditions(route: &PluginModelRouteRecord) -> bool {
    route.targets.iter().any(|target| {
        target
            .when
            .as_ref()
            .is_some_and(|when| when.enabled && when.condition.is_some())
    })
}

/// Evaluate one target's `when` tree.
///
/// `None` and disabled trees always match, so a target without conditions is
/// never filtered out.
pub fn matches_target_when(
    when: Option<&ModelRouteTargetWhen>,
    context: &mut ModelRouteEvalContext<'_>,
) -> bool {
    let Some(when) = when else {
        return true;
    };
    if !when.enabled {
        return true;
    }
    let Some(condition) = when.condition.as_ref() else {
        return true;
    };
    evaluate_condition(condition, context)
}

fn evaluate_condition(
    condition: &ModelRouteCondition,
    context: &mut ModelRouteEvalContext<'_>,
) -> bool {
    if condition.kind.trim().eq_ignore_ascii_case("group") {
        if condition.conditions.is_empty() {
            return true;
        }
        let is_or = condition
            .logic
            .as_deref()
            .is_some_and(|logic| logic.trim().eq_ignore_ascii_case("or"));
        if is_or {
            condition
                .conditions
                .iter()
                .any(|child| evaluate_condition(child, context))
        } else {
            condition
                .conditions
                .iter()
                .all(|child| evaluate_condition(child, context))
        }
    } else {
        evaluate_leaf_condition(condition, context)
    }
}

fn evaluate_leaf_condition(
    condition: &ModelRouteCondition,
    context: &mut ModelRouteEvalContext<'_>,
) -> bool {
    let Some(field) = condition
        .field
        .as_deref()
        .map(str::trim)
        .filter(|field| !field.is_empty())
    else {
        return false;
    };
    let operator = condition
        .operator
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let field_lower = field.to_ascii_lowercase();
    if field_lower == FIELD_DAILY_TIME {
        let Some(value) = condition.value.as_ref().and_then(Value::as_str) else {
            return false;
        };
        let within = context.daily_time_within(value);
        return match operator.as_str() {
            "within" => within,
            "not_within" => !within,
            _ => false,
        };
    }
    if field_lower.starts_with(REQUEST_HEADER_PREFIX) {
        let header_name = &field[REQUEST_HEADER_PREFIX.len()..];
        let Some(expected) = condition.value.as_ref().and_then(Value::as_str) else {
            return false;
        };
        let actual = context.header_value(header_name);
        return match operator.as_str() {
            "eq" => actual == expected,
            "ne" => actual != expected,
            "contains" => actual.contains(expected),
            "not_contains" => !actual.contains(expected),
            "start_with" => actual.starts_with(expected),
            "end_with" => actual.ends_with(expected),
            _ => false,
        };
    }
    match field_lower.as_str() {
        FIELD_PROMPT_TOKENS => {
            let Some(expected) = condition.value.as_ref().and_then(Value::as_u64) else {
                return false;
            };
            // Token estimates never approach `i64::MAX`; clamping keeps a
            // pathological stored value from wrapping into a negative bound.
            let expected = expected.min(i64::MAX as u64) as i64;
            compare_integers(context.prompt_tokens(), expected, &operator)
        }
        FIELD_STREAM => compare_booleans(context.stream(), condition, &operator),
        FIELD_HAS_IMAGE => compare_booleans(context.has_image(), condition, &operator),
        FIELD_HAS_VIDEO => compare_booleans(context.has_video(), condition, &operator),
        FIELD_HAS_DOCUMENT => compare_booleans(context.has_document(), condition, &operator),
        FIELD_HAS_AUDIO => compare_booleans(context.has_audio(), condition, &operator),
        FIELD_REQUEST_FORMAT => compare_strings(context.request_format(), condition, &operator),
        FIELD_REASONING_EFFORT => compare_strings(context.reasoning_effort(), condition, &operator),
        _ => false,
    }
}

fn compare_integers(actual: i64, expected: i64, operator: &str) -> bool {
    match operator {
        "lt" => actual < expected,
        "lte" => actual <= expected,
        "gt" => actual > expected,
        "gte" => actual >= expected,
        "eq" => actual == expected,
        "ne" => actual != expected,
        _ => false,
    }
}

fn compare_booleans(actual: bool, condition: &ModelRouteCondition, operator: &str) -> bool {
    let Some(expected) = condition.value.as_ref().and_then(Value::as_bool) else {
        return false;
    };
    match operator {
        "eq" => actual == expected,
        "ne" => actual != expected,
        _ => false,
    }
}

fn compare_strings(actual: &str, condition: &ModelRouteCondition, operator: &str) -> bool {
    let Some(expected) = condition.value.as_ref().and_then(Value::as_str) else {
        return false;
    };
    match operator {
        "eq" => actual == expected,
        "ne" => actual != expected,
        _ => false,
    }
}

// ---- request inspection -----------------------------------------------------

fn value_str<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn estimate_json_string(value: Option<&Value>) -> i64 {
    value
        .and_then(Value::as_str)
        .map(estimate_tokens)
        .unwrap_or(0)
}

fn estimate_json_scalar_or_serialized(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::String(text)) => estimate_tokens(text),
        Some(Value::Null) | None => 0,
        Some(other) => serde_json::to_string(other)
            .map(|serialized| estimate_tokens(&serialized))
            .unwrap_or(0),
    }
}

/// AxonHub-compatible token heuristic: CJK characters cost 1/1.5 tokens and
/// every other non-whitespace character costs 1/4 token. A non-empty string
/// always estimates to at least one token.
fn estimate_tokens(value: &str) -> i64 {
    if value.is_empty() {
        return 0;
    }
    let mut cjk_characters = 0_usize;
    let mut other_characters = 0_usize;
    for character in value.chars() {
        if is_cjk_character(character) {
            cjk_characters += 1;
        } else if !character.is_whitespace() {
            other_characters += 1;
        }
    }
    let total = (cjk_characters as f64 / 1.5 + other_characters as f64 / 4.0) as i64;
    if total == 0 {
        1
    } else {
        total
    }
}

fn is_cjk_character(character: char) -> bool {
    matches!(
        character as u32,
        0x1100..=0x11FF
            | 0x3040..=0x30FF
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7FF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
    )
}

fn estimate_document_value(value: &Value) -> i64 {
    let tokens = match value {
        Value::String(text) => estimate_tokens(text),
        Value::Object(map) => [
            "url",
            "file_url",
            "file_id",
            "file_data",
            "filename",
            "name",
            "data",
            "text",
            "fileUri",
            "file_uri",
        ]
        .iter()
        .filter_map(|key| map.get(*key).and_then(Value::as_str))
        .map(estimate_tokens)
        .sum::<i64>(),
        _ => 0,
    };
    tokens.min(DOCUMENT_TOKEN_CAP)
}

fn estimate_prompt_tokens(protocol: Option<AiProtocol>, body: Option<&Value>) -> i64 {
    let Some(body) = body else {
        return 0;
    };
    match protocol {
        Some(AiProtocol::OpenAiChat) => estimate_openai_chat_tokens(body),
        Some(AiProtocol::OpenAiResponses) => estimate_openai_responses_tokens(body),
        Some(AiProtocol::AnthropicMessages) => estimate_anthropic_tokens(body),
        Some(AiProtocol::GeminiNative) => estimate_gemini_tokens(body),
        None => 0,
    }
}

fn estimate_openai_chat_tokens(body: &Value) -> i64 {
    let mut total = 0_i64;
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for message in messages {
            total += estimate_tokens(value_str(message, "role"));
            total += estimate_tokens(value_str(message, "name"));
            total += estimate_tokens(value_str(message, "tool_call_id"));
            total += estimate_json_string(message.get("content"));
            if let Some(parts) = message.get("content").and_then(Value::as_array) {
                for part in parts {
                    total += estimate_chat_content_part(part);
                }
            }
            if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
                for tool_call in tool_calls {
                    total += estimate_tokens(value_str(tool_call, "type"));
                    if let Some(function) = tool_call.get("function") {
                        total += estimate_tokens(value_str(function, "name"));
                        total += estimate_json_scalar_or_serialized(function.get("arguments"));
                    }
                }
            }
        }
    }
    total += estimate_openai_chat_tools(body.get("tools"));
    total
}

fn estimate_chat_content_part(part: &Value) -> i64 {
    if let Some(text) = part.as_str() {
        return estimate_tokens(text);
    }
    let mut total = estimate_tokens(value_str(part, "type"));
    total += estimate_tokens(value_str(part, "text"));
    if part.get("image_url").is_some() || part.get("image").is_some() {
        total += MEDIA_BLOCK_TOKENS;
    }
    if part.get("video_url").is_some() || part.get("video").is_some() {
        total += MEDIA_BLOCK_TOKENS;
    }
    if let Some(file) = part.get("file") {
        total += estimate_document_value(file);
    }
    if let Some(document) = part.get("document") {
        total += estimate_document_value(document);
    }
    if part.get("input_audio").is_some() || part.get("audio").is_some() {
        total += MEDIA_BLOCK_TOKENS;
    }
    total
}

fn estimate_openai_chat_tools(tools: Option<&Value>) -> i64 {
    let Some(tools) = tools.and_then(Value::as_array) else {
        return 0;
    };
    let mut total = 0_i64;
    for tool in tools {
        total += estimate_tokens(value_str(tool, "type"));
        let definition = tool.get("function").unwrap_or(tool);
        total += estimate_tokens(value_str(definition, "name"));
        total += estimate_tokens(value_str(definition, "description"));
        total += estimate_json_scalar_or_serialized(definition.get("parameters"));
    }
    total
}

fn estimate_openai_responses_tokens(body: &Value) -> i64 {
    let mut total = 0_i64;
    match body.get("instructions") {
        Some(Value::String(text)) => total += estimate_tokens(text),
        Some(Value::Array(items)) => {
            total += items.iter().map(estimate_responses_node).sum::<i64>();
        }
        _ => {}
    }
    match body.get("input") {
        Some(Value::String(text)) => total += estimate_tokens(text),
        Some(Value::Array(items)) => {
            total += items.iter().map(estimate_responses_node).sum::<i64>();
        }
        Some(other) => total += estimate_json_scalar_or_serialized(Some(other)),
        None => {}
    }
    total += estimate_openai_responses_tools(body.get("tools"));
    total
}

fn estimate_responses_node(node: &Value) -> i64 {
    if let Some(text) = node.as_str() {
        return estimate_tokens(text);
    }
    let kind = value_str(node, "type").to_ascii_lowercase();
    let mut total = estimate_tokens(&kind);
    total += estimate_tokens(value_str(node, "role"));
    total += estimate_tokens(value_str(node, "name"));
    total += estimate_tokens(value_str(node, "text"));
    total += estimate_tokens(value_str(node, "input_text"));
    total += estimate_tokens(value_str(node, "output_text"));
    total += estimate_json_scalar_or_serialized(node.get("arguments"));
    match node.get("output") {
        Some(Value::String(text)) => total += estimate_tokens(text),
        Some(Value::Array(items)) => {
            total += items.iter().map(estimate_responses_node).sum::<i64>();
        }
        Some(Value::Null) | None => {}
        Some(other) => total += estimate_json_scalar_or_serialized(Some(other)),
    }
    match node.get("content") {
        Some(Value::String(text)) => total += estimate_tokens(text),
        Some(Value::Array(items)) => {
            total += items.iter().map(estimate_responses_node).sum::<i64>();
        }
        _ => {}
    }
    if matches!(kind.as_str(), "input_image" | "image_url" | "image")
        || node.get("input_image").is_some()
        || node.get("image_url").is_some()
    {
        total += MEDIA_BLOCK_TOKENS;
    }
    if matches!(kind.as_str(), "input_video" | "video_url" | "video")
        || node.get("input_video").is_some()
        || node.get("video_url").is_some()
    {
        total += MEDIA_BLOCK_TOKENS;
    }
    if matches!(kind.as_str(), "input_audio" | "audio") || node.get("input_audio").is_some() {
        total += MEDIA_BLOCK_TOKENS;
    }
    if matches!(kind.as_str(), "input_file" | "file") || node.get("input_file").is_some() {
        total += estimate_document_value(node.get("input_file").unwrap_or(node));
    }
    total
}

fn estimate_openai_responses_tools(tools: Option<&Value>) -> i64 {
    let Some(tools) = tools.and_then(Value::as_array) else {
        return 0;
    };
    let mut total = 0_i64;
    for tool in tools {
        total += estimate_tokens(value_str(tool, "type"));
        total += estimate_tokens(value_str(tool, "name"));
        total += estimate_tokens(value_str(tool, "description"));
        total += estimate_json_scalar_or_serialized(tool.get("parameters"));
        total += estimate_json_scalar_or_serialized(tool.get("format"));
    }
    total
}

fn estimate_anthropic_tokens(body: &Value) -> i64 {
    let mut total = 0_i64;
    match body.get("system") {
        Some(Value::String(text)) => total += estimate_tokens(text),
        Some(Value::Array(blocks)) => {
            total += blocks.iter().map(estimate_anthropic_block).sum::<i64>();
        }
        _ => {}
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for message in messages {
            total += estimate_tokens(value_str(message, "role"));
            match message.get("content") {
                Some(Value::String(text)) => total += estimate_tokens(text),
                Some(Value::Array(blocks)) => {
                    total += blocks.iter().map(estimate_anthropic_block).sum::<i64>();
                }
                _ => {}
            }
        }
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for tool in tools {
            total += estimate_tokens(value_str(tool, "name"));
            total += estimate_tokens(value_str(tool, "description"));
            total += estimate_json_scalar_or_serialized(tool.get("input_schema"));
        }
    }
    total
}

fn estimate_anthropic_block(block: &Value) -> i64 {
    if let Some(text) = block.as_str() {
        return estimate_tokens(text);
    }
    let kind = value_str(block, "type").to_ascii_lowercase();
    let mut total = estimate_tokens(&kind);
    total += estimate_tokens(value_str(block, "text"));
    total += estimate_tokens(value_str(block, "thinking"));
    match kind.as_str() {
        "image" | "video" | "audio" => total += MEDIA_BLOCK_TOKENS,
        "document" => total += estimate_anthropic_document(block),
        "tool_use" => {
            total += estimate_tokens(value_str(block, "name"));
            total += estimate_json_scalar_or_serialized(block.get("input"));
        }
        "tool_result" => match block.get("content") {
            Some(Value::String(text)) => total += estimate_tokens(text),
            Some(Value::Array(blocks)) => {
                total += blocks.iter().map(estimate_anthropic_block).sum::<i64>();
            }
            _ => {}
        },
        _ => {}
    }
    total
}

fn estimate_anthropic_document(block: &Value) -> i64 {
    let mut tokens = estimate_tokens(value_str(block, "title"));
    tokens += estimate_tokens(value_str(block, "context"));
    if let Some(source) = block.get("source") {
        tokens += estimate_document_value(source);
    }
    tokens.min(DOCUMENT_TOKEN_CAP)
}

fn estimate_gemini_tokens(body: &Value) -> i64 {
    let mut total = 0_i64;
    total += estimate_gemini_system(
        body.get("systemInstruction")
            .or_else(|| body.get("system_instruction")),
    );
    if let Some(contents) = body.get("contents").and_then(Value::as_array) {
        for content in contents {
            total += estimate_tokens(value_str(content, "role"));
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                total += parts.iter().map(estimate_gemini_part).sum::<i64>();
            }
        }
    }
    total += estimate_gemini_tools(body.get("tools"));
    total
}

fn estimate_gemini_system(system: Option<&Value>) -> i64 {
    let Some(system) = system else {
        return 0;
    };
    if let Some(text) = system.as_str() {
        return estimate_tokens(text);
    }
    system
        .get("parts")
        .and_then(Value::as_array)
        .map(|parts| parts.iter().map(estimate_gemini_part).sum())
        .unwrap_or(0)
}

fn estimate_gemini_part(part: &Value) -> i64 {
    if let Some(text) = part.as_str() {
        return estimate_tokens(text);
    }
    let mut total = estimate_tokens(value_str(part, "text"));
    if let Some(inline_data) = part.get("inlineData").or_else(|| part.get("inline_data")) {
        total += estimate_gemini_media(inline_data);
    }
    if let Some(file_data) = part.get("fileData").or_else(|| part.get("file_data")) {
        total += estimate_gemini_media(file_data);
    }
    if let Some(function_call) = part
        .get("functionCall")
        .or_else(|| part.get("function_call"))
    {
        total += estimate_tokens(value_str(function_call, "name"));
        total += estimate_json_scalar_or_serialized(function_call.get("args"));
    }
    if let Some(function_response) = part
        .get("functionResponse")
        .or_else(|| part.get("function_response"))
    {
        total += estimate_tokens(value_str(function_response, "name"));
        total += estimate_json_scalar_or_serialized(function_response.get("response"));
    }
    total
}

fn estimate_gemini_media(payload: &Value) -> i64 {
    let mime_type = gemini_mime_type(payload);
    if mime_type.is_empty() {
        return 0;
    }
    if mime_type.starts_with("image/")
        || mime_type.starts_with("video/")
        || mime_type.starts_with("audio/")
    {
        MEDIA_BLOCK_TOKENS
    } else {
        estimate_document_value(payload)
    }
}

fn estimate_gemini_tools(tools: Option<&Value>) -> i64 {
    let Some(tools) = tools.and_then(Value::as_array) else {
        return 0;
    };
    let mut total = 0_i64;
    for tool in tools {
        let declarations = tool
            .get("functionDeclarations")
            .or_else(|| tool.get("function_declarations"));
        let Some(declarations) = declarations.and_then(Value::as_array) else {
            continue;
        };
        for declaration in declarations {
            total += estimate_tokens(value_str(declaration, "name"));
            total += estimate_tokens(value_str(declaration, "description"));
            total += estimate_json_scalar_or_serialized(declaration.get("parameters"));
        }
    }
    total
}

fn gemini_mime_type(value: &Value) -> String {
    value
        .get("mimeType")
        .or_else(|| value.get("mime_type"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn detect_content_features(protocol: Option<AiProtocol>, body: &Value) -> RequestContentFeatures {
    let mut features = RequestContentFeatures::default();
    match protocol {
        Some(AiProtocol::OpenAiChat) => scan_openai_chat_features(body, &mut features),
        Some(AiProtocol::OpenAiResponses) => scan_openai_responses_features(body, &mut features),
        Some(AiProtocol::AnthropicMessages) => scan_anthropic_features(body, &mut features),
        Some(AiProtocol::GeminiNative) => scan_gemini_features(body, &mut features),
        None => {}
    }
    features
}

fn scan_openai_chat_features(body: &Value, features: &mut RequestContentFeatures) {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return;
    };
    for message in messages {
        let Some(parts) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            let kind = value_str(part, "type").to_ascii_lowercase();
            if matches!(kind.as_str(), "image_url" | "image")
                || part.get("image_url").is_some()
                || part.get("image").is_some()
            {
                features.has_image = true;
            }
            if matches!(kind.as_str(), "video_url" | "video")
                || part.get("video_url").is_some()
                || part.get("video").is_some()
            {
                features.has_video = true;
            }
            if matches!(kind.as_str(), "file" | "document")
                || part.get("file").is_some()
                || part.get("document").is_some()
            {
                features.has_document = true;
            }
            if matches!(kind.as_str(), "input_audio" | "audio")
                || part.get("input_audio").is_some()
                || part.get("audio").is_some()
            {
                features.has_audio = true;
            }
            if features.has_all() {
                return;
            }
        }
    }
}

fn scan_openai_responses_features(body: &Value, features: &mut RequestContentFeatures) {
    match body.get("input") {
        Some(Value::Array(items)) => {
            for item in items {
                scan_responses_node_features(item, features);
                if features.has_all() {
                    return;
                }
            }
        }
        Some(node @ Value::Object(_)) => scan_responses_node_features(node, features),
        _ => {}
    }
}

fn scan_responses_node_features(node: &Value, features: &mut RequestContentFeatures) {
    if node.is_string() {
        return;
    }
    let kind = value_str(node, "type").to_ascii_lowercase();
    if matches!(kind.as_str(), "input_image" | "image_url" | "image")
        || node.get("input_image").is_some()
        || node.get("image_url").is_some()
    {
        features.has_image = true;
    }
    if matches!(kind.as_str(), "input_video" | "video_url" | "video")
        || node.get("input_video").is_some()
        || node.get("video_url").is_some()
    {
        features.has_video = true;
    }
    if matches!(kind.as_str(), "input_file" | "file")
        || node.get("input_file").is_some()
        || node.get("file").is_some()
    {
        features.has_document = true;
    }
    if matches!(kind.as_str(), "input_audio" | "audio")
        || node.get("input_audio").is_some()
        || node.get("audio").is_some()
    {
        features.has_audio = true;
    }
    if let Some(content) = node.get("content").and_then(Value::as_array) {
        for part in content {
            scan_responses_node_features(part, features);
            if features.has_all() {
                return;
            }
        }
    }
    if let Some(output) = node.get("output").and_then(Value::as_array) {
        for part in output {
            scan_responses_node_features(part, features);
            if features.has_all() {
                return;
            }
        }
    }
}

fn scan_anthropic_features(body: &Value, features: &mut RequestContentFeatures) {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return;
    };
    for message in messages {
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            scan_anthropic_block_features(block, features);
            if features.has_all() {
                return;
            }
        }
    }
}

fn scan_anthropic_block_features(block: &Value, features: &mut RequestContentFeatures) {
    let kind = value_str(block, "type").to_ascii_lowercase();
    match kind.as_str() {
        "image" => features.has_image = true,
        "video" => features.has_video = true,
        "document" => features.has_document = true,
        "audio" => features.has_audio = true,
        "tool_result" => {
            if let Some(nested_blocks) = block.get("content").and_then(Value::as_array) {
                for nested in nested_blocks {
                    scan_anthropic_block_features(nested, features);
                }
            }
        }
        _ => {}
    }
}

fn scan_gemini_features(body: &Value, features: &mut RequestContentFeatures) {
    let Some(contents) = body.get("contents").and_then(Value::as_array) else {
        return;
    };
    for content in contents {
        let Some(parts) = content.get("parts").and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            scan_gemini_part_features(part, features);
            if features.has_all() {
                return;
            }
        }
    }
}

fn scan_gemini_part_features(part: &Value, features: &mut RequestContentFeatures) {
    if let Some(inline_data) = part.get("inlineData").or_else(|| part.get("inline_data")) {
        features.observe_mime(&gemini_mime_type(inline_data));
    }
    if let Some(file_data) = part.get("fileData").or_else(|| part.get("file_data")) {
        features.observe_mime(&gemini_mime_type(file_data));
    }
    if let Some(function_response) = part
        .get("functionResponse")
        .or_else(|| part.get("function_response"))
    {
        if let Some(nested_parts) = function_response.get("parts").and_then(Value::as_array) {
            for nested in nested_parts {
                scan_gemini_part_features(nested, features);
                if features.has_all() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SqliteDbState;
    use crate::plugins::model_router::{
        get_model_route, set_model_route_target_when, upsert_model_route, ModelRouteTargetInput,
        PluginModelRouteUpsertInput,
    };

    fn condition_from_json(value: Value) -> ModelRouteCondition {
        serde_json::from_value(value).expect("condition json")
    }

    fn enabled_when(value: Value) -> ModelRouteTargetWhen {
        ModelRouteTargetWhen {
            enabled: true,
            condition: Some(condition_from_json(value)),
        }
    }

    fn leaf(field: &str, operator: &str, value: Value) -> Value {
        serde_json::json!({
            "type": "condition",
            "field": field,
            "operator": operator,
            "value": value,
        })
    }

    fn now_context<'a>(now_minutes: u16, body: &'a [u8]) -> ModelRouteEvalContext<'a> {
        ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::OpenAiChat),
            "/v1/chat/completions",
            None,
            &[],
            body,
        )
        .with_now(now_minutes)
    }

    #[test]
    fn normalizes_every_supported_field_and_operator_alias() {
        let cases = vec![
            (
                leaf("prompt_tokens", "<", Value::from(100)),
                FIELD_PROMPT_TOKENS,
                "lt",
                Value::from(100),
            ),
            (
                leaf("prompt_tokens", ">=", Value::from(1)),
                FIELD_PROMPT_TOKENS,
                "gte",
                Value::from(1),
            ),
            (
                leaf("stream", "=", Value::Bool(true)),
                FIELD_STREAM,
                "eq",
                Value::Bool(true),
            ),
            (
                leaf("has_image", "!=", Value::Bool(false)),
                FIELD_HAS_IMAGE,
                "ne",
                Value::Bool(false),
            ),
            (
                leaf("has_video", "==", Value::Bool(true)),
                FIELD_HAS_VIDEO,
                "eq",
                Value::Bool(true),
            ),
            (
                leaf("has_document", "eq", Value::Bool(true)),
                FIELD_HAS_DOCUMENT,
                "eq",
                Value::Bool(true),
            ),
            (
                leaf("has_audio", "ne", Value::Bool(false)),
                FIELD_HAS_AUDIO,
                "ne",
                Value::Bool(false),
            ),
            (
                leaf("request_format", "eq", Value::String("openai_chat".into())),
                FIELD_REQUEST_FORMAT,
                "eq",
                Value::String(REQUEST_FORMAT_OPENAI_CHAT.into()),
            ),
            (
                leaf(
                    "request_format",
                    "eq",
                    Value::String("openai-responses-compact".into()),
                ),
                FIELD_REQUEST_FORMAT,
                "eq",
                Value::String(REQUEST_FORMAT_OPENAI_RESPONSES_COMPACT.into()),
            ),
            (
                leaf("request_format", "eq", Value::String("anthropic".into())),
                FIELD_REQUEST_FORMAT,
                "eq",
                Value::String(REQUEST_FORMAT_ANTHROPIC.into()),
            ),
            (
                leaf("request_format", "eq", Value::String("gemini".into())),
                FIELD_REQUEST_FORMAT,
                "eq",
                Value::String(REQUEST_FORMAT_GEMINI.into()),
            ),
            (
                leaf("reasoning_effort", "<>", Value::String(" HIGH ".into())),
                FIELD_REASONING_EFFORT,
                "ne",
                Value::String("high".into()),
            ),
            (
                leaf("daily_time", "within", Value::String("9:05-18:00".into())),
                FIELD_DAILY_TIME,
                "within",
                Value::String("09:05-18:00".into()),
            ),
            (
                leaf(
                    " request_header.X-Request-Id ",
                    "start_with",
                    Value::String("req-".into()),
                ),
                "request_header.X-Request-Id",
                "start_with",
                Value::String("req-".into()),
            ),
        ];

        for (raw, field, operator, value) in cases {
            let normalized = normalize_target_when(Some(enabled_when(raw)))
                .expect("valid condition")
                .expect("enabled condition")
                .condition
                .expect("condition");
            assert_eq!(normalized.field.as_deref(), Some(field));
            assert_eq!(normalized.operator.as_deref(), Some(operator));
            assert_eq!(normalized.value, Some(value));
        }
    }

    #[test]
    fn rejects_invalid_fields_operators_values_and_shapes() {
        let invalid = vec![
            (
                leaf("unknown_field", "eq", Value::from(1)),
                "Invalid model route condition field",
            ),
            (
                leaf("prompt_tokens", "contains", Value::from(1)),
                "Unsupported operator",
            ),
            (
                leaf("prompt_tokens", "eq", Value::String("1".into())),
                "non-negative integer",
            ),
            (
                leaf("prompt_tokens", "eq", Value::from(-1)),
                "non-negative integer",
            ),
            (
                leaf("stream", "eq", Value::String("true".into())),
                "boolean",
            ),
            (
                leaf("request_format", "eq", Value::String("bogus".into())),
                "request_format",
            ),
            (
                leaf("reasoning_effort", "eq", Value::String("  ".into())),
                "non-empty",
            ),
            (
                leaf("daily_time", "within", Value::String("22:00-22:00".into())),
                "different",
            ),
            (
                leaf("daily_time", "within", Value::String("24:00-02:00".into())),
                "00:00-23:59",
            ),
            (
                leaf("daily_time", "within", Value::String("22:00".into())),
                "HH:mm-HH:mm",
            ),
            (
                leaf("daily_time", "eq", Value::String("22:00-06:00".into())),
                "within or not_within",
            ),
            (
                leaf("request_header.", "eq", Value::String("x".into())),
                "name is required",
            ),
            (
                leaf("request_header.bad name", "eq", Value::String("x".into())),
                "cannot contain",
            ),
            (
                leaf("request_header.x", "eq", Value::String("".into())),
                "non-empty",
            ),
            (
                serde_json::json!({
                    "type": "group",
                    "logic": "xor",
                    "conditions": [leaf("stream", "eq", Value::Bool(true))],
                }),
                "group logic",
            ),
        ];
        for (raw, expected) in invalid {
            let error = normalize_target_when(Some(enabled_when(raw))).expect_err(expected);
            assert!(error.contains(expected), "{error}");
        }

        // A leaf cannot carry children; a group cannot carry leaf fields.
        let error = normalize_target_when(Some(enabled_when(serde_json::json!({
            "type": "condition",
            "field": "stream",
            "operator": "eq",
            "value": true,
            "conditions": [leaf("stream", "eq", Value::Bool(true))],
        }))))
        .expect_err("leaf children");
        assert!(error.contains("child conditions"), "{error}");
        let error = normalize_target_when(Some(enabled_when(serde_json::json!({
            "type": "group",
            "field": "stream",
            "conditions": [leaf("stream", "eq", Value::Bool(true))],
        }))))
        .expect_err("group leaf fields");
        assert!(error.contains("cannot define field"), "{error}");
    }

    #[test]
    fn serializes_the_canonical_condition_shape() {
        let when = normalize_target_when(Some(enabled_when(serde_json::json!({
            "type": "group",
            "logic": "or",
            "conditions": [leaf("stream", "eq", Value::Bool(true))],
        }))))
        .expect("valid group")
        .expect("enabled group");
        let value = serde_json::to_value(&when).expect("serialize");
        assert_eq!(value["enabled"], Value::Bool(true));
        assert_eq!(value["condition"]["type"], "group");
        assert_eq!(value["condition"]["logic"], "or");
        assert_eq!(value["condition"]["conditions"][0]["type"], "condition");
        assert_eq!(value["condition"]["conditions"][0]["field"], "stream");
        assert_eq!(value["condition"]["conditions"][0]["operator"], "eq");
        assert_eq!(
            value["condition"]["conditions"][0]["value"],
            Value::Bool(true)
        );

        let round_tripped: ModelRouteTargetWhen =
            serde_json::from_value(value).expect("deserialize");
        assert_eq!(round_tripped, when);
    }

    #[test]
    fn rejects_trees_deeper_than_the_limit() {
        let mut tree = leaf("stream", "eq", Value::Bool(true));
        for _ in 0..4 {
            tree = serde_json::json!({
                "type": "group",
                "logic": "and",
                "conditions": [tree],
            });
        }
        let error = normalize_target_when(Some(enabled_when(tree))).expect_err("too deep");
        assert!(error.contains("maximum depth"), "{error}");

        let mut accepted = leaf("stream", "eq", Value::Bool(true));
        for _ in 0..3 {
            accepted = serde_json::json!({
                "type": "group",
                "logic": "or",
                "conditions": [accepted],
            });
        }
        assert!(normalize_target_when(Some(enabled_when(accepted))).is_ok());
    }

    #[test]
    fn disabled_conditions_keep_drafts_and_drop_empty_groups() {
        assert_eq!(normalize_target_when(None).unwrap(), None);
        assert_eq!(
            normalize_target_when(Some(ModelRouteTargetWhen {
                enabled: false,
                condition: None,
            }))
            .unwrap(),
            None
        );
        assert_eq!(
            normalize_target_when(Some(ModelRouteTargetWhen {
                enabled: false,
                condition: Some(condition_from_json(serde_json::json!({
                    "type": "group",
                    "conditions": [],
                }))),
            }))
            .unwrap(),
            None
        );

        let draft = normalize_target_when(Some(ModelRouteTargetWhen {
            enabled: false,
            condition: Some(condition_from_json(leaf("stream", "eq", Value::Bool(true)))),
        }))
        .unwrap()
        .expect("draft kept");
        assert!(!draft.enabled);
        assert!(draft.condition.is_some());

        let error = normalize_target_when(Some(ModelRouteTargetWhen {
            enabled: true,
            condition: None,
        }))
        .expect_err("enabled without condition");
        assert!(error.contains("required"), "{error}");

        let error = normalize_target_when(Some(enabled_when(serde_json::json!({
            "type": "group",
            "conditions": [],
        }))))
        .expect_err("empty enabled group");
        assert!(error.contains("at least one condition"), "{error}");
    }

    #[test]
    fn rejects_empty_nested_condition_groups_in_every_state() {
        let nested_empty_or_leaf = || {
            serde_json::json!({
                "type": "group",
                "logic": "or",
                "conditions": [
                    {"type": "group", "logic": "and", "conditions": []},
                    leaf("stream", "eq", Value::Bool(true)),
                ],
            })
        };
        let and_with_only_empty_group = serde_json::json!({
            "type": "group",
            "logic": "and",
            "conditions": [
                {"type": "group", "logic": "and", "conditions": []},
            ],
        });

        let error = normalize_target_when(Some(enabled_when(nested_empty_or_leaf())))
            .expect_err("OR with an empty nested group must be rejected");
        assert!(
            error.contains("nested condition group must contain at least one condition"),
            "{error}"
        );

        let error = normalize_target_when(Some(enabled_when(and_with_only_empty_group.clone())))
            .expect_err("AND with only an empty nested group must be rejected");
        assert!(
            error.contains("nested condition group must contain at least one condition"),
            "{error}"
        );

        // Drafts keep non-empty trees, but an empty nested group can never be
        // stored: it would evaluate as an always-matching branch.
        for raw in [nested_empty_or_leaf(), and_with_only_empty_group] {
            let error = normalize_target_when(Some(ModelRouteTargetWhen {
                enabled: false,
                condition: Some(condition_from_json(raw)),
            }))
            .expect_err("draft with an empty nested group must be rejected");
            assert!(
                error.contains("nested condition group must contain at least one condition"),
                "{error}"
            );
        }
    }

    #[test]
    fn evaluates_and_or_groups_against_the_request() {
        let body = br#"{"messages":[{"role":"user","content":"hi"}],"stream":true}"#;
        let mut context = now_context(10 * 60, body);

        let and_tree = enabled_when(serde_json::json!({
            "type": "group",
            "logic": "and",
            "conditions": [
                leaf("stream", "eq", Value::Bool(true)),
                leaf("prompt_tokens", "lt", Value::from(10)),
            ],
        }));
        assert!(matches_target_when(Some(&and_tree), &mut context));

        let failing_and = enabled_when(serde_json::json!({
            "type": "group",
            "logic": "and",
            "conditions": [
                leaf("stream", "eq", Value::Bool(true)),
                leaf("has_image", "eq", Value::Bool(true)),
            ],
        }));
        assert!(!matches_target_when(Some(&failing_and), &mut context));

        let or_tree = enabled_when(serde_json::json!({
            "type": "group",
            "logic": "or",
            "conditions": [
                leaf("has_image", "eq", Value::Bool(true)),
                leaf("stream", "eq", Value::Bool(true)),
            ],
        }));
        assert!(matches_target_when(Some(&or_tree), &mut context));

        let nested = enabled_when(serde_json::json!({
            "type": "group",
            "logic": "and",
            "conditions": [
                {
                    "type": "group",
                    "logic": "or",
                    "conditions": [
                        leaf("has_video", "eq", Value::Bool(true)),
                        leaf("stream", "eq", Value::Bool(true)),
                    ],
                },
                leaf("prompt_tokens", "gte", Value::from(1)),
            ],
        }));
        assert!(matches_target_when(Some(&nested), &mut context));

        // None and disabled trees always match.
        assert!(matches_target_when(None, &mut context));
        let disabled = ModelRouteTargetWhen {
            enabled: false,
            condition: Some(condition_from_json(leaf(
                "has_image",
                "eq",
                Value::Bool(true),
            ))),
        };
        assert!(matches_target_when(Some(&disabled), &mut context));
    }

    #[test]
    fn estimates_prompt_tokens_for_four_protocols() {
        let chat_body = br#"{"messages":[{"role":"user","content":"hi"}]}"#;
        let chat = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::OpenAiChat),
            "/v1/chat/completions",
            None,
            &[],
            chat_body,
        );
        assert_eq!(chat.prompt_tokens(), 2, "role + short content");

        let responses_body = br#"{"instructions":"abcde","input":[{"role":"user","content":[
                {"type":"input_text","text":"hello world"}]}]}"#;
        let responses = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::OpenAiResponses),
            "/v1/responses",
            None,
            &[],
            responses_body,
        );
        // instructions 1 + role 1 + part type "input_text" 2 + text 2.
        assert_eq!(responses.prompt_tokens(), 6);

        let anthropic_body = br#"{"system":"abcde","messages":[
            {"role":"user","content":[{"type":"text","text":"hi"}]}]}"#;
        let anthropic = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::AnthropicMessages),
            "/v1/messages",
            None,
            &[],
            anthropic_body,
        );
        // system 1 + role 1 + block type 1 + text "hi" 1.
        assert_eq!(anthropic.prompt_tokens(), 4);

        let gemini_body = br#"{"systemInstruction":{"parts":[{"text":"abcde"}]},
            "contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#;
        let gemini = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::GeminiNative),
            "/v1beta/models/demo:generateContent",
            None,
            &[],
            gemini_body,
        );
        // system text 1 + role 1 + text 1.
        assert_eq!(gemini.prompt_tokens(), 3);

        // Media blocks cost a flat 128; long document payloads are capped.
        let media_body = serde_json::json!({
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
                    {"type": "file", "file": {"file_data": "x".repeat(10_000)}},
                ],
            }],
        })
        .to_string();
        let media = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::OpenAiChat),
            "/v1/chat/completions",
            None,
            &[],
            media_body.as_bytes(),
        );
        let estimated = media.prompt_tokens();
        assert!(estimated >= 128 + 512, "{estimated}");
        assert!(estimated < 128 + 512 + 20, "{estimated}");

        // CJK characters estimate at 1/1.5 tokens each.
        let cjk_body = r#"{"messages":[{"role":"user","content":"你好"}]}"#.as_bytes();
        let cjk = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::OpenAiChat),
            "/v1/chat/completions",
            None,
            &[],
            cjk_body,
        );
        assert_eq!(cjk.prompt_tokens(), 2, "role 1 + 2 CJK chars (1.33)");
    }

    #[test]
    fn detects_multimodal_content_for_four_protocols() {
        let chat_body = br#"{"messages":[{"role":"user","content":[
            {"type":"image_url","image_url":{"url":"data:image/png;base64,AA"}},
            {"type":"video_url","video_url":{"url":"https://example/v.mp4"}},
            {"type":"file","file":{"filename":"a.pdf"}},
            {"type":"input_audio","input_audio":{"data":"AA","format":"wav"}}]}]}"#;
        let chat = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::OpenAiChat),
            "/v1/chat/completions",
            None,
            &[],
            chat_body,
        );
        assert!(chat.has_image() && chat.has_video() && chat.has_document() && chat.has_audio());

        let responses_body = br#"{"input":[{"role":"user","content":[
            {"type":"input_image","image_url":"https://example/i.png"},
            {"type":"input_video","video_url":"https://example/v.mp4"},
            {"type":"input_file","file_id":"file-1"},
            {"type":"input_audio","input_audio":{"data":"AA"}}]}]}"#;
        let responses = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::OpenAiResponses),
            "/v1/responses",
            None,
            &[],
            responses_body,
        );
        assert!(
            responses.has_image()
                && responses.has_video()
                && responses.has_document()
                && responses.has_audio()
        );

        let anthropic_body = br#"{"messages":[{"role":"user","content":[
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AA"}},
            {"type":"video","source":{"type":"base64","media_type":"video/mp4","data":"AA"}},
            {"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"AA"}},
            {"type":"audio","source":{"type":"base64","media_type":"audio/wav","data":"AA"}},
            {"type":"tool_result","tool_use_id":"tool-1","content":[
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AA"}}]}]}]}"#;
        let anthropic = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::AnthropicMessages),
            "/v1/messages",
            None,
            &[],
            anthropic_body,
        );
        assert!(
            anthropic.has_image()
                && anthropic.has_video()
                && anthropic.has_document()
                && anthropic.has_audio()
        );

        let gemini_body = br#"{"contents":[{"role":"user","parts":[
            {"inlineData":{"mimeType":"image/png","data":"AA"}},
            {"fileData":{"mime_type":"application/pdf","fileUri":"https://example/a.pdf"}},
            {"inline_data":{"mime_type":"audio/wav","data":"AA"}},
            {"file_data":{"mime_type":"video/mp4","file_uri":"https://example/v.mp4"}}]}]}"#;
        let gemini = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::GeminiNative),
            "/v1beta/models/demo:generateContent",
            None,
            &[],
            gemini_body,
        );
        assert!(
            gemini.has_image() && gemini.has_video() && gemini.has_document() && gemini.has_audio()
        );
    }

    #[test]
    fn detects_stream_per_protocol_and_gemini_query() {
        let chat_body = br#"{"stream":true}"#;
        let chat = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::OpenAiChat),
            "/v1/chat/completions",
            None,
            &[],
            chat_body,
        );
        assert!(chat.stream());

        let chat_default = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::OpenAiChat),
            "/v1/chat/completions",
            None,
            &[],
            b"{}",
        );
        assert!(!chat_default.stream());

        let gemini_path = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::GeminiNative),
            "/v1beta/models/demo:streamGenerateContent",
            None,
            &[],
            b"{}",
        );
        assert!(gemini_path.stream());

        let gemini_query = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::GeminiNative),
            "/v1beta/models/demo:generateContent",
            Some("key=k&alt=sse"),
            &[],
            b"{}",
        );
        assert!(gemini_query.stream());

        let gemini_plain = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::GeminiNative),
            "/v1beta/models/demo:generateContent",
            Some("key=k"),
            &[],
            b"{}",
        );
        assert!(!gemini_plain.stream());
    }

    #[test]
    fn extracts_reasoning_effort_from_each_protocol_path() {
        let cases = vec![
            (
                AiProtocol::OpenAiChat,
                br#"{"reasoning_effort":" HIGH "}"#.as_slice(),
                "high",
            ),
            (
                AiProtocol::OpenAiChat,
                br#"{"reasoning":{"effort":"Medium"}}"#.as_slice(),
                "medium",
            ),
            (
                AiProtocol::OpenAiResponses,
                br#"{"reasoning":{"effort":"Low"}}"#.as_slice(),
                "low",
            ),
            (
                AiProtocol::AnthropicMessages,
                br#"{"output_config":{"effort":" XHIGH "}}"#.as_slice(),
                "xhigh",
            ),
            (
                AiProtocol::GeminiNative,
                br#"{"generationConfig":{"thinkingConfig":{"thinkingLevel":"MINIMAL"}}}"#
                    .as_slice(),
                "minimal",
            ),
            (
                AiProtocol::GeminiNative,
                br#"{"generation_config":{"thinking_config":{"thinking_level":"High"}}}"#
                    .as_slice(),
                "high",
            ),
        ];
        for (protocol, body, expected) in cases {
            let context =
                ModelRouteEvalContext::from_http_request(Some(protocol), "/v1", None, &[], body);
            assert_eq!(context.reasoning_effort(), expected);
        }
        let missing = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::OpenAiChat),
            "/v1/chat/completions",
            None,
            &[],
            b"{}",
        );
        assert_eq!(missing.reasoning_effort(), "");
    }

    #[test]
    fn maps_request_format_from_protocol_and_path() {
        let cases = vec![
            (
                Some(AiProtocol::OpenAiChat),
                "/v1/chat/completions",
                "openai/chat_completions",
            ),
            (
                Some(AiProtocol::OpenAiResponses),
                "/v1/responses",
                "openai/responses",
            ),
            (
                Some(AiProtocol::OpenAiResponses),
                "/v1/responses/compact",
                "openai/responses_compact",
            ),
            (
                Some(AiProtocol::AnthropicMessages),
                "/v1/messages",
                "anthropic/messages",
            ),
            (
                Some(AiProtocol::GeminiNative),
                "/v1beta/models/demo:generateContent",
                "gemini/contents",
            ),
            (None, "/v1/models", ""),
        ];
        for (protocol, path, expected) in cases {
            let context =
                ModelRouteEvalContext::from_http_request(protocol, path, None, &[], b"{}");
            assert_eq!(context.request_format(), expected);
        }
    }

    #[test]
    fn daily_time_ranges_support_wrap_around_and_not_within() {
        let overnight = enabled_when(leaf(
            "daily_time",
            "within",
            Value::String("22:00-06:00".into()),
        ));
        for (minutes, expected) in [
            (23 * 60, true),
            (5 * 60, true),
            (6 * 60, false),
            (12 * 60, false),
        ] {
            let mut context = now_context(minutes, b"{}");
            assert_eq!(
                matches_target_when(Some(&overnight), &mut context),
                expected,
                "{minutes}"
            );
        }

        let daytime = enabled_when(leaf(
            "daily_time",
            "within",
            Value::String("09:00-17:00".into()),
        ));
        for (minutes, expected) in [
            (9 * 60, true),
            (16 * 60 + 59, true),
            (17 * 60, false),
            (8 * 60 + 59, false),
        ] {
            let mut context = now_context(minutes, b"{}");
            assert_eq!(
                matches_target_when(Some(&daytime), &mut context),
                expected,
                "{minutes}"
            );
        }

        let not_within = enabled_when(leaf(
            "daily_time",
            "not_within",
            Value::String("22:00-06:00".into()),
        ));
        let mut context = now_context(12 * 60, b"{}");
        assert!(matches_target_when(Some(&not_within), &mut context));
        let mut context = now_context(23 * 60, b"{}");
        assert!(!matches_target_when(Some(&not_within), &mut context));
    }

    #[test]
    fn request_headers_match_case_insensitively_and_missing_values_are_empty() {
        let headers = vec![
            ("X-Tenant".to_string(), "premium".to_string()),
            ("x-tenant".to_string(), "ignored-second-value".to_string()),
        ];
        let mut context = ModelRouteEvalContext::from_http_request(
            Some(AiProtocol::OpenAiChat),
            "/v1/chat/completions",
            None,
            &headers,
            b"{}",
        );
        let cases = vec![
            (
                leaf(
                    "request_header.x-tenant",
                    "eq",
                    Value::String("premium".into()),
                ),
                true,
            ),
            (
                leaf(
                    "request_header.x-tenant",
                    "ne",
                    Value::String("free".into()),
                ),
                true,
            ),
            (
                leaf(
                    "request_header.x-tenant",
                    "contains",
                    Value::String("remi".into()),
                ),
                true,
            ),
            (
                leaf(
                    "request_header.x-tenant",
                    "not_contains",
                    Value::String("free".into()),
                ),
                true,
            ),
            (
                leaf(
                    "request_header.x-tenant",
                    "start_with",
                    Value::String("pre".into()),
                ),
                true,
            ),
            (
                leaf(
                    "request_header.x-tenant",
                    "end_with",
                    Value::String("ium".into()),
                ),
                true,
            ),
            (
                leaf(
                    "request_header.x-tenant",
                    "eq",
                    Value::String("ignored-second-value".into()),
                ),
                false,
            ),
            // Empty expected values are rejected at write time; the missing
            // header reads as `""`, so `ne "x"` matches.
            (
                leaf("request_header.x-missing", "ne", Value::String("x".into())),
                true,
            ),
        ];
        for (raw, expected) in cases {
            let when = enabled_when(raw);
            assert_eq!(matches_target_when(Some(&when), &mut context), expected);
        }
    }

    #[test]
    fn route_has_enabled_conditions_only_counts_enabled_trees() {
        let mut route = PluginModelRouteRecord {
            id: "route".to_string(),
            model_id: "model".to_string(),
            developer: String::new(),
            display_name: String::new(),
            model_type: "chat".to_string(),
            remark: String::new(),
            model_card: Default::default(),
            enabled: true,
            load_balancer_strategy: "default".to_string(),
            sticky_mode: "default".to_string(),
            targets: Vec::new(),
            sort_order: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert!(!route_has_enabled_conditions(&route));

        route
            .targets
            .push(crate::plugins::model_router::ModelRouteTarget {
                id: "t1".to_string(),
                plugin_spec: String::new(),
                provider_id: "channel".to_string(),
                target_model: "model".to_string(),
                priority: 0,
                weight: 100,
                enabled: true,
                when: Some(ModelRouteTargetWhen {
                    enabled: false,
                    condition: Some(condition_from_json(leaf("stream", "eq", Value::Bool(true)))),
                }),
            });
        assert!(!route_has_enabled_conditions(&route));

        route.targets[0].when = Some(enabled_when(leaf("stream", "eq", Value::Bool(true))));
        assert!(route_has_enabled_conditions(&route));

        route.targets[0].enabled = false;
        assert!(
            route_has_enabled_conditions(&route),
            "the route still carries a tree; target enablement is separate"
        );
    }

    #[test]
    fn set_model_route_target_when_round_trips_and_validates() {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let route = upsert_model_route(
            &db,
            PluginModelRouteUpsertInput {
                model_id: "conditional-model".to_string(),
                targets: Some(vec![ModelRouteTargetInput {
                    id: Some("target-a".to_string()),
                    provider_id: "channel-a".to_string(),
                    target_model: "vendor-a".to_string(),
                    ..ModelRouteTargetInput::default()
                }]),
                ..PluginModelRouteUpsertInput::default()
            },
        )
        .expect("create route");

        let when = enabled_when(leaf("stream", "eq", Value::Bool(true)));
        let updated = set_model_route_target_when(&db, &route.id, " target-a ", Some(when.clone()))
            .expect("set condition");
        assert_eq!(updated.targets[0].when.as_ref(), Some(&when));

        let stored = get_model_route(&db, &route.id)
            .unwrap()
            .expect("stored route");
        assert_eq!(stored.targets[0].when.as_ref(), Some(&when));

        let invalid = ModelRouteTargetWhen {
            enabled: true,
            condition: Some(condition_from_json(leaf(
                "unknown",
                "eq",
                Value::Bool(true),
            ))),
        };
        assert!(set_model_route_target_when(&db, &route.id, "target-a", Some(invalid)).is_err());
        let stored = get_model_route(&db, &route.id)
            .unwrap()
            .expect("stored route");
        assert_eq!(
            stored.targets[0].when.as_ref(),
            Some(&when),
            "a rejected update must not touch the stored tree"
        );

        let cleared =
            set_model_route_target_when(&db, &route.id, "target-a", None).expect("clear condition");
        assert_eq!(cleared.targets[0].when, None);

        assert!(set_model_route_target_when(&db, "missing-route", "target-a", None).is_err());
        assert!(set_model_route_target_when(&db, &route.id, "missing-target", None).is_err());
    }
}
