use super::*;
use serde_json::json;

fn tool_names(context: &CodexToolContext) -> Vec<String> {
    context
        .chat_tools()
        .iter()
        .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect()
}

#[test]
fn context_registration_is_deterministic_and_identity_scoped() {
    let body = json!({
        "tools": [
            {
                "type": "function",
                "name": "dup",
                "description": "first",
                "parameters": {"type": "object"}
            },
            {
                "type": "function",
                "name": "dup",
                "description": "second",
                "parameters": {"type": "object"}
            },
            {
                "type": "namespace",
                "name": "ns",
                "tools": [
                    {
                        "type": "function",
                        "name": "fn",
                        "description": "first fn",
                        "parameters": {"type": "object"}
                    },
                    {"type": "custom", "name": "custom", "description": "custom child"}
                ]
            },
            {
                "type": "namespace",
                "name": "ns",
                "tools": [{
                    "type": "function",
                    "name": "fn",
                    "description": "second fn",
                    "parameters": {"type": "object"}
                }]
            },
            {"type": "custom", "name": "top_custom", "description": "top custom"},
            {"type": "tool_search"}
        ]
    });

    let context = build_codex_tool_context_from_request(&body).unwrap();
    assert_eq!(
        tool_names(&context),
        vec!["dup", "ns__fn", "ns__custom", "top_custom", "tool_search"]
    );

    let duplicate = context.lookup_chat_name("dup").unwrap();
    assert_eq!(duplicate.kind, CodexToolKind::Function);
    assert_eq!(context.chat_tools()[0]["function"]["description"], "first");

    let namespace_function = context.lookup_chat_name("ns__fn").unwrap();
    assert_eq!(namespace_function.kind, CodexToolKind::Function);
    let namespace_function_tool = context
        .chat_tools()
        .iter()
        .find(|tool| tool["function"]["name"] == "ns__fn")
        .expect("registered namespace function");
    assert_eq!(
        namespace_function_tool["function"]["description"],
        "first fn"
    );

    let namespace_custom = context.lookup_chat_name("ns__custom").unwrap();
    assert_eq!(namespace_custom.kind, CodexToolKind::Custom);
    assert_eq!(namespace_custom.namespace.as_deref(), Some("ns"));
    assert_eq!(
        context.chat_name_for_response_function("custom", Some("ns")),
        "ns__custom"
    );
    assert_eq!(
        context.chat_name_for_response_function("fn", Some("ns")),
        "ns__fn"
    );
}

#[test]
fn long_top_level_name_uses_stable_disambiguation() {
    let long_name = "x".repeat(80);
    let body = json!({
        "tools": [{
            "type": "function",
            "name": long_name,
            "parameters": {"type": "object"}
        }]
    });

    let context = build_codex_tool_context_from_request(&body).unwrap();
    let names = tool_names(&context);
    assert_eq!(names.len(), 1);
    assert!(names[0].len() <= CHAT_TOOL_NAME_MAX_LEN);
    assert_eq!(
        context.chat_name_for_response_function(&long_name, None),
        names[0]
    );

    let tools = context.ir_tools();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].tool_type, TOOL_TYPE_FUNCTION);
    assert_eq!(tools[0].function.as_ref().unwrap().name, names[0]);
    assert_eq!(
        tools[0].function.as_ref().unwrap().parameters,
        Some(json!({"type": "object"}))
    );
}

#[test]
fn long_name_disambiguation_bumps_past_a_taken_candidate() {
    let long_name = format!("long_{}", "x".repeat(80));
    let first_candidate = disambiguated_tool_name(&long_name, 0);
    let body = json!({
        "tools": [
            {
                "type": "function",
                "name": first_candidate,
                "parameters": {"type": "object"}
            },
            {
                "type": "function",
                "name": long_name,
                "parameters": {"type": "object"}
            }
        ]
    });

    let context = build_codex_tool_context_from_request(&body).unwrap();
    assert_eq!(
        tool_names(&context),
        vec![first_candidate, disambiguated_tool_name(&long_name, 1)]
    );
    assert_eq!(
        context.chat_name_for_response_function(&long_name, None),
        disambiguated_tool_name(&long_name, 1)
    );
}

