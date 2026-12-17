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

use serde_json::{json, Map, Value};

/// Placeholder Gemini documents for skipping thought-signature validation
/// when the original signature cannot be recovered (affects model quality).
pub(in crate::coding::proxy_gateway::runtime) const GEMINI_SKIP_THOUGHT_SIGNATURE: &str =
    "skip_thought_signature_validator";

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
pub(in crate::coding::proxy_gateway::runtime) fn is_gemini_model(model: &str) -> bool {
    let trimmed = model.trim();
    trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase()
        .starts_with("gemini")
}

/// Whether the model is Gemini 3 or newer. These versions require thought
/// signatures on replayed tool calls. Accepts relay prefixes such as
/// `google/gemini-3-pro-preview` and is case-insensitive; the numeric major
/// version decides (so `gemini-3.8-flash`, `gemini-4-argon`, and `gemini-10`
/// match while `gemini-2.5-pro` and `gemma-4-27b` do not).
pub(in crate::coding::proxy_gateway::runtime) fn is_gemini_3_or_newer_chat_model(
    model: &str,
) -> bool {
    let trimmed = model.trim();
    let name = trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();
    let Some(version) = name.strip_prefix("gemini-") else {
        return false;
    };
    version
        .split(|character: char| !character.is_ascii_digit())
        .next()
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major >= 3)
}

/// Fill Gemini's skip-signature placeholder on the first tool call of each
/// assistant step after the last user message when that call has no non-empty
/// `extra_content.google.thought_signature`. Existing signatures are kept and
/// parallel trailing calls are left untouched. Returns how many calls were
/// filled; non-Gemini-3+ models leave the body byte-identical.
pub(in crate::coding::proxy_gateway::runtime) fn fill_gemini_thought_signature_fallback(
    chat_body: &mut Value,
    upstream_model_id: &str,
) -> usize {
    if !is_gemini_3_or_newer_chat_model(upstream_model_id) {
        return 0;
    }
    let Some(messages) = chat_body.get_mut("messages").and_then(Value::as_array_mut) else {
        return 0;
    };
    let turn_start = messages
        .iter()
        .rposition(|message| message.get("role").and_then(Value::as_str) == Some("user"))
        .map_or(0, |index| index + 1);
    let mut filled = 0;
    for message in &mut messages[turn_start..] {
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(first_call) = message
            .get_mut("tool_calls")
            .and_then(Value::as_array_mut)
            .and_then(|calls| calls.first_mut())
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        let has_signature = first_call
            .get("extra_content")
            .and_then(|extra| extra.pointer("/google/thought_signature"))
            .and_then(Value::as_str)
            .is_some_and(|signature| !signature.is_empty());
        if has_signature {
            continue;
        }
        let extra = first_call
            .entry("extra_content".to_string())
            .or_insert_with(|| json!({}));
        if !extra.is_object() {
            *extra = json!({});
        }
        let google = extra
            .as_object_mut()
            .expect("extra_content is an object")
            .entry("google".to_string())
            .or_insert_with(|| json!({}));
        if !google.is_object() {
            *google = json!({});
        }
        if let Some(google) = google.as_object_mut() {
            google.insert(
                "thought_signature".to_string(),
                Value::String(GEMINI_SKIP_THOUGHT_SIGNATURE.to_string()),
            );
        }
        filled += 1;
    }
    filled
}

/// Rewrite every `$ref`-with-siblings node inside `tools[].function.parameters`
/// of a Chat Completions body for Moonshot/Kimi's JSON Schema validator.
/// Returns how many tools had their schema changed.
pub(in crate::coding::proxy_gateway::runtime) fn wrap_moonshot_ref_siblings_in_chat_tools(
    chat_body: &mut Value,
) -> usize {
    let Some(tools) = chat_body.get_mut("tools").and_then(Value::as_array_mut) else {
        return 0;
    };
    let mut changed = 0;
    for tool in tools.iter_mut() {
        let Some(parameters) = tool
            .get_mut("function")
            .and_then(|function| function.get_mut("parameters"))
        else {
            continue;
        };
        if wrap_ref_siblings_in_schema(parameters) > 0 {
            changed += 1;
        }
    }
    changed
}

