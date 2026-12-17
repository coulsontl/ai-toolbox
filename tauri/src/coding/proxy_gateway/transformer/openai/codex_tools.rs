use crate::coding::proxy_gateway::transformer::error::ProtocolConversionError;
use crate::coding::proxy_gateway::transformer::llm::{Function, Tool, TOOL_TYPE_FUNCTION};
use crate::coding::proxy_gateway::transformer::shared::tool_schema::normalize_chat_function_parameters;
use crate::coding::proxy_gateway::transformer::shared::{
    disambiguated_tool_name, flatten_namespace_tool_name, CHAT_TOOL_NAME_MAX_LEN,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

const TOOL_SEARCH_PROXY_NAME: &str = "tool_search";
const CUSTOM_TOOL_INPUT_FIELD: &str = "input";
const CUSTOM_TOOL_INPUT_DESCRIPTION: &str = "Raw string input for the original custom tool. Preserve formatting exactly and follow the original tool definition embedded in the description.";
const CUSTOM_TOOL_PRESERVED_METADATA_HEADING: &str = "Original tool definition:";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CodexToolKind {
    Function,
    Namespace,
    Custom,
    ToolSearch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexToolSpec {
    pub kind: CodexToolKind,
    pub name: String,
    pub namespace: Option<String>,
}

/// Stable tool identity used to deduplicate repeated declarations.
///
/// Two tools with the same kind, namespace, and original name are the same
/// tool; two tools that merely flatten to the same wire name are not.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CodexToolIdentity {
    kind: CodexToolKind,
    namespace: Option<String>,
    name: String,
}

enum PendingToolPayload {
    Function(Value),
    Custom(Value),
    ToolSearch,
}

struct PendingCodexTool {
    namespace: Option<String>,
    name: String,
    kind: CodexToolKind,
    payload: PendingToolPayload,
}

impl PendingCodexTool {
    fn owner_label(&self) -> String {
        tool_owner_label(&self.namespace, &self.kind, &self.name)
    }
}

#[derive(Debug, Clone, Default)]
pub struct CodexToolContext {
    chat_tools: Vec<Value>,
    chat_name_to_spec: HashMap<String, CodexToolSpec>,
    namespace_name_to_chat_name: HashMap<(String, String), String>,
    identity_to_chat_name: HashMap<(Option<String>, String), String>,
}

impl CodexToolContext {
    pub fn is_empty(&self) -> bool {
        self.chat_name_to_spec.is_empty()
    }

    pub fn chat_tools(&self) -> &[Value] {
        &self.chat_tools
    }

    /// Convert the registered tools into the shared IR `Tool` shape.
    ///
    /// Every Codex wire tool is exposed upstream as a plain function tool
    /// (including custom and tool_search wrappers), so callers that need IR
    /// tools do not have to re-interpret the Chat wire shape.
    pub fn ir_tools(&self) -> Vec<Tool> {
        self.chat_tools
            .iter()
            .filter_map(|chat_tool| {
                let function = chat_tool.get("function")?;
                Some(Tool {
                    tool_type: TOOL_TYPE_FUNCTION.to_string(),
                    function: Some(Function {
                        name: function.get("name").and_then(Value::as_str)?.to_string(),
                        description: function
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        parameters: function.get("parameters").cloned(),
                        parameters_json_schema: None,
                        strict: function.get("strict").and_then(Value::as_bool),
                    }),
                    google: None,
                    response_custom_tool: None,
                    cache_control: None,
                    transformer_metadata: HashMap::new(),
                })
            })
            .collect()
    }

    pub fn lookup_chat_name(&self, chat_name: &str) -> Option<&CodexToolSpec> {
        self.chat_name_to_spec.get(chat_name)
    }

    /// Map an original Responses function/custom identity to its wire name.
    ///
    /// Declarations, continuation history, tool_choice, and response
    /// restoration all go through this method so the mapping cannot drift.
    pub fn chat_name_for_response_function(&self, name: &str, namespace: Option<&str>) -> String {
        let trimmed_name = name.trim();
        let namespace = normalize_tool_namespace(namespace);
        if !trimmed_name.is_empty() {
            if let Some(chat_name) = self
                .identity_to_chat_name
                .get(&(namespace.clone(), trimmed_name.to_string()))
            {
                return chat_name.clone();
            }
        }

        if let Some(namespace) = namespace.as_deref() {
            return flatten_namespace_tool_name(namespace, trimmed_name);
        }

        if trimmed_name.len() > CHAT_TOOL_NAME_MAX_LEN {
            return disambiguated_tool_name(trimmed_name, 0);
        }

        name.to_string()
    }

    fn chat_name_for_namespace_function(&self, namespace: &str, name: &str) -> Option<&str> {
        self.namespace_name_to_chat_name
            .get(&(namespace.to_string(), name.to_string()))
            .map(String::as_str)
    }

    fn register_pending_tools(
        &mut self,
        pending: Vec<PendingCodexTool>,
    ) -> Result<(), ProtocolConversionError> {
        for item in pending {
            let preferred_chat_name = match item.namespace.as_deref() {
                Some(namespace) => flatten_namespace_tool_name(namespace, &item.name),
                None => item.name.clone(),
            };
            let chat_name = if preferred_chat_name.len() <= CHAT_TOOL_NAME_MAX_LEN {
                if let Some(existing) = self.chat_name_to_spec.get(&preferred_chat_name) {
                    return Err(tool_name_collision_error(
                        existing,
                        &item,
                        &preferred_chat_name,
                    ));
                }
                preferred_chat_name
            } else {
                let mut attempt = 0usize;
                loop {
                    let candidate = disambiguated_tool_name(&item.name, attempt);
                    if !self.chat_name_to_spec.contains_key(&candidate) {
                        break candidate;
                    }
                    attempt += 1;
                }
            };

            let chat_tool = match &item.payload {
                PendingToolPayload::Function(tool) => {
                    let Some(chat_tool) = responses_function_tool_to_chat_tool(tool, &chat_name)
                    else {
                        continue;
                    };
                    chat_tool
                }
                PendingToolPayload::Custom(tool) => {
                    build_custom_chat_tool(tool, &chat_name, item.namespace.as_deref())
                }
                PendingToolPayload::ToolSearch => build_tool_search_chat_tool(&chat_name),
            };

            let identity = (item.namespace.clone(), item.name.clone());
            if let Some(existing_chat_name) = self.identity_to_chat_name.get(&identity) {
                let existing = self
                    .chat_name_to_spec
                    .get(existing_chat_name)
                    .expect("identity map and chat name map stay in sync");
                return Err(tool_identity_collision_error(existing, &item));
            }

            let spec = CodexToolSpec {
                kind: item.kind,
                name: item.name,
                namespace: item.namespace,
            };
            if let Some(namespace) = spec.namespace.as_ref() {
                self.namespace_name_to_chat_name
                    .insert((namespace.clone(), spec.name.clone()), chat_name.clone());
            }
            self.identity_to_chat_name
                .insert(identity, chat_name.clone());
            self.chat_name_to_spec.insert(chat_name, spec);
            self.chat_tools.push(chat_tool);
        }
        Ok(())
    }
}

fn tool_owner_label(namespace: &Option<String>, kind: &CodexToolKind, name: &str) -> String {
    match (namespace, kind) {
        (Some(namespace), CodexToolKind::Custom) => {
            format!("namespace custom tool {namespace:?}/{name:?}")
        }
        (Some(namespace), _) => format!("namespace tool {namespace:?}/{name:?}"),
        (None, CodexToolKind::ToolSearch) => format!("built-in tool {name:?}"),
        (None, CodexToolKind::Custom) => format!("custom tool {name:?}"),
        (None, _) => format!("top-level tool {name:?}"),
    }
}

fn tool_name_collision_error(
    existing: &CodexToolSpec,
    pending: &PendingCodexTool,
    chat_name: &str,
) -> ProtocolConversionError {
    ProtocolConversionError::Transform(format!(
        "{} and {} both map to tool name {chat_name:?}; rename one of them",
        tool_owner_label(&existing.namespace, &existing.kind, &existing.name),
        pending.owner_label()
    ))
}

/// Two different kinds sharing the same original `(namespace, name)` cannot be
/// restored unambiguously by `chat_name_for_response_function`, even though
/// long names could be disambiguated into distinct wire names.
fn tool_identity_collision_error(
    existing: &CodexToolSpec,
    pending: &PendingCodexTool,
) -> ProtocolConversionError {
    ProtocolConversionError::Transform(format!(
        "{} and {} share the same original tool identity; rename one of them",
        tool_owner_label(&existing.namespace, &existing.kind, &existing.name),
        pending.owner_label()
    ))
}

pub fn build_codex_tool_context_from_request(
    body: &Value,
) -> Result<CodexToolContext, ProtocolConversionError> {
    validate_tool_search_items(body)?;

    let mut seen_identities = HashSet::<CodexToolIdentity>::new();
    let mut pending = Vec::<PendingCodexTool>::new();

    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for tool in tools {
            collect_response_tool(tool, &mut seen_identities, &mut pending);
        }
    }
    if let Some(input) = body.get("input") {
        collect_input_declared_tools(input, &mut seen_identities, &mut pending);
        collect_orphan_tool_search_call(input, &mut seen_identities, &mut pending);
    }

    let mut context = CodexToolContext::default();
    context.register_pending_tools(pending)?;
    Ok(context)
}