#[test]
fn different_identities_with_same_wire_name_fail_closed() {
    let function_collision = json!({
        "tools": [
            {"type": "function", "name": "foo__bar", "parameters": {"type": "object"}},
            {"type": "namespace", "name": "foo", "tools": [
                {"type": "function", "name": "bar", "parameters": {"type": "object"}}
            ]}
        ]
    });
    let error = build_codex_tool_context_from_request(&function_collision).unwrap_err();
    assert!(error.to_string().contains("top-level tool"));
    assert!(error.to_string().contains("namespace tool"));
    assert!(error.to_string().contains("foo__bar"));

    let custom_collision = json!({
        "tools": [
            {"type": "custom", "name": "foo__bar", "description": "top custom"},
            {"type": "namespace", "name": "foo", "tools": [
                {"type": "custom", "name": "bar", "description": "ns custom"}
            ]}
        ]
    });
    let error = build_codex_tool_context_from_request(&custom_collision).unwrap_err();
    assert!(error.to_string().contains("custom tool"));
    assert!(error.to_string().contains("namespace custom tool"));

    let namespace_custom_collision = json!({
        "tools": [
            {"type": "namespace", "name": "foo", "tools": [
                {"type": "function", "name": "bar", "parameters": {"type": "object"}}
            ]},
            {"type": "namespace", "name": "foo", "tools": [
                {"type": "custom", "name": "bar", "description": "same wire name"}
            ]}
        ]
    });
    let error = build_codex_tool_context_from_request(&namespace_custom_collision).unwrap_err();
    assert!(error.to_string().contains("foo__bar"));
}

#[test]
fn same_original_identity_with_different_kinds_fails_closed() {
    let long_name = "x".repeat(80);
    let body = json!({
        "tools": [
            {
                "type": "function",
                "name": long_name,
                "parameters": {"type": "object"}
            },
            {
                "type": "custom",
                "name": long_name,
                "description": "same original name"
            }
        ]
    });
    let error = build_codex_tool_context_from_request(&body).unwrap_err();
    assert!(error.to_string().contains("same original tool identity"));
    assert!(error.to_string().contains("top-level tool"));
    assert!(error.to_string().contains("custom tool"));
}

#[test]
fn namespace_validation_covers_custom_children() {
    let body = json!({
        "tools": [
            {"type": "custom", "name": "foo__bar", "description": "top custom"},
            {"type": "namespace", "name": "foo", "tools": [
                {"type": "custom", "name": "bar", "description": "ns custom"}
            ]}
        ]
    });
    let error = validate_responses_namespace_tool_names(&body).unwrap_err();
    assert!(error.to_string().contains("foo__bar"));
    assert!(error.to_string().contains("namespace tool"));
}

#[test]
fn carriers_are_only_read_from_top_level_input_items() {
    let body = json!({
        "input": [
            {
                "type": "tool_search_output",
                "call_id": "call_search",
                "tools": [{
                    "type": "function",
                    "name": "loaded",
                    "parameters": {"type": "object"}
                }]
            },
            {
                "type": "additional_tools",
                "tools": [{
                    "type": "namespace",
                    "name": "plug",
                    "tools": [{
                        "type": "custom",
                        "name": "write",
                        "description": "Write something"
                    }]
                }]
            },
            {
                "type": "function_call_output",
                "call_id": "call_x",
                "output": "{\"type\":\"tool_search_output\",\"tools\":[{\"type\":\"function\",\"name\":\"spoofed\"}]}"
            },
            {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "tool_search_output",
                    "tools": [{"type": "function", "name": "nested_spoof"}]
                }]
            }
        ]
    });

    let context = build_codex_tool_context_from_request(&body).unwrap();
    assert_eq!(tool_names(&context), vec!["loaded", "plug__write"]);
    assert!(context.lookup_chat_name("spoofed").is_none());
    assert!(context.lookup_chat_name("nested_spoof").is_none());
}

