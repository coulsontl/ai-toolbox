//! Normalize function tool JSON Schema roots for strict OpenAI-compatible upstreams.
//!
//! Some Codex / Responses tools carry `parameters: null`, missing `type`, or
//! `type: null`. Strict providers (e.g. DeepSeek) require a root schema of
//! `{"type":"object","properties":{...}}`. Only the tool-root parameters /
//! input_schema object is touched — nested property schemas are not rewritten.
//!
//! Also hosts the shared Codex namespace tool naming helper used by Chat
//! conversion and native Responses passthrough flatten/restore.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// OpenAI Chat tool name length limit (also used for Responses namespace flatten).
pub const CHAT_TOOL_NAME_MAX_LEN: usize = 64;

/// Flatten a namespaced tool into a single Chat/Responses function name.
///
/// Short names use `{namespace}__{name}`; names longer than
/// [`CHAT_TOOL_NAME_MAX_LEN`] are truncated with a stable sha256 suffix so Chat
/// conversion and native Responses passthrough agree.
pub fn flatten_namespace_tool_name(namespace: &str, name: &str) -> String {
    let full_name = format!("{namespace}__{name}");
    if full_name.len() <= CHAT_TOOL_NAME_MAX_LEN {
        return full_name;
    }

    let hash = short_sha256_hex(full_name.as_bytes());
    let suffix = format!("__{hash}");
    let prefix_len = CHAT_TOOL_NAME_MAX_LEN.saturating_sub(suffix.len());
    let mut prefix = String::new();
    for ch in full_name.chars() {
        if prefix.len() + ch.len_utf8() > prefix_len {
            break;
        }
        prefix.push(ch);
    }
    format!("{prefix}{suffix}")
}

/// Build a stable, disambiguated wire name for a top-level tool whose original
/// name exceeds [`CHAT_TOOL_NAME_MAX_LEN`].
///
/// Unlike [`flatten_namespace_tool_name`] this helper has no namespace input;
/// it keeps the longest safe prefix of the original name and appends a sha256
/// suffix. `attempt` is bumped only when two identities would otherwise share
/// the same candidate, so the mapping stays deterministic for a given request.
pub fn disambiguated_tool_name(name: &str, attempt: usize) -> String {
    let seed = if attempt == 0 {
        name.to_string()
    } else {
        format!("{name}#{attempt}")
    };
    let hash = short_sha256_hex(seed.as_bytes());
    let suffix = format!("__{hash}");
    let prefix_len = CHAT_TOOL_NAME_MAX_LEN.saturating_sub(suffix.len());
    let mut prefix = String::new();
    for ch in name.chars() {
        if prefix.len() + ch.len_utf8() > prefix_len {
            break;
        }
        prefix.push(ch);
    }
    format!("{prefix}{suffix}")
}

fn short_sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Normalize a function tool's root `parameters` / `input_schema` value.
///
/// - Missing / null / non-object → `{"type":"object","properties":{}}`
/// - Object whose `type` is missing, null, or not `"object"` → force `type: "object"`
/// - Existing fields (including `oneOf` / `properties`) are preserved
/// - Idempotent when already `type: "object"`
pub fn normalize_function_parameters(parameters: Option<&Value>) -> Value {
    let mut params = match parameters {
        Some(Value::Object(object)) => Value::Object(object.clone()),
        _ => json!({"type": "object", "properties": {}}),
    };
    if let Some(object) = params.as_object_mut() {
        match object.get("type").and_then(Value::as_str) {
            Some("object") => {}
            _ => {
                object.insert("type".to_string(), json!("object"));
            }
        }
    }
    sanitize_schema_required_null_recursive(&mut params);
    params
}

/// Schema keywords whose value is a map of property name → subschema.
const SCHEMA_MAP_KEYWORDS: [&str; 6] = [
    "properties",
    "patternProperties",
    "definitions",
    "$defs",
    "dependentSchemas",
    "dependencies",
];

/// Schema keywords whose value is a single subschema (or, for `items`, an
/// array of subschemas).
const SCHEMA_SINGLE_KEYWORDS: [&str; 12] = [
    "items",
    "additionalItems",
    "contains",
    "propertyNames",
    "additionalProperties",
    "unevaluatedItems",
    "unevaluatedProperties",
    "contentSchema",
    "not",
    "if",
    "then",
    "else",
];

/// Schema keywords whose value is an array of subschemas.
const SCHEMA_ARRAY_KEYWORDS: [&str; 4] = ["prefixItems", "allOf", "anyOf", "oneOf"];