/// Whether the Chat conversion needs the full Codex tool context.
///
/// Chat already carries top-level `custom` tools through the Responses custom
/// tool IR extension, so only search/namespace declarations and input carriers
/// need the Codex registry.
pub fn request_requires_codex_tool_context(body: &Value) -> bool {
    body_declares_tool_types(body, &["tool_search", "namespace"])
        || input_has_item_types(body, &["tool_search_output", "additional_tools"])
}

pub fn build_namespace_tool_context_from_request(
    body: &Value,
) -> Result<CodexToolContext, ProtocolConversionError> {
    let mut seen_identities = HashSet::<CodexToolIdentity>::new();
    let mut pending = Vec::<PendingCodexTool>::new();
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for tool in tools {
            if tool.get("type").and_then(Value::as_str) == Some("namespace") {
                collect_namespace_tool(tool, false, &mut seen_identities, &mut pending);
            }
        }
    }
    let mut context = CodexToolContext::default();
    context.register_pending_tools(pending)?;
    Ok(context)
}

pub fn validate_responses_namespace_tool_names(
    body: &Value,
) -> Result<(), ProtocolConversionError> {
    let Some(tools) = body.get("tools").and_then(Value::as_array) else {
        return Ok(());
    };
    if !tools
        .iter()
        .any(|tool| tool.get("type").and_then(Value::as_str) == Some("namespace"))
    {
        return Ok(());
    }

    let mut flat_name_owners = HashMap::<String, String>::new();
    for tool in tools {
        match tool.get("type").and_then(Value::as_str) {
            Some("function") | Some("custom") => {
                if let Some(name) = responses_tool_name(tool) {
                    register_flat_tool_name(
                        &mut flat_name_owners,
                        name.clone(),
                        format!("top-level tool {name:?}"),
                    )?;
                }
            }
            Some("namespace") => {
                let Some(namespace) = tool
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                else {
                    continue;
                };
                let Some(children) = tool
                    .get("tools")
                    .or_else(|| tool.get("children"))
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                for child in children {
                    if !matches!(
                        child.get("type").and_then(Value::as_str),
                        Some("function" | "custom")
                    ) {
                        continue;
                    }
                    let Some(name) = responses_tool_name(child) else {
                        continue;
                    };
                    let flat_name = flatten_namespace_tool_name(namespace, &name);
                    register_flat_tool_name(
                        &mut flat_name_owners,
                        flat_name,
                        format!("namespace tool {namespace:?}/{name:?}"),
                    )?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn register_flat_tool_name(
    flat_name_owners: &mut HashMap<String, String>,
    flat_name: String,
    owner: String,
) -> Result<(), ProtocolConversionError> {
    if let Some(existing_owner) = flat_name_owners.insert(flat_name.clone(), owner.clone()) {
        return Err(ProtocolConversionError::Transform(format!(
            "{existing_owner} and {owner} both map to tool name {flat_name:?}; rename one of them"
        )));
    }
    Ok(())
}

pub fn rewrite_responses_request_for_chat_context(
    mut body: Value,
    context: &CodexToolContext,
) -> Value {
    if context.is_empty() {
        return body;
    }
    if let Some(input) = body.get_mut("input") {
        rewrite_responses_input_item_for_chat(input, context);
    }
    body
}

/// Rewrite Responses history for an Anthropic target using the Codex identity
/// mapping.
///
/// Unlike the Chat variant this never short-circuits on an empty context:
/// Anthropic has no Responses custom-tool extension, so even a request without
/// tool declarations (for example a compaction turn whose `tools` is empty)
/// must still rewrite historical `custom_tool_call` / `custom_tool_call_output`
/// items into function calls carrying `{"input": ...}`, and apply namespace
/// flattening and long-name disambiguation.
pub fn rewrite_responses_request_for_anthropic_context(
    mut body: Value,
    context: &CodexToolContext,
) -> Value {
    if let Some(input) = body.get_mut("input") {
        rewrite_responses_input_item_for_chat(input, context);
    }
    body
}

/// Rewrite a Responses `tool_choice` into a Chat-shaped function choice using
/// the same registered identity mapping as declarations and history.
///
/// A namespace selector has no single-tool equivalent; it degrades to `auto`
/// and remains visible in the converted request.
pub fn rewrite_responses_tool_choice_for_codex_context(
    mut body: Value,
    context: &CodexToolContext,
) -> Value {
    if context.is_empty() {
        return body;
    }
    let Some(tool_choice) = body.get("tool_choice").cloned() else {
        return body;
    };
    let replacement = if tool_choice.get("type").and_then(Value::as_str) == Some("namespace") {
        Some(json!("auto"))
    } else {
        responses_tool_choice_to_chat(&tool_choice, context)
    };
    if let Some(replacement) = replacement {
        body["tool_choice"] = replacement;
    }
    body
}

pub fn rewrite_responses_request_for_namespace_context(
    mut body: Value,
    context: &CodexToolContext,
) -> Value {
    if context.is_empty() {
        return body;
    }
    if let Some(input) = body.get_mut("input") {
        rewrite_namespace_function_calls(input, context);
    }
    if let Some(tool_choice) = body.get_mut("tool_choice") {
        if tool_choice.get("type").and_then(Value::as_str) == Some("namespace") {
            *tool_choice = json!("auto");
        } else {
            rewrite_namespace_function_call(tool_choice, context);
        }
    }
    body
}

pub fn apply_codex_tool_context_to_chat_request(
    chat_body: &mut Value,
    responses_request: &Value,
    context: &CodexToolContext,
) {
    if context.is_empty() {
        return;
    }
    if let Value::Object(object) = chat_body {
        if !context.chat_tools().is_empty() {
            object.insert(
                "tools".to_string(),
                Value::Array(context.chat_tools().to_vec()),
            );
        }
        if let Some(tool_choice) = responses_request
            .get("tool_choice")
            .and_then(|choice| responses_tool_choice_to_chat(choice, context))
        {
            object.insert("tool_choice".to_string(), tool_choice);
        }
    }
}

pub fn rewrite_response_with_codex_tool_context(response: &mut Value, context: &CodexToolContext) {
    if context.is_empty() {
        return;
    }
    let Some(output) = response.get_mut("output").and_then(Value::as_array_mut) else {
        return;
    };
    for item in output {
        rewrite_response_tool_item_with_context(item, context);
    }
}

pub fn response_tool_item_id_from_chat_name(
    call_id: &str,
    chat_name: &str,
    context: Option<&CodexToolContext>,
) -> String {
    if context
        .and_then(|context| context.lookup_chat_name(chat_name))
        .is_some_and(|spec| spec.kind == CodexToolKind::Custom)
    {
        responses_custom_tool_call_item_id(call_id)
    } else {
        responses_function_call_item_id(call_id)
    }
}

pub fn response_tool_added_item_from_chat_name(
    item_id: &str,
    status: &str,
    call_id: &str,
    chat_name: &str,
    context: Option<&CodexToolContext>,
) -> Value {
    let Some(spec) = context.and_then(|context| context.lookup_chat_name(chat_name)) else {
        return json!({
            "id": item_id,
            "type": "function_call",
            "status": status,
            "call_id": call_id,
            "name": chat_name,
            "arguments": ""
        });
    };

    match spec.kind {
        CodexToolKind::ToolSearch => json!({
            "type": "tool_search_call",
            "call_id": call_id,
            "status": status,
            "execution": "client",
            "arguments": {}
        }),
        CodexToolKind::Custom => {
            let mut item = json!({
                "id": item_id,
                "type": "custom_tool_call",
                "status": status,
                "call_id": call_id,
                "name": spec.name,
                "input": ""
            });
            if let Some(namespace) = spec.namespace.as_ref() {
                item["namespace"] = json!(namespace);
            }
            item
        }
        CodexToolKind::Namespace | CodexToolKind::Function => {
            let mut item = json!({
                "id": item_id,
                "type": "function_call",
                "status": status,
                "call_id": call_id,
                "name": spec.name,
                "arguments": ""
            });
            if let Some(namespace) = spec.namespace.as_ref() {
                item["namespace"] = json!(namespace);
            }
            item
        }
    }
}

pub fn response_tool_done_item_from_chat_name(
    item_id: &str,
    status: &str,
    call_id: &str,
    chat_name: &str,
    arguments: &str,
    context: Option<&CodexToolContext>,
) -> Value {
    let Some(spec) = context.and_then(|context| context.lookup_chat_name(chat_name)) else {
        return json!({
            "id": item_id,
            "type": "function_call",
            "status": status,
            "call_id": call_id,
            "name": chat_name,
            "arguments": arguments
        });
    };

    match spec.kind {
        CodexToolKind::ToolSearch => json!({
            "type": "tool_search_call",
            "call_id": call_id,
            "status": status,
            "execution": "client",
            "arguments": parse_tool_arguments_object(arguments)
        }),
        CodexToolKind::Custom => {
            let mut item = json!({
                "id": item_id,
                "type": "custom_tool_call",
                "status": status,
                "call_id": call_id,
                "name": spec.name,
                "input": custom_tool_input_from_chat_arguments(arguments)
            });
            if let Some(namespace) = spec.namespace.as_ref() {
                item["namespace"] = json!(namespace);
            }
            item
        }
        CodexToolKind::Namespace | CodexToolKind::Function => {
            let mut item = json!({
                "id": item_id,
                "type": "function_call",
                "status": status,
                "call_id": call_id,
                "name": spec.name,
                "arguments": arguments
            });
            if let Some(namespace) = spec.namespace.as_ref() {
                item["namespace"] = json!(namespace);
            }
            item
        }
    }
}

pub fn is_custom_tool_chat_name(chat_name: &str, context: Option<&CodexToolContext>) -> bool {
    context
        .and_then(|context| context.lookup_chat_name(chat_name))
        .is_some_and(|spec| spec.kind == CodexToolKind::Custom)
}

pub fn is_tool_search_chat_name(chat_name: &str, context: Option<&CodexToolContext>) -> bool {
    context
        .and_then(|context| context.lookup_chat_name(chat_name))
        .is_some_and(|spec| spec.kind == CodexToolKind::ToolSearch)
}

fn rewrite_responses_input_item_for_chat(value: &mut Value, context: &CodexToolContext) {
    match value {
        Value::Array(items) => {
            for item in items {
                rewrite_responses_input_item_for_chat(item, context);
            }
        }
        Value::Object(object) => {
            let item_type = object
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match item_type {
                "tool_search_call" => {
                    let arguments = object
                        .get("arguments")
                        .map(canonical_json_string)
                        .unwrap_or_else(|| "{}".to_string());
                    object.insert("type".to_string(), json!("function_call"));
                    object.insert("name".to_string(), json!(TOOL_SEARCH_PROXY_NAME));
                    object.insert("arguments".to_string(), json!(arguments));
                }
                "tool_search_output" => {
                    let call_id = object.get("call_id").cloned().unwrap_or_else(|| json!(""));
                    let output = canonical_json_string(&Value::Object(object.clone()));
                    object.clear();
                    object.insert("type".to_string(), json!("function_call_output"));
                    object.insert("call_id".to_string(), call_id);
                    object.insert("output".to_string(), json!(output));
                }
                "function_call" => {
                    let name = object
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let namespace = object.get("namespace").and_then(Value::as_str);
                    // Long top-level names are hashed at registration, so
                    // history must use the same mapping even without a
                    // namespace; ordinary names map to themselves.
                    object.insert(
                        "name".to_string(),
                        json!(context.chat_name_for_response_function(name, namespace)),
                    );
                }
                "custom_tool_call" => {
                    let name = object
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let namespace = object.get("namespace").and_then(Value::as_str);
                    let chat_name = context.chat_name_for_response_function(name, namespace);
                    let input = object.get("input").cloned().unwrap_or_else(|| json!(""));
                    object.insert("type".to_string(), json!("function_call"));
                    object.insert("name".to_string(), json!(chat_name));
                    object.remove("namespace");
                    object.insert(
                        "arguments".to_string(),
                        json!(canonical_json_string(
                            &json!({ CUSTOM_TOOL_INPUT_FIELD: input })
                        )),
                    );
                }
                "custom_tool_call_output" => {
                    let call_id = object.get("call_id").cloned().unwrap_or_else(|| json!(""));
                    // Keep the output's original shape. Serializing the whole
                    // item here buries text and inline media in JSON and makes
                    // custom outputs behave differently from function outputs.
                    let output = object.get("output").cloned().unwrap_or_else(|| json!(""));
                    object.clear();
                    object.insert("type".to_string(), json!("function_call_output"));
                    object.insert("call_id".to_string(), json!(call_id));
                    object.insert("output".to_string(), output);
                }
                // Tool outputs and user content can contain arbitrary JSON
                // that happens to carry a `type` field. Only top-level input
                // items are history items; never rewrite nested payloads.
                _ => {}
            }
        }
        _ => {}
    }
}

fn rewrite_namespace_function_calls(value: &mut Value, context: &CodexToolContext) {
    match value {
        Value::Array(items) => {
            for item in items {
                rewrite_namespace_function_calls(item, context);
            }
        }
        Value::Object(object) => {
            if object.get("type").and_then(Value::as_str) == Some("function_call") {
                rewrite_namespace_function_call(value, context);
            }
        }
        _ => {}
    }
}

fn rewrite_namespace_function_call(value: &mut Value, context: &CodexToolContext) -> bool {
    let Some(object) = value.as_object_mut() else {
        return false;
    };
    let namespace = object
        .get("namespace")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let Some(flat_name) = context
        .chat_name_for_namespace_function(&namespace, &name)
        .map(ToString::to_string)
    else {
        return false;
    };
    object.insert("name".to_string(), json!(flat_name));
    object.remove("namespace");
    true
}

fn rewrite_response_tool_item_with_context(item: &mut Value, context: &CodexToolContext) {
    if item.get("type").and_then(Value::as_str) != Some("function_call") {
        return;
    }
    let chat_name = item
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let Some(spec) = context.lookup_chat_name(&chat_name).cloned() else {
        return;
    };
    let call_id = item
        .get("call_id")
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let status = item
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed")
        .to_string();
    let arguments = item
        .get("arguments")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    *item = match spec.kind {
        CodexToolKind::ToolSearch => json!({
            "type": "tool_search_call",
            "call_id": call_id,
            "status": status,
            "execution": "client",
            "arguments": parse_tool_arguments_object(&arguments)
        }),
        CodexToolKind::Custom => {
            let mut object = Map::new();
            object.insert(
                "id".to_string(),
                json!(responses_custom_tool_call_item_id(&call_id)),
            );
            object.insert("type".to_string(), json!("custom_tool_call"));
            object.insert("status".to_string(), json!(status));
            object.insert("call_id".to_string(), json!(call_id));
            object.insert("name".to_string(), json!(spec.name));
            if let Some(namespace) = spec.namespace {
                object.insert("namespace".to_string(), json!(namespace));
            }
            object.insert(
                "input".to_string(),
                json!(custom_tool_input_from_chat_arguments(&arguments)),
            );
            Value::Object(object)
        }
        CodexToolKind::Namespace | CodexToolKind::Function => {
            let mut object = Map::new();
            object.insert(
                "id".to_string(),
                json!(responses_function_call_item_id(&call_id)),
            );
            object.insert("type".to_string(), json!("function_call"));
            object.insert("status".to_string(), json!(status));
            object.insert("call_id".to_string(), json!(call_id));
            object.insert("name".to_string(), json!(spec.name));
            if let Some(namespace) = spec.namespace {
                object.insert("namespace".to_string(), json!(namespace));
            }
            object.insert("arguments".to_string(), json!(arguments));
            Value::Object(object)
        }
    };
}

fn collect_response_tool(
    tool: &Value,
    seen_identities: &mut HashSet<CodexToolIdentity>,
    out: &mut Vec<PendingCodexTool>,
) {
    match tool {
        Value::String(name) => {
            let name = name.trim();
            if name.is_empty() {
                return;
            }
            let identity = CodexToolIdentity {
                kind: CodexToolKind::Custom,
                namespace: None,
                name: name.to_string(),
            };
            if !seen_identities.insert(identity) {
                return;
            }
            out.push(PendingCodexTool {
                namespace: None,
                name: name.to_string(),
                kind: CodexToolKind::Custom,
                payload: PendingToolPayload::Custom(json!({
                    "type": "custom",
                    "name": name
                })),
            });
        }
        Value::Object(object) => match object.get("type").and_then(Value::as_str) {
            Some("function") => {
                let Some(name) = responses_tool_name(tool) else {
                    return;
                };
                let identity = CodexToolIdentity {
                    kind: CodexToolKind::Function,
                    namespace: None,
                    name: name.clone(),
                };
                if !seen_identities.insert(identity) {
                    return;
                }
                out.push(PendingCodexTool {
                    namespace: None,
                    name,
                    kind: CodexToolKind::Function,
                    payload: PendingToolPayload::Function(tool.clone()),
                });
            }
            Some("custom") => {
                let Some(name) = responses_tool_name(tool) else {
                    return;
                };
                let identity = CodexToolIdentity {
                    kind: CodexToolKind::Custom,
                    namespace: None,
                    name: name.clone(),
                };
                if !seen_identities.insert(identity) {
                    return;
                }
                out.push(PendingCodexTool {
                    namespace: None,
                    name,
                    kind: CodexToolKind::Custom,
                    payload: PendingToolPayload::Custom(tool.clone()),
                });
            }
            Some("tool_search") => {
                let name = TOOL_SEARCH_PROXY_NAME.to_string();
                let identity = CodexToolIdentity {
                    kind: CodexToolKind::ToolSearch,
                    namespace: None,
                    name: name.clone(),
                };
                if !seen_identities.insert(identity) {
                    return;
                }
                out.push(PendingCodexTool {
                    namespace: None,
                    name,
                    kind: CodexToolKind::ToolSearch,
                    payload: PendingToolPayload::ToolSearch,
                });
            }
            Some("namespace") => {
                collect_namespace_tool(tool, true, seen_identities, out);
            }
            _ => {}
        },
        _ => {}
    }
}

fn collect_namespace_tool(
    namespace_tool: &Value,
    include_custom: bool,
    seen_identities: &mut HashSet<CodexToolIdentity>,
    out: &mut Vec<PendingCodexTool>,
) {
    let Some(namespace) =
        normalize_tool_namespace(namespace_tool.get("name").and_then(Value::as_str))
    else {
        return;
    };
    let Some(children) = namespace_tool
        .get("tools")
        .or_else(|| namespace_tool.get("children"))
        .and_then(Value::as_array)
    else {
        return;
    };
    for child in children {
        let kind = match child.get("type").and_then(Value::as_str) {
            Some("function") => CodexToolKind::Function,
            Some("custom") if include_custom => CodexToolKind::Custom,
            _ => continue,
        };
        let Some(name) = responses_tool_name(child) else {
            continue;
        };
        let identity = CodexToolIdentity {
            kind: kind.clone(),
            namespace: Some(namespace.clone()),
            name: name.clone(),
        };
        if !seen_identities.insert(identity) {
            continue;
        }
        let payload = match kind {
            CodexToolKind::Custom => PendingToolPayload::Custom(child.clone()),
            _ => PendingToolPayload::Function(child.clone()),
        };
        out.push(PendingCodexTool {
            namespace: Some(namespace.clone()),
            name,
            kind,
            payload,
        });
    }
}

fn collect_input_declared_tools(
    input: &Value,
    seen_identities: &mut HashSet<CodexToolIdentity>,
    out: &mut Vec<PendingCodexTool>,
) {
    for item in input_items(input) {
        let Some(item_type) = item.get("type").and_then(Value::as_str) else {
            continue;
        };
        if !matches!(item_type, "tool_search_output" | "additional_tools") {
            continue;
        }
        let Some(tools) = item.get("tools").and_then(Value::as_array) else {
            continue;
        };
        for tool in tools {
            collect_response_tool(tool, seen_identities, out);
        }
    }
}

/// A `tool_search_call` can outlive the declaration that produced it (for
/// example a compacted or trimmed history). Validate already happened, so a
/// client call is enough evidence to keep the proxy tool available.
fn collect_orphan_tool_search_call(
    input: &Value,
    seen_identities: &mut HashSet<CodexToolIdentity>,
    out: &mut Vec<PendingCodexTool>,
) {
    let has_client_call = input_items(input).iter().any(|item| {
        item.get("type").and_then(Value::as_str) == Some("tool_search_call")
            && item
                .get("execution")
                .and_then(Value::as_str)
                .is_none_or(|execution| execution == "client")
    });
    if !has_client_call {
        return;
    }
    let name = TOOL_SEARCH_PROXY_NAME.to_string();
    let identity = CodexToolIdentity {
        kind: CodexToolKind::ToolSearch,
        namespace: None,
        name: name.clone(),
    };
    if !seen_identities.insert(identity) {
        return;
    }
    out.push(PendingCodexTool {
        namespace: None,
        name,
        kind: CodexToolKind::ToolSearch,
        payload: PendingToolPayload::ToolSearch,
    });
}

fn validate_tool_search_items(body: &Value) -> Result<(), ProtocolConversionError> {
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        validate_tool_search_declarations(tools)?;
    }
    let Some(input) = body.get("input") else {
        return Ok(());
    };
    for item in input_items(input) {
        let Some(item_type) = item.get("type").and_then(Value::as_str) else {
            continue;
        };
        // Carrier tools are declarations too: a loaded `tool_search` with an
        // explicit non-client execution must fail here instead of being
        // silently rewritten into the client proxy.
        if matches!(item_type, "tool_search_output" | "additional_tools") {
            if let Some(tools) = item.get("tools").and_then(Value::as_array) {
                validate_tool_search_declarations(tools)?;
            }
        }
        if !matches!(item_type, "tool_search_call" | "tool_search_output") {
            continue;
        }
        validate_tool_search_execution(item, item_type)?;
        let call_id = item
            .get("call_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if call_id.is_empty() {
            return Err(ProtocolConversionError::Transform(format!(
                "{item_type} requires a non-empty call_id for client execution"
            )));
        }
        if item_type == "tool_search_call" {
            match item.get("arguments") {
                None | Some(Value::Null) | Some(Value::Object(_)) => {}
                Some(_) => {
                    return Err(ProtocolConversionError::Transform(
                        "tool_search_call arguments must be a JSON object".to_string(),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_tool_search_declarations(tools: &[Value]) -> Result<(), ProtocolConversionError> {
    for tool in tools {
        if tool.get("type").and_then(Value::as_str) == Some("tool_search") {
            validate_tool_search_execution(tool, "tool_search declaration")?;
        }
    }
    Ok(())
}

fn validate_tool_search_execution(
    item: &Value,
    label: &str,
) -> Result<(), ProtocolConversionError> {
    match item.get("execution") {
        // Missing execution was observed from Codex clients and is treated as
        // client-executed, matching cc-switch. Explicit non-client values are
        // never rewritten.
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(execution)) if execution == "client" => Ok(()),
        Some(Value::String(execution)) => Err(ProtocolConversionError::Transform(format!(
            "{label} requests execution {execution:?}, but only client-executed tool_search can be converted"
        ))),
        Some(other) => Err(ProtocolConversionError::Transform(format!(
            "{label} execution must be a string, got {other}"
        ))),
    }
}

fn responses_tool_choice_to_chat(tool_choice: &Value, context: &CodexToolContext) -> Option<Value> {
    match tool_choice {
        Value::Object(object) if object.get("type").and_then(Value::as_str) == Some("function") => {
            let name = object.get("name").and_then(Value::as_str).unwrap_or("");
            let namespace = object.get("namespace").and_then(Value::as_str);
            Some(json!({
                "type": "function",
                "function": {
                    "name": context.chat_name_for_response_function(name, namespace)
                }
            }))
        }
        Value::Object(object)
            if object.get("type").and_then(Value::as_str) == Some("tool_search") =>
        {
            Some(json!({
                "type": "function",
                "function": {
                    "name": context.chat_name_for_response_function(TOOL_SEARCH_PROXY_NAME, None)
                }
            }))
        }
        Value::Object(object) if object.get("type").and_then(Value::as_str) == Some("custom") => {
            let name = object.get("name").and_then(Value::as_str).unwrap_or("");
            let namespace = object.get("namespace").and_then(Value::as_str);
            Some(json!({
                "type": "function",
                "function": {
                    "name": context.chat_name_for_response_function(name, namespace)
                }
            }))
        }
        _ => None,
    }
}

fn responses_tool_name(tool: &Value) -> Option<String> {
    tool.get("function")
        .and_then(|function| function.get("name"))
        .or_else(|| tool.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

fn responses_function_tool_to_chat_tool(tool: &Value, chat_name: &str) -> Option<Value> {
    if tool.get("type").and_then(Value::as_str) != Some("function") {
        return None;
    }

    if let Some(function) = tool.get("function") {
        let mut chat_tool = json!({
            "type": "function",
            "function": function.clone()
        });
        if let Some(object) = chat_tool.get_mut("function").and_then(Value::as_object_mut) {
            let parameters = normalize_chat_function_parameters(object.get("parameters"));
            object.insert("parameters".to_string(), parameters);
            object.insert("name".to_string(), json!(chat_name));
            if let Some(strict) = tool.get("strict").cloned() {
                object.entry("strict".to_string()).or_insert(strict);
            }
        }
        return Some(chat_tool);
    }

    let mut function = json!({
        "name": chat_name,
        "parameters": normalize_chat_function_parameters(tool.get("parameters"))
    });
    if let Some(description) = tool.get("description").filter(|value| !value.is_null()) {
        function["description"] = description.clone();
    }
    if let Some(strict) = tool.get("strict") {
        function["strict"] = strict.clone();
    }
    Some(json!({
        "type": "function",
        "function": function
    }))
}

fn build_custom_chat_tool(tool: &Value, chat_name: &str, namespace: Option<&str>) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": chat_name,
            "description": responses_custom_tool_description(tool, namespace),
            "parameters": {
                "type": "object",
                "properties": {
                    CUSTOM_TOOL_INPUT_FIELD: {
                        "type": "string",
                        "description": CUSTOM_TOOL_INPUT_DESCRIPTION
                    }
                },
                "required": [CUSTOM_TOOL_INPUT_FIELD]
            }
        }
    })
}

fn build_tool_search_chat_tool(chat_name: &str) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": chat_name,
            "description": "Search and load Codex tools, plugins, connectors, and MCP namespaces for the current task.",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search query for tools or connectors to load."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of tool groups to return."
                    }
                },
                "required": ["query"]
            }
        }
    })
}

fn responses_custom_tool_description(tool: &Value, namespace: Option<&str>) -> String {
    let heading = match namespace {
        Some(namespace) => format!("Original tool definition (namespace {namespace:?}):"),
        None => CUSTOM_TOOL_PRESERVED_METADATA_HEADING.to_string(),
    };
    format!("{heading}\n```json\n{}\n```", canonical_json_string(tool))
}

pub fn custom_tool_input_from_chat_arguments(arguments: &str) -> String {
    if arguments.trim().is_empty() {
        return String::new();
    }
    match serde_json::from_str::<Value>(arguments) {
        Ok(Value::Object(object)) => object
            .get(CUSTOM_TOOL_INPUT_FIELD)
            .and_then(Value::as_str)
            .unwrap_or(arguments)
            .to_string(),
        _ => arguments.to_string(),
    }
}

fn parse_tool_arguments_object(arguments: &str) -> Value {
    if arguments.trim().is_empty() {
        return json!({});
    }
    // Never invent a query from malformed JSON: a truncated stream or a
    // provider that emits a bare string must not look like a valid
    // tool_search call.
    serde_json::from_str::<Value>(arguments)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn canonical_json_string(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string())
}

fn responses_function_call_item_id(call_id: &str) -> String {
    if call_id.starts_with("fc") {
        call_id.to_string()
    } else if call_id.is_empty() {
        "fc_0".to_string()
    } else {
        format!("fc_{call_id}")
    }
}

fn responses_custom_tool_call_item_id(call_id: &str) -> String {
    if call_id.starts_with("ctc") {
        call_id.to_string()
    } else if call_id.is_empty() {
        "ctc_0".to_string()
    } else {
        format!("ctc_{call_id}")
    }
}

fn normalize_tool_namespace(namespace: Option<&str>) -> Option<String> {
    namespace
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

fn input_items(input: &Value) -> Vec<&Value> {
    match input {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => vec![input],
        _ => Vec::new(),
    }
}

fn body_declares_tool_types(body: &Value, types: &[&str]) -> bool {
    body.get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| {
            tools.iter().any(|tool| {
                tool.get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|tool_type| types.contains(&tool_type))
            })
        })
}

fn input_has_item_types(body: &Value, types: &[&str]) -> bool {
    body.get("input").is_some_and(|input| {
        input_items(input).iter().any(|item| {
            item.get("type")
                .and_then(Value::as_str)
                .is_some_and(|item_type| types.contains(&item_type))
        })
    })
}

#[cfg(test)]
#[path = "codex_tools_tests.rs"]
mod tests;