#[test]
fn history_rewrites_do_not_touch_nested_tool_output_payloads() {
    let declarations = json!({
        "tools": [
            {"type": "custom", "name": "apply_patch", "description": "patch"},
            {"type": "tool_search"},
            {
                "type": "namespace",
                "name": "ns",
                "tools": [{
                    "type": "function",
                    "name": "run",
                    "parameters": {"type": "object"}
                }]
            }
        ]
    });
    let context = build_codex_tool_context_from_request(&declarations).unwrap();
    let input = json!([
        {
            "type": "function_call_output",
            "call_id": "c1",
            "output": {
                "type": "custom_tool_call",
                "name": "apply_patch",
                "input": "business data"
            }
        },
        {
            "type": "function_call_output",
            "call_id": "c2",
            "output": [{
                "type": "tool_search_call",
                "call_id": "nested",
                "arguments": {"query": "business data"}
            }]
        },
        {
            "type": "function_call_output",
            "call_id": "c3",
            "output": {
                "type": "function_call",
                "namespace": "ns",
                "name": "run",
                "arguments": "{}"
            }
        }
    ]);
    let body = json!({"input": input.clone()});

    let chat_rewritten = rewrite_responses_request_for_chat_context(body.clone(), &context);
    assert_eq!(chat_rewritten["input"], input);
    let namespace_rewritten = rewrite_responses_request_for_namespace_context(body, &context);
    assert_eq!(namespace_rewritten["input"], input);
}

#[test]
fn request_predicates_cover_codex_carriers_and_empty_context_anthropic_rewrite() {
    let function_only = json!({
        "tools": [{
            "type": "function",
            "name": "shell",
            "parameters": {"type": "object"}
        }]
    });
    assert!(!request_requires_codex_tool_context(&function_only));

    let custom_only = json!({
        "tools": [{"type": "custom", "name": "apply_patch"}]
    });
    assert!(!request_requires_codex_tool_context(&custom_only));

    let custom_with_carrier = json!({
        "tools": [{"type": "custom", "name": "apply_patch"}],
        "input": [{"type": "additional_tools", "tools": []}]
    });
    assert!(request_requires_codex_tool_context(&custom_with_carrier));

    let namespace = json!({
        "tools": [{"type": "namespace", "name": "ns", "tools": []}]
    });
    assert!(request_requires_codex_tool_context(&namespace));

    let search_output = json!({
        "input": [{"type": "tool_search_output", "call_id": "c", "tools": []}]
    });
    assert!(request_requires_codex_tool_context(&search_output));

    let search_call_only = json!({
        "input": [{
            "type": "tool_search_call",
            "call_id": "c",
            "execution": "client",
            "arguments": {"query": "x"}
        }]
    });
    assert!(!request_requires_codex_tool_context(&search_call_only));

    // Anthropic has no custom-tool IR extension, so even an empty context
    // (tools: [] and no carriers) still rewrites history: custom calls become
    // function calls with {"input": ...}, namespace names flatten, and long
    // names are disambiguated. The Chat entry point keeps its no-op contract.
    let empty_context = CodexToolContext::default();
    assert!(empty_context.is_empty());
    let long_name = format!("long_{}", "x".repeat(80));
    let patch = "*** Begin Patch\n*** End Patch";
    let original = json!({
        "tools": [],
        "input": [
            {
                "type": "custom_tool_call",
                "call_id": "call_patch",
                "name": "apply_patch",
                "input": patch
            },
            {
                "type": "custom_tool_call_output",
                "call_id": "call_patch",
                "output": "patched"
            },
            {
                "type": "custom_tool_call",
                "call_id": "call_ns_custom",
                "namespace": "ns",
                "name": "write",
                "input": "file body"
            },
            {
                "type": "function_call",
                "call_id": "call_ns_fn",
                "namespace": "ns",
                "name": "run",
                "arguments": "{}"
            },
            {
                "type": "function_call",
                "call_id": "call_long",
                "name": long_name.clone(),
                "arguments": "{}"
            }
        ]
    });

    let chat_noop = rewrite_responses_request_for_chat_context(original.clone(), &empty_context);
    assert_eq!(chat_noop, original);

    let rewritten = rewrite_responses_request_for_anthropic_context(original, &empty_context);
    assert_eq!(rewritten["tools"], json!([]));
    let input = rewritten["input"].as_array().expect("rewritten input");
    assert_eq!(input[0]["type"], "function_call");
    assert_eq!(input[0]["name"], "apply_patch");
    assert!(input[0].get("namespace").is_none());
    assert_eq!(
        input[0]["arguments"],
        serde_json::to_string(&json!({"input": patch})).unwrap()
    );
    assert_eq!(input[1]["type"], "function_call_output");
    assert_eq!(input[1]["call_id"], "call_patch");
    assert_eq!(input[1]["output"], "patched");

    assert_eq!(input[2]["type"], "function_call");
    assert_eq!(input[2]["name"], "ns__write");
    assert!(input[2].get("namespace").is_none());
    assert_eq!(
        input[2]["arguments"],
        serde_json::to_string(&json!({"input": "file body"})).unwrap()
    );

    assert_eq!(input[3]["type"], "function_call");
    assert_eq!(input[3]["name"], "ns__run");

    assert_eq!(input[4]["type"], "function_call");
    let rewritten_long = input[4]["name"].as_str().expect("long name");
    assert_eq!(rewritten_long, disambiguated_tool_name(&long_name, 0));
    assert!(rewritten_long.len() <= CHAT_TOOL_NAME_MAX_LEN);
}