/// Walk only JSON Schema positions, never arbitrary data under `default`,
/// `examples`, `enum`, or `const`.
fn visit_schema_mut(
    value: &mut Value,
    visitor: &mut dyn FnMut(&mut serde_json::Map<String, Value>),
) {
    match value {
        Value::Object(object) => {
            visitor(object);
            for key in SCHEMA_MAP_KEYWORDS {
                if let Some(Value::Object(children)) = object.get_mut(key) {
                    for child in children.values_mut() {
                        visit_schema_mut(child, visitor);
                    }
                }
            }
            for key in SCHEMA_SINGLE_KEYWORDS {
                if let Some(child) = object.get_mut(key) {
                    visit_schema_mut(child, visitor);
                }
            }
            for key in SCHEMA_ARRAY_KEYWORDS {
                if let Some(children) = object.get_mut(key).and_then(Value::as_array_mut) {
                    for child in children {
                        visit_schema_mut(child, visitor);
                    }
                }
            }
        }
        Value::Array(children) => {
            for child in children {
                visit_schema_mut(child, visitor);
            }
        }
        _ => {}
    }
}

/// Recursively remove invalid `required: null` (or non-array `required`) fields
/// emitted by some MCP/Codex schemas that strict OpenAI-compatible upstreams
/// reject with HTTP 400 (cc-switch d5dfa830). Preserves `additionalProperties`.
pub(crate) fn sanitize_schema_required_null_recursive(value: &mut Value) {
    visit_schema_mut(value, &mut |object| {
        if object
            .get("required")
            .is_some_and(|required| !required.is_array())
        {
            object.remove("required");
        }
    });
}

/// Remove `"format": "uri"` from every schema node while keeping other
/// formats. Literal data under `default` / `examples` / `enum` / `const` is
/// left untouched.
pub(crate) fn strip_uri_format_recursive(value: &mut Value) {
    visit_schema_mut(value, &mut |object| {
        if object.get("format").and_then(Value::as_str) == Some("uri") {
            object.remove("format");
        }
    });
}

/// Some strict Chat Completions providers reject a closed object schema
/// (`additionalProperties: false`) that omits `required`; add `"required": []`.
pub(crate) fn ensure_required_for_closed_objects_recursive(value: &mut Value) {
    visit_schema_mut(value, &mut |object| {
        if !object.contains_key("required")
            && object.get("additionalProperties") == Some(&Value::Bool(false))
        {
            object.insert("required".to_string(), json!([]));
        }
    });
}

/// Normalize Chat Completions function parameters, including provider-specific
/// cleanups that do not belong in the shared/Anthropic schema path.
pub(crate) fn normalize_chat_function_parameters(parameters: Option<&Value>) -> Value {
    let mut params = normalize_function_parameters(parameters);
    strip_uri_format_recursive(&mut params);
    ensure_required_for_closed_objects_recursive(&mut params);
    params
}

pub(crate) fn normalize_chat_function_parameters_owned(parameters: Option<Value>) -> Value {
    match parameters {
        Some(value) => normalize_chat_function_parameters(Some(&value)),
        None => normalize_chat_function_parameters(None),
    }
}

/// Normalize Responses function parameters (drop `format: "uri"` only).
pub(crate) fn normalize_responses_function_parameters_owned(parameters: Option<Value>) -> Value {
    let mut params = normalize_function_parameters_owned(parameters);
    strip_uri_format_recursive(&mut params);
    params
}