/// Walk a JSON Schema through schema-valued keywords only and move every
/// `$ref` that has sibling keywords into `allOf`. Returns the number of nodes
/// rewritten. Data-valued keywords (`default`, `examples`, `enum`, `const`)
/// and unknown keywords such as `x-…` extensions are never entered.
fn wrap_ref_siblings_in_schema(schema: &mut Value) -> usize {
    let Value::Object(map) = schema else {
        return 0;
    };
    let mut rewritten = 0;
    if map.len() > 1 && map.get("$ref").is_some_and(Value::is_string) {
        move_ref_into_all_of(map);
        rewritten += 1;
    }
    for (key, child) in map.iter_mut() {
        let key = key.as_str();
        if SCHEMA_MAP_KEYWORDS.contains(&key) {
            if let Value::Object(entries) = child {
                rewritten += entries
                    .values_mut()
                    .map(wrap_ref_siblings_in_schema)
                    .sum::<usize>();
            }
        } else if SCHEMA_LIST_KEYWORDS.contains(&key) {
            if let Value::Array(entries) = child {
                rewritten += entries
                    .iter_mut()
                    .map(wrap_ref_siblings_in_schema)
                    .sum::<usize>();
            }
        } else if SINGLE_SCHEMA_KEYWORDS.contains(&key) {
            match child {
                // Draft-07 tuple validation: `items` may be an array of schemas.
                Value::Array(entries) => {
                    rewritten += entries
                        .iter_mut()
                        .map(wrap_ref_siblings_in_schema)
                        .sum::<usize>();
                }
                other => rewritten += wrap_ref_siblings_in_schema(other),
            }
        }
    }
    rewritten
}