#[test]
fn orphan_client_tool_search_call_keeps_the_proxy_tool() {
    let body = json!({
        "tools": [],
        "input": [{
            "type": "tool_search_call",
            "call_id": "call_search",
            "execution": "client",
            "arguments": {"query": "x"}
        }]
    });
    let context = build_codex_tool_context_from_request(&body).unwrap();
    assert_eq!(tool_names(&context), vec!["tool_search"]);
    assert_eq!(
        context.lookup_chat_name("tool_search").unwrap().kind,
        CodexToolKind::ToolSearch
    );
}

#[test]
fn namespace_tool_choice_degrades_to_auto() {
    let body = json!({
        "model": "model-a",
        "input": "hi",
        "tools": [{
            "type": "namespace",
            "name": "ns",
            "tools": [{
                "type": "function",
                "name": "run",
                "parameters": {"type": "object"}
            }]
        }],
        "tool_choice": {"type": "namespace", "name": "ns"}
    });
    let context = build_codex_tool_context_from_request(&body).unwrap();
    let rewritten = rewrite_responses_tool_choice_for_codex_context(body, &context);
    assert_eq!(rewritten["tool_choice"], "auto");
}

#[test]
fn tool_choice_maps_namespace_custom_and_tool_search() {
    let body = json!({
        "tools": [
            {
                "type": "namespace",
                "name": "ns",
                "tools": [{
                    "type": "custom",
                    "name": "write",
                    "description": "Write a file"
                }]
            },
            {"type": "tool_search"}
        ]
    });
    let context = build_codex_tool_context_from_request(&body).unwrap();

    let custom_choice = rewrite_responses_tool_choice_for_codex_context(
        json!({
            "tool_choice": {
                "type": "custom",
                "name": "write",
                "namespace": "ns"
            }
        }),
        &context,
    );
    assert_eq!(
        custom_choice["tool_choice"]["function"]["name"],
        "ns__write"
    );

    let search_choice = rewrite_responses_tool_choice_for_codex_context(
        json!({"tool_choice": {"type": "tool_search"}}),
        &context,
    );
    assert_eq!(
        search_choice["tool_choice"]["function"]["name"],
        "tool_search"
    );
}

#[test]
fn ir_tools_normalize_missing_function_parameters() {
    let body = json!({
        "tools": [{
            "type": "function",
            "name": "empty_schema",
            "description": "No parameters"
        }]
    });
    let context = build_codex_tool_context_from_request(&body).unwrap();
    let tools = context.ir_tools();
    assert_eq!(tools.len(), 1);
    let function = tools[0].function.as_ref().unwrap();
    assert_eq!(
        function.parameters,
        Some(json!({"type": "object", "properties": {}}))
    );
    assert_eq!(function.strict, None);
}

#[test]
fn tool_choice_maps_long_top_level_function() {
    let long_name = format!("long_{}", "x".repeat(80));
    let body = json!({
        "tools": [{
            "type": "function",
            "name": long_name,
            "parameters": {"type": "object"}
        }],
        "tool_choice": {"type": "function", "name": long_name}
    });
    let context = build_codex_tool_context_from_request(&body).unwrap();
    let wire_name = context.chat_name_for_response_function(&long_name, None);
    assert!(wire_name.len() <= CHAT_TOOL_NAME_MAX_LEN);

    let rewritten = rewrite_responses_tool_choice_for_codex_context(body, &context);
    assert_eq!(rewritten["tool_choice"]["function"]["name"], wire_name);
}