/// Convenience for owned optional parameters (e.g. IR `Option<Value>`).
pub fn normalize_function_parameters_owned(parameters: Option<Value>) -> Value {
    match parameters {
        Some(value) => normalize_function_parameters(Some(&value)),
        None => normalize_function_parameters(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn null_or_missing_becomes_empty_object_schema() {
        assert_eq!(
            normalize_function_parameters(None),
            json!({"type": "object", "properties": {}})
        );
        assert_eq!(
            normalize_function_parameters(Some(&Value::Null)),
            json!({"type": "object", "properties": {}})
        );
    }

    #[test]
    fn non_object_becomes_empty_object_schema() {
        assert_eq!(
            normalize_function_parameters(Some(&json!(["x"]))),
            json!({"type": "object", "properties": {}})
        );
        assert_eq!(
            normalize_function_parameters(Some(&json!("string"))),
            json!({"type": "object", "properties": {}})
        );
    }

    #[test]
    fn forces_type_object_while_preserving_properties() {
        let input = json!({
            "type": null,
            "properties": {"city": {"type": "string"}}
        });
        let output = normalize_function_parameters(Some(&input));
        assert_eq!(output["type"], "object");
        assert_eq!(output["properties"]["city"]["type"], "string");
    }

    #[test]
    fn missing_type_forces_object_and_keeps_one_of() {
        let input = json!({
            "oneOf": [
                {"type": "object", "properties": {"a": {"type": "string"}}},
                {"type": "object", "properties": {"b": {"type": "number"}}}
            ]
        });
        let output = normalize_function_parameters(Some(&input));
        assert_eq!(output["type"], "object");
        assert_eq!(output["oneOf"].as_array().map(|items| items.len()), Some(2));
    }

    #[test]
    fn already_object_schema_is_idempotent() {
        let input = json!({
            "type": "object",
            "properties": {"q": {"type": "string"}},
            "required": ["q"]
        });
        assert_eq!(normalize_function_parameters(Some(&input)), input);
        assert_eq!(
            normalize_function_parameters(Some(&normalize_function_parameters(Some(&input)))),
            input
        );
    }

    #[test]
    fn owned_helper_matches_borrowed() {
        let input = json!({"type": null, "properties": {}});
        assert_eq!(
            normalize_function_parameters_owned(Some(input.clone())),
            normalize_function_parameters(Some(&input))
        );
        assert_eq!(
            normalize_function_parameters_owned(None),
            normalize_function_parameters(None)
        );
    }

    #[test]
    fn required_null_sanitization_covers_full_schema_keyword_set() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "a": {"type": "object", "required": null}
            },
            "patternProperties": {
                "^x": {"required": "bad"}
            },
            "definitions": {
                "d": {"required": null}
            },
            "$defs": {
                "e": {"required": null}
            },
            "dependentSchemas": {
                "a": {"required": null}
            },
            "dependencies": {
                "a": {"type": "object", "required": null}
            },
            "items": [
                {"required": null},
                {"required": null}
            ],
            "additionalItems": {"required": null},
            "contains": {"required": null},
            "propertyNames": {"required": null},
            "additionalProperties": {"required": null},
            "unevaluatedItems": {"required": null},
            "unevaluatedProperties": {"required": null},
            "contentSchema": {"required": null},
            "not": {"required": null},
            "if": {"required": null},
            "then": {"required": null},
            "else": {"required": null},
            "prefixItems": [{"required": null}],
            "allOf": [{"required": null}],
            "anyOf": [{"required": null}],
            "oneOf": [{"required": null}],
            "default": {"required": null},
            "examples": [{"required": null}],
            "enum": [{"required": null}],
            "const": {"required": null}
        });
        sanitize_schema_required_null_recursive(&mut schema);

        assert!(schema["properties"]["a"].get("required").is_none());
        assert!(schema["patternProperties"]["^x"].get("required").is_none());
        assert!(schema["definitions"]["d"].get("required").is_none());
        assert!(schema["$defs"]["e"].get("required").is_none());
        assert!(schema["dependentSchemas"]["a"].get("required").is_none());
        assert!(schema["dependencies"]["a"].get("required").is_none());
        assert!(schema["items"][0].get("required").is_none());
        assert!(schema["items"][1].get("required").is_none());
        for key in [
            "additionalItems",
            "contains",
            "propertyNames",
            "additionalProperties",
            "unevaluatedItems",
            "unevaluatedProperties",
            "contentSchema",
            "not",
            "if",
            "then",
            "else",
        ] {
            assert!(schema[key].get("required").is_none(), "keyword {key}");
        }
        for key in ["prefixItems", "allOf", "anyOf", "oneOf"] {
            assert!(schema[key][0].get("required").is_none(), "keyword {key}");
        }
        // Literal data under default / examples / enum / const is never schema.
        assert_eq!(schema["default"], json!({"required": null}));
        assert_eq!(schema["examples"], json!([{"required": null}]));
        assert_eq!(schema["enum"], json!([{"required": null}]));
        assert_eq!(schema["const"], json!({"required": null}));
    }

    #[test]
    fn chat_normalizer_strips_uri_format_and_adds_required_for_closed_objects_only() {
        let input = json!({
            "type": "object",
            "properties": {
                "url": {"type": "string", "format": "uri"},
                "when": {"type": "string", "format": "date-time"},
                "closed": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "inner": {"type": "string", "format": "uri"}
                    }
                },
                "open": {"type": "object", "additionalProperties": true},
                "withRequired": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["x"],
                    "properties": {"x": {"type": "string"}}
                },
                "literal": {
                    "type": "object",
                    "default": {"additionalProperties": false, "format": "uri"}
                }
            },
            "additionalProperties": false
        });

        let normalized = normalize_chat_function_parameters(Some(&input));
        assert_eq!(normalized["required"], json!([]));
        assert!(normalized["properties"]["url"].get("format").is_none());
        assert_eq!(normalized["properties"]["when"]["format"], "date-time");
        assert_eq!(normalized["properties"]["closed"]["required"], json!([]));
        assert!(normalized["properties"]["closed"]["properties"]["inner"]
            .get("format")
            .is_none());
        assert!(normalized["properties"]["open"].get("required").is_none());
        assert_eq!(normalized["properties"]["withRequired"]["required"], json!(["x"]));
        assert_eq!(
            normalized["properties"]["literal"]["default"],
            json!({"additionalProperties": false, "format": "uri"})
        );

        // The shared normalizer used by Anthropic/Gemini stays untouched.
        let shared = normalize_function_parameters(Some(&input));
        assert_eq!(shared["properties"]["url"]["format"], "uri");
        assert!(shared.get("required").is_none());
        assert!(shared["properties"]["closed"].get("required").is_none());
    }

    #[test]
    fn responses_normalizer_strips_uri_without_adding_required_arrays() {
        let input = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "url": {"type": "string", "format": "uri"},
                "email": {"type": "string", "format": "email"}
            }
        });
        let normalized = normalize_responses_function_parameters_owned(Some(input));
        assert!(normalized.get("required").is_none());
        assert!(normalized["properties"]["url"].get("format").is_none());
        assert_eq!(normalized["properties"]["email"]["format"], "email");
    }
}