fn move_ref_into_all_of(map: &mut Map<String, Value>) {
    let Some(reference) = map.remove("$ref") else {
        return;
    };
    let branch = json!({ "$ref": reference });
    match map.get_mut("allOf") {
        Some(Value::Array(branches)) => branches.push(branch),
        _ => {
            map.insert("allOf".to_string(), Value::Array(vec![branch]));
        }
    }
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

    #[test]
    fn detects_gemini_models_and_numeric_version_threshold() {
        for model in [
            "gemini-3-pro-preview",
            "google/gemini-3.8-flash",
            "GOOGLE/GEMINI-3.1-PRO",
            "gemini-4-argon",
            "gemini-10",
            " gemini-3 ",
        ] {
            assert!(is_gemini_model(model), "{model}");
            assert!(is_gemini_3_or_newer_chat_model(model), "{model}");
        }
        for model in [
            "gemini-2.5-pro",
            "models/gemini-2.0-flash",
            "gemini-foo",
            "gemma-4-27b",
            "gpt-5.5",
            "kimi-k3",
            "claude-opus-5-5",
            "",
        ] {
            assert!(!is_gemini_3_or_newer_chat_model(model), "{model}");
        }
        for model in ["gpt-5.5", "gemma-4-27b", "kimi-k3", "claude-opus-5-5"] {
            assert!(!is_gemini_model(model), "{model}");
        }
    }

    fn assistant_call(id: &str, extra: Option<Value>) -> Value {
        let mut call = json!({
            "id": id,
            "type": "function",
            "function": {"name": "exec_command", "arguments": "{}"}
        });
        if let Some(extra) = extra {
            call["extra_content"] = extra;
        }
        call
    }

    #[test]
    fn gemini_fallback_fills_first_call_of_each_current_turn_step() {
        let signed = json!({"google": {"thought_signature": "sig-real"}});
        let mut body = json!({
            "model": "gemini-4-argon",
            "messages": [
                {"role": "user", "content": "old turn"},
                {"role": "assistant", "tool_calls": [assistant_call("call_old", None)]},
                {"role": "tool", "tool_call_id": "call_old", "content": "x"},
                {"role": "user", "content": "current turn"},
                {"role": "assistant", "tool_calls": [
                    assistant_call("call_1", None),
                    assistant_call("call_2", None)
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "a"},
                {"role": "tool", "tool_call_id": "call_2", "content": "b"},
                {"role": "assistant", "tool_calls": [assistant_call("call_3", Some(signed.clone()))]},
                {"role": "tool", "tool_call_id": "call_3", "content": "c"}
            ]
        });

        assert_eq!(
            fill_gemini_thought_signature_fallback(&mut body, "gemini-4-argon"),
            1
        );
        let messages = body["messages"].as_array().unwrap();
        // Previous turns are not validated and stay untouched.
        assert!(messages[1]["tool_calls"][0].get("extra_content").is_none());
        assert_eq!(
            messages[4]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            GEMINI_SKIP_THOUGHT_SIGNATURE
        );
        // Parallel trailing calls are left untouched.
        assert!(messages[4]["tool_calls"][1].get("extra_content").is_none());
        // Real signatures are preserved.
        assert_eq!(messages[7]["tool_calls"][0]["extra_content"], signed);
    }

    #[test]
    fn gemini_fallback_skips_non_gemini_3_models_without_touching_body() {
        for model in ["gemini-2.5-pro", "gpt-5.5", "glm-5.3", "gemma-4-27b", ""] {
            let mut body = json!({
                "model": model,
                "messages": [
                    {"role": "user", "content": "hi"},
                    {"role": "assistant", "tool_calls": [assistant_call("call_1", None)]}
                ]
            });
            let before = body.to_string();
            assert_eq!(
                fill_gemini_thought_signature_fallback(&mut body, model),
                0,
                "{model}"
            );
            assert_eq!(body.to_string(), before, "{model}");
            assert!(body["messages"][1]["tool_calls"][0]
                .get("extra_content")
                .is_none());
        }
    }

    #[test]
    fn gemini_fallback_accepts_relay_prefixes_and_repairs_bad_extra_content() {
        let mut body = json!({
            "model": "google/gemini-3-pro-preview",
            "messages": [
                {"role": "assistant", "tool_calls": [
                    assistant_call("call_1", Some(json!("not-an-object"))),
                    assistant_call("call_2", None)
                ]},
                {"role": "assistant", "tool_calls": [
                    assistant_call("call_3", Some(json!({"google": {"thought_signature": ""}})))
                ]},
                {"role": "assistant", "content": "no tool calls"},
                {"role": "assistant", "tool_calls": []}
            ]
        });
        assert_eq!(
            fill_gemini_thought_signature_fallback(&mut body, "GOOGLE/GEMINI-3-PRO-PREVIEW"),
            2
        );
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(
            messages[0]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            GEMINI_SKIP_THOUGHT_SIGNATURE
        );
        assert!(messages[0]["tool_calls"][1].get("extra_content").is_none());
        assert_eq!(
            messages[1]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            GEMINI_SKIP_THOUGHT_SIGNATURE
        );
        assert!(messages[2].get("tool_calls").is_none());
        assert!(messages[3]["tool_calls"].as_array().unwrap().is_empty());
    }

    fn desktop_like_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "prompt": { "$ref": "#/$defs/__schema20", "description": "Prompt to run" },
                "mode": { "type": "string", "enum": ["fast", "slow"] }
            },
            "required": ["prompt"],
            "$defs": {
                "__schema20": { "$ref": "#/$defs/__schema2", "type": "string", "minLength": 1 },
                "__schema2": { "type": "string" }
            }
        })
    }

    fn has_ref_with_siblings(value: &Value) -> bool {
        match value {
            Value::Object(map) => {
                (map.len() > 1 && map.contains_key("$ref"))
                    || map.values().any(has_ref_with_siblings)
            }
            Value::Array(items) => items.iter().any(has_ref_with_siblings),
            _ => false,
        }
    }

    #[test]
    fn moonshot_wraps_ref_siblings_in_properties_and_defs() {
        let mut body = json!({
            "model": "kimi-k3",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {"name": "automation_update", "parameters": desktop_like_schema()}
            }]
        });
        assert_eq!(wrap_moonshot_ref_siblings_in_chat_tools(&mut body), 1);
        let schema = &body["tools"][0]["function"]["parameters"];
        assert_eq!(
            schema,
            &json!({
                "type": "object",
                "properties": {
                    "prompt": {
                        "description": "Prompt to run",
                        "allOf": [{ "$ref": "#/$defs/__schema20" }]
                    },
                    "mode": { "type": "string", "enum": ["fast", "slow"] }
                },
                "required": ["prompt"],
                "$defs": {
                    "__schema20": {
                        "type": "string",
                        "minLength": 1,
                        "allOf": [{ "$ref": "#/$defs/__schema2" }]
                    },
                    "__schema2": { "type": "string" }
                }
            })
        );
        assert!(!has_ref_with_siblings(schema));

        // Idempotent: a second pass changes nothing.
        let snapshot = body.clone();
        assert_eq!(wrap_moonshot_ref_siblings_in_chat_tools(&mut body), 0);
        assert_eq!(body, snapshot);
    }

    #[test]
    fn moonshot_leaves_bare_refs_and_ref_free_schemas_untouched() {
        for schema in [
            json!({
                "type": "object",
                "properties": {
                    "a": { "$ref": "#/$defs/A" },
                    "b": { "type": "integer", "minimum": 0 }
                },
                "$defs": { "A": { "type": "string" } }
            }),
            json!({
                "type": "object",
                "properties": { "a": { "type": "string" } }
            }),
        ] {
            let mut body = chat_body("kimi-k3", schema.clone());
            assert_eq!(wrap_moonshot_ref_siblings_in_chat_tools(&mut body), 0);
            assert_eq!(body["tools"][0]["function"]["parameters"], schema);
        }
    }

    #[test]
    fn moonshot_appends_ref_to_existing_all_of_and_handles_root_ref() {
        let mut body = chat_body(
            "kimi-k3",
            json!({
                "allOf": [{ "type": "string" }],
                "$ref": "#/$defs/A",
                "description": "d"
            }),
        );
        assert_eq!(wrap_moonshot_ref_siblings_in_chat_tools(&mut body), 1);
        assert_eq!(
            body["tools"][0]["function"]["parameters"],
            json!({
                "allOf": [{ "type": "string" }, { "$ref": "#/$defs/A" }],
                "description": "d"
            })
        );

        let mut body = chat_body(
            "kimi-k3",
            json!({
                "type": "object",
                "$ref": "#/$defs/Root",
                "$defs": { "Root": { "properties": { "a": { "type": "string" } } } }
            }),
        );
        assert_eq!(wrap_moonshot_ref_siblings_in_chat_tools(&mut body), 1);
        assert_eq!(
            body["tools"][0]["function"]["parameters"],
            json!({
                "type": "object",
                "$defs": { "Root": { "properties": { "a": { "type": "string" } } } },
                "allOf": [{ "$ref": "#/$defs/Root" }]
            })
        );
    }

    #[test]
    fn moonshot_does_not_enter_data_values_or_unknown_keywords() {
        let original = json!({
            "type": "object",
            "properties": {
                // A property literally named `$ref` is a property, not a reference.
                "$ref": { "type": "string", "description": "literal name" },
                "cfg": {
                    "type": "object",
                    "default": { "$ref": "literal", "note": "data" },
                    "examples": [{ "$ref": "literal", "note": "data" }],
                    "enum": [{ "$ref": "literal", "note": "data" }],
                    "const": { "$ref": "literal", "note": "data" },
                    "x-vendor": { "$ref": "literal", "note": "data" }
                }
            }
        });
        let mut body = chat_body("kimi-k3", original.clone());
        assert_eq!(wrap_moonshot_ref_siblings_in_chat_tools(&mut body), 0);
        assert_eq!(body["tools"][0]["function"]["parameters"], original);
    }

    #[test]
    fn moonshot_only_rewrites_chat_tool_function_parameters() {
        let sibling_schema = json!({ "$ref": "#/$defs/A", "description": "sibling" });
        let mut body = json!({
            "tools": [
                {
                    "type": "function",
                    "function": {"name": "one", "parameters": sibling_schema.clone()}
                },
                {
                    "type": "function",
                    "function": {"name": "two", "parameters": {"type": "string"}}
                },
                {
                    "type": "custom",
                    "parameters": sibling_schema.clone()
                }
            ],
            "messages": [{"role": "user", "content": "hi", "parameters": sibling_schema.clone()}]
        });
        assert_eq!(wrap_moonshot_ref_siblings_in_chat_tools(&mut body), 1);
        assert_eq!(
            body["tools"][0]["function"]["parameters"],
            json!({
                "description": "sibling",
                "allOf": [{ "$ref": "#/$defs/A" }]
            })
        );
        assert_eq!(body["tools"][1]["function"]["parameters"], json!({"type": "string"}));
        assert_eq!(body["tools"][2]["parameters"], sibling_schema);
        assert_eq!(body["messages"][0]["parameters"], sibling_schema);

        // Missing tools/messages are unaffected.
        let mut body = json!({"model": "kimi-k3"});
        assert_eq!(wrap_moonshot_ref_siblings_in_chat_tools(&mut body), 0);
    }
}