#[test]
fn response_helpers_restore_namespace_custom_and_search() {
    let body = json!({
        "tools": [
            {
                "type": "namespace",
                "name": "ns",
                "tools": [{
                    "type": "custom",
                    "name": "write",
                    "description": "Write a file"
                }]
            },
            {"type": "tool_search"}
        ]
    });
    let context = build_codex_tool_context_from_request(&body).unwrap();

    let custom = response_tool_done_item_from_chat_name(
        "ctc_1",
        "completed",
        "call_write",
        "ns__write",
        "{\"input\":\"file body\"}",
        Some(&context),
    );
    assert_eq!(custom["type"], "custom_tool_call");
    assert_eq!(custom["name"], "write");
    assert_eq!(custom["namespace"], "ns");
    assert_eq!(custom["input"], "file body");

    let search = response_tool_done_item_from_chat_name(
        "fc_1",
        "completed",
        "call_search",
        "tool_search",
        "{\"query\":\"paseo\",\"limit\":3}",
        Some(&context),
    );
    assert_eq!(search["type"], "tool_search_call");
    assert_eq!(search["execution"], "client");
    assert_eq!(search["arguments"], json!({"query": "paseo", "limit": 3}));

    let added = response_tool_added_item_from_chat_name(
        "ctc_1",
        "in_progress",
        "call_write",
        "ns__write",
        Some(&context),
    );
    assert_eq!(added["type"], "custom_tool_call");
    assert_eq!(added["namespace"], "ns");
    assert_eq!(added["input"], "");
}

#[test]
fn ir_tools_preserve_wrapper_schemas() {
    let body = json!({
        "tools": [
            {"type": "custom", "name": "apply_patch", "description": "Apply a patch"},
            {"type": "tool_search"}
        ]
    });
    let context = build_codex_tool_context_from_request(&body).unwrap();
    let tools = context.ir_tools();
    assert_eq!(tools.len(), 2);
    assert!(tools
        .iter()
        .all(|tool| tool.tool_type == TOOL_TYPE_FUNCTION));

    let custom = tools
        .iter()
        .find(|tool| tool.function.as_ref().unwrap().name == "apply_patch")
        .unwrap();
    let function = custom.function.as_ref().unwrap();
    assert!(function.description.contains("Original tool definition"));
    let parameters = function.parameters.as_ref().unwrap();
    assert_eq!(parameters["properties"]["input"]["type"], "string");
    assert_eq!(parameters["required"], json!(["input"]));

    let search = tools
        .iter()
        .find(|tool| tool.function.as_ref().unwrap().name == "tool_search")
        .unwrap();
    let parameters = search
        .function
        .as_ref()
        .unwrap()
        .parameters
        .as_ref()
        .unwrap();
    assert_eq!(parameters["required"], json!(["query"]));
    assert_eq!(parameters["properties"]["limit"]["type"], "integer");
}

