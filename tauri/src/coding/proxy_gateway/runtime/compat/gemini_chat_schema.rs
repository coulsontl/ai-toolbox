//! Chat Completions tool-schema compatibility for Gemini-backed gateways.
//!
//! Gateways that serve Gemini behind a Chat endpoint translate
//! `tools[].function.parameters` into the legacy `functionDeclarations[].parameters`
//! field, whose `enum` only accepts strings. A boolean enum such as
//! `{"type":"boolean","enum":[true]}` (Codex multi-agent `allowAsync`) fails the
//! whole turn (cc-switch 1963028e / #9168 / #10032). The same path also rejects
//! Codex multi-agent v2's non-standard `"encrypted": true` schema marker.
//!
//! Scope is deliberately narrow: schema adaptation runs only when the resolved
//! upstream model is a Gemini model, while the non-standard `encrypted` keyword
//! is removed for every Chat target. All other tool schemas stay byte-identical
//! so prompt-cache prefixes are not disturbed.
//!
//! This is a schema-shape transform, not provider identity inference: it never
//! changes routing, headers, auth or the request body dialect, and the project
//! rule against guessing a provider from a URL/model name for provider
//! behavior still stands.

use serde_json::Value;

/// Keywords whose value is a map from caller-chosen names to schemas.
const SCHEMA_MAP_KEYWORDS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "dependencies",
];

/// Keywords whose value is a single schema (or, for draft-07 `items`, a tuple
/// of schemas).
const SINGLE_SCHEMA_KEYWORDS: &[&str] = &[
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

/// Keywords whose value is a list of schemas.
const SCHEMA_LIST_KEYWORDS: &[&str] = &["prefixItems", "allOf", "anyOf", "oneOf"];

/// The upstream model is a Gemini model. Accepts relay prefixes such as
/// `google/gemini-3.8-flash` and is case-insensitive.
pub(crate) fn is_gemini_model(model: &str) -> bool {
    model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase()
        .starts_with("gemini")
}

/// Adapt Chat `tools[].function.parameters` for a Gemini-backed gateway and
/// drop the non-standard Codex multi-agent v2 `encrypted` marker from every
/// Chat target. Returns how many tool schemas were changed.
pub(crate) fn apply_chat_tool_schema_compat(chat_body: &mut Value) -> usize {
    let adapt_enums = chat_body
        .get("model")
        .and_then(Value::as_str)
        .is_some_and(is_gemini_model);
    let Some(tools) = chat_body.get_mut("tools").and_then(Value::as_array_mut) else {
        return 0;
    };
    let mut changed = 0;
    for tool in tools.iter_mut() {
        let Some(parameters) = tool.pointer_mut("/function/parameters") else {
            continue;
        };
        if rewrite_schema_node(parameters, adapt_enums) > 0 {
            changed += 1;
        }
    }
    changed
}

fn rewrite_schema_node(schema: &mut Value, adapt_enums: bool) -> usize {
    let Value::Object(map) = schema else {
        return 0;
    };
    let mut changed = 0;

    if map.remove("encrypted").is_some() {
        changed += 1;
    }

    if adapt_enums {
        let non_string_values = map
            .get("enum")
            .and_then(Value::as_array)
            .filter(|values| values.iter().any(|value| !value.is_string()))
            .cloned();
        if let Some(values) = non_string_values {
            changed += 1;
            let strings: Vec<Value> = values
                .iter()
                .filter(|value| value.is_string())
                .cloned()
                .collect();
            let string_node = map.get("type").and_then(Value::as_str) == Some("string");
            if string_node && !strings.is_empty() {
                // Non-string members could never match a string anyway.
                map.insert("enum".to_string(), Value::Array(strings));
            } else {
                map.remove("enum");
                if !string_node {
                    let allowed = values
                        .iter()
                        .map(Value::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    let hint = format!("Allowed values: {allowed}");
                    let description = match map.get("description").and_then(Value::as_str) {
                        Some(existing) if !existing.trim().is_empty() => {
                            format!("{existing}\n{hint}")
                        }
                        _ => hint,
                    };
                    map.insert("description".to_string(), Value::String(description));
                }
            }
        }
    }

    for key in SCHEMA_MAP_KEYWORDS {
        if let Some(children) = map.get_mut(*key).and_then(Value::as_object_mut) {
            for child in children.values_mut() {
                changed += rewrite_schema_node(child, adapt_enums);
            }
        }
    }
    for key in SINGLE_SCHEMA_KEYWORDS {
        match map.get_mut(*key) {
            Some(Value::Array(children)) => {
                for child in children {
                    changed += rewrite_schema_node(child, adapt_enums);
                }
            }
            Some(child) => changed += rewrite_schema_node(child, adapt_enums),
            None => {}
        }
    }
    for key in SCHEMA_LIST_KEYWORDS {
        if let Some(children) = map.get_mut(*key).and_then(Value::as_array_mut) {
            for child in children {
                changed += rewrite_schema_node(child, adapt_enums);
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chat_body(model: &str, parameters: Value) -> Value {
        json!({
            "model": model,
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {"name": "t", "parameters": parameters}
            }]
        })
    }

    #[test]
    fn drops_boolean_enum_and_keeps_the_boolean_type() {
        let mut body = chat_body(
            "gemini-3.8-flash",
            json!({
                "type": "object",
                "properties": {"allowAsync": {"type": "boolean", "enum": [true]}},
                "required": ["allowAsync"]
            }),
        );
        assert_eq!(apply_chat_tool_schema_compat(&mut body), 1);
        assert_eq!(
            body["tools"][0]["function"]["parameters"],
            json!({
                "type": "object",
                "properties": {"allowAsync": {
                    "type": "boolean",
                    "description": "Allowed values: true"
                }},
                "required": ["allowAsync"]
            })
        );
    }

    #[test]
    fn appends_hint_to_an_existing_description() {
        let mut body = chat_body(
            "google/Gemini-4-Argon",
            json!({
                "type": "object",
                "properties": {"level": {
                    "type": "integer",
                    "description": "Retry level.",
                    "enum": [1, 2]
                }}
            }),
        );
        assert_eq!(apply_chat_tool_schema_compat(&mut body), 1);
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["properties"]["level"],
            json!({"type": "integer", "description": "Retry level.\nAllowed values: 1, 2"})
        );
    }

    #[test]
    fn keeps_string_members_of_a_mixed_string_enum() {
        let mut body = chat_body(
            "gemini-3.8-flash",
            json!({
                "type": "object",
                "properties": {"mode": {"type": "string", "enum": ["a", 1, "b"]}}
            }),
        );
        assert_eq!(apply_chat_tool_schema_compat(&mut body), 1);
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["properties"]["mode"],
            json!({"type": "string", "enum": ["a", "b"]})
        );
    }

    #[test]
    fn reaches_nested_schema_positions() {
        let mut body = chat_body(
            "gemini-3.8-flash",
            json!({
                "type": "object",
                "properties": {
                    "list": {"type": "array", "items": {"type": "boolean", "enum": [false]}},
                    "choice": {"anyOf": [{"type": "integer", "enum": [0]}, {"type": "string"}]}
                },
                "$defs": {"flag": {"type": "boolean", "enum": [true]}}
            }),
        );
        assert_eq!(apply_chat_tool_schema_compat(&mut body), 1);
        let parameters = &body["tools"][0]["function"]["parameters"];
        assert!(parameters["properties"]["list"]["items"]
            .get("enum")
            .is_none());
        assert!(parameters["properties"]["choice"]["anyOf"][0]
            .get("enum")
            .is_none());
        assert!(parameters["$defs"]["flag"].get("enum").is_none());
    }

    #[test]
    fn leaves_string_enums_parameter_names_and_literal_data_alone() {
        let parameters = json!({
            "type": "object",
            "properties": {
                "unit": {"type": "string", "enum": ["c", "f"]},
                "enum": {"type": "boolean", "default": {"enum": [true]}}
            },
            "required": ["enum"]
        });
        let mut body = chat_body("gemini-3.8-flash", parameters.clone());
        assert_eq!(apply_chat_tool_schema_compat(&mut body), 0);
        assert_eq!(body["tools"][0]["function"]["parameters"], parameters);
    }

    #[test]
    fn other_models_keep_byte_identical_schemas() {
        for model in ["gpt-5.5", "gemma-4-27b", "kimi-k3", "claude-opus-5-5"] {
            let parameters = json!({
                "type": "object",
                "properties": {"allowAsync": {"type": "boolean", "enum": [true]}}
            });
            let mut body = chat_body(model, parameters.clone());
            assert_eq!(apply_chat_tool_schema_compat(&mut body), 0, "{model}");
            assert_eq!(body["tools"][0]["function"]["parameters"], parameters);
        }
    }

    #[test]
    fn removes_the_encrypted_marker_for_every_chat_model() {
        for model in ["gpt-5.5", "gemini-3.8-flash", "kimi-k3"] {
            let mut body = chat_body(
                model,
                json!({
                    "type": "object",
                    "properties": {
                        "message": {"type": "string", "encrypted": true},
                        "encrypted": {"type": "boolean"}
                    }
                }),
            );
            assert_eq!(apply_chat_tool_schema_compat(&mut body), 1, "{model}");
            assert!(
                body["tools"][0]["function"]["parameters"]["properties"]["message"]
                    .get("encrypted")
                    .is_none()
            );
            // A parameter literally named `encrypted` is a property key, not a
            // keyword, and must survive.
            assert_eq!(
                body["tools"][0]["function"]["parameters"]["properties"]["encrypted"],
                json!({"type": "boolean"})
            );
        }
    }
}