#[test]
fn custom_tool_outputs_keep_their_original_shape() {
    let declarations = json!({
        "tools": [{"type": "custom", "name": "apply_patch", "description": "patch"}]
    });
    let context = build_codex_tool_context_from_request(&declarations).unwrap();
    let body = json!({
        "input": [
            {
                "type": "custom_tool_call_output",
                "call_id": "call_blocks",
                "output": [
                    {"type": "input_text", "text": "patched"},
                    {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
                ]
            },
            {
                "type": "custom_tool_call_output",
                "call_id": "call_text",
                "output": "plain text"
            }
        ]
    });

    let rewritten = rewrite_responses_request_for_chat_context(body, &context);
    let input = rewritten["input"].as_array().unwrap();
    assert_eq!(input[0]["type"], "function_call_output");
    assert_eq!(input[0]["call_id"], "call_blocks");
    assert_eq!(
        input[0]["output"],
        json!([
            {"type": "input_text", "text": "patched"},
            {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
        ])
    );
    // The whole item must not be serialized into `output`.
    assert_eq!(input[0].as_object().unwrap().len(), 3);
    assert_eq!(input[1]["type"], "function_call_output");
    assert_eq!(input[1]["call_id"], "call_text");
    assert_eq!(input[1]["output"], "plain text");
}

#[test]
fn malformed_tool_search_arguments_never_become_a_query() {
    assert_eq!(parse_tool_arguments_object(r#"{"query":"rust""#), json!({}));
    assert_eq!(parse_tool_arguments_object(r#""rust""#), json!({}));
    assert_eq!(parse_tool_arguments_object("null"), json!({}));
    assert_eq!(parse_tool_arguments_object("  "), json!({}));
    assert_eq!(
        parse_tool_arguments_object(r#"{"query":"rust","limit":5}"#),
        json!({"query": "rust", "limit": 5})
    );

    let context = build_codex_tool_context_from_request(&json!({
        "tools": [{"type": "tool_search"}]
    }))
    .unwrap();
    let truncated = response_tool_done_item_from_chat_name(
        "item_1",
        "incomplete",
        "call_1",
        "tool_search",
        r#"{"query":"rust""#,
        Some(&context),
    );
    assert_eq!(truncated["type"], "tool_search_call");
    assert_eq!(truncated["arguments"], json!({}));
    assert!(truncated.get("query").is_none());
}

#[test]
fn carrier_tool_search_declarations_are_validated() {
    let server_loaded = json!({
        "input": [{
            "type": "additional_tools",
            "role": "developer",
            "tools": [{"type": "tool_search", "execution": "server"}]
        }]
    });
    let error = build_codex_tool_context_from_request(&server_loaded).unwrap_err();
    assert!(error.to_string().contains("tool_search declaration"));
    assert!(error.to_string().contains("server"));

    let unknown_loaded = json!({
        "input": [{
            "type": "tool_search_output",
            "call_id": "call_search",
            "execution": "client",
            "tools": [{"type": "tool_search", "execution": "future-mode"}]
        }]
    });
    let error = build_codex_tool_context_from_request(&unknown_loaded).unwrap_err();
    assert!(error.to_string().contains("tool_search declaration"));
    assert!(error.to_string().contains("future-mode"));

    let missing_execution_is_client = json!({
        "input": [{
            "type": "additional_tools",
            "tools": [{"type": "tool_search"}]
        }]
    });
    let context = build_codex_tool_context_from_request(&missing_execution_is_client).unwrap();
    assert_eq!(tool_names(&context), vec!["tool_search"]);
}

#[test]
fn builtin_tool_search_and_same_named_function_fail_closed() {
    let body = json!({
        "tools": [
            {"type": "tool_search"},
            {
                "type": "function",
                "name": "tool_search",
                "parameters": {"type": "object"}
            }
        ]
    });
    let error = build_codex_tool_context_from_request(&body).unwrap_err();
    assert!(error
        .to_string()
        .contains("both map to tool name \"tool_search\""));
    assert!(error.to_string().contains("built-in tool"));
    assert!(error.to_string().contains("top-level tool"));
}

#[test]
fn flat_function_tool_omits_null_description_and_uses_chat_schema_normalization() {
    let body = json!({
        "tools": [
            {
                "type": "function",
                "name": "no_desc",
                "description": null,
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "home": {"type": "string", "format": "uri"}
                    }
                }
            },
            {
                "type": "function",
                "name": "with_desc",
                "description": "kept description",
                "parameters": {"type": "object"}
            }
        ]
    });
    let context = build_codex_tool_context_from_request(&body).unwrap();
    let tools = context.chat_tools();
    let no_desc = tools
        .iter()
        .find(|tool| tool["function"]["name"] == "no_desc")
        .expect("flat tool without description");
    assert!(no_desc["function"].get("description").is_none());
    let parameters = &no_desc["function"]["parameters"];
    assert!(parameters["properties"]["home"].get("format").is_none());
    assert_eq!(parameters["required"], json!([]));

    let with_desc = tools
        .iter()
        .find(|tool| tool["function"]["name"] == "with_desc")
        .expect("flat tool with description");
    assert_eq!(
        with_desc["function"]["description"],
        "kept description"
    );
}
