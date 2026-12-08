use super::commands::persona_rollback_targets;
use super::import::{
    apply_github_mirror, detect_personas_dir, github_ref_candidates, import_from_local_dir,
    import_from_local_dir_with_source, import_from_markdown, parse_github_source,
    parse_persona_markdown,
    resolve_agent_purge_home, resolve_github_mirror, resolve_import_mirror,
    MAX_GITHUB_PERSONA_FILES, MAX_GITHUB_PERSONA_FILE_BYTES,
};
use super::push::{
    local_backup_content, persona_push_content, PromptPresetView, BUILTIN_PROMPT_TARGETS,
    GROK_PROMPT_MAX_CHARS,
};
use super::runtime::PersonaRuntime;
use super::rewrite::{build_persona_preview, rewrite_body_for_protocol, strip_identity};
use super::store::*;
use super::types::*;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::db::helpers::db_put;
use crate::db::schema::{DbTable, PluginEntityKind};
use crate::db::SqliteDbState;
use serde_json::{json, Value};

fn sample_persona(id: &str, name: &str, body: &str) -> PersonaRecord {
    PersonaRecord {
        id: id.to_string(),
        name: name.to_string(),
        body: body.to_string(),
        ..Default::default()
    }
}

fn rewrite_with_anthropic(body: &mut Value, mode: &str, position: &str) -> bool {
    rewrite_body_for_protocol(
        AiProtocol::AnthropicMessages,
        body,
        "PERSONA",
        mode,
        position,
    )
}

fn persona_settings(
    enabled: bool,
    apply_target: PersonaApplyTarget,
    synced: &[&str],
) -> PersonaSettings {
    PersonaSettings {
        enabled,
        apply_target,
        sync_prompt_clis: synced.iter().map(|key| key.to_string()).collect(),
        ..Default::default()
    }
}

#[test]
fn persona_ids_are_strictly_validated() {
    for valid in ["neutral", "A.b_c-9", "x", "0persona"] {
        assert!(
            validate_persona_id(valid).is_ok(),
            "{valid} should be valid"
        );
    }
    let too_long = "a".repeat(65);
    for invalid in [
        "",
        "..",
        "active",
        ".active",
        "-leading",
        "a..b",
        "bad space",
        too_long.as_str(),
    ] {
        assert!(
            validate_persona_id(invalid).is_err(),
            "{invalid} should be rejected"
        );
    }

    let db = SqliteDbState::in_memory_for_test().unwrap();
    assert!(upsert_persona(&db, sample_persona("active", "Reserved", "body")).is_err());
    assert!(upsert_persona(&db, sample_persona("bad..id", "Bad", "body")).is_err());
}

#[test]
fn frontmatter_is_stripped_before_saving() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let saved = upsert_persona(
        &db,
        PersonaRecord {
            id: "alpha".to_string(),
            name: " Alpha ".to_string(),
            body: "---\nname: ignored\n---\n\n  Real body  \n".to_string(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(saved.name, "Alpha");
    assert_eq!(saved.body, "Real body");
    assert_eq!(saved.source, PERSONA_SOURCE_MANUAL);
    assert_eq!(strip_frontmatter("---\r\nid: x\r\n---\r\n Body "), "Body");
    assert_eq!(strip_frontmatter("plain body  "), "plain body");
}

#[test]
fn ordinary_markdown_rules_are_not_frontmatter() {
    // Plain `---` separators (no YAML mapping) must survive verbatim, both on
    // save and on import: truncating them silently dropped the first section.
    for raw in [
        "---\n第一节\n---\n第二节",
        "---\n第一节\n----\n第二节",
        "---\nid: x\n---not-a-close\nbody",
    ] {
        assert_eq!(strip_frontmatter(raw), raw.trim(), "{raw:?}");
    }

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let saved = upsert_persona(
        &db,
        sample_persona("rules", "Rules", "---\n第一节\n---\n第二节"),
    )
    .unwrap();
    assert_eq!(saved.body, "---\n第一节\n---\n第二节");

    // CRLF frontmatter still strips, and a valid YAML block still parses.
    assert_eq!(
        strip_frontmatter("---\r\nid: crlf\r\n---\r\n Body "),
        "Body"
    );
    let parsed = parse_persona_markdown(
        "---\r\nid: imported\r\nname: Imported\r\n---\r\nBody",
        "fallback",
    );
    assert_eq!(parsed.id, "imported");
    assert_eq!(parsed.name, "Imported");
    assert_eq!(parsed.body, "Body");

    // A delimiter block without fields stays part of the body.
    let plain = parse_persona_markdown("---\n第一节\n---\n第二节", "fallback");
    assert_eq!(plain.id, "fallback");
    assert_eq!(plain.body, "---\n第一节\n---\n第二节");
}

#[test]
fn an_empty_database_seeds_neutral_and_terse() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let personas = list_personas(&db).unwrap();
    assert_eq!(personas.len(), 2);
    assert_eq!(personas[0].id, "neutral");
    assert_eq!(personas[0].name, "中性模板");
    assert_eq!(personas[0].sort_order, Some(0));
    assert_eq!(personas[1].id, "terse");
    assert_eq!(personas[1].name, "极简");
    assert_eq!(personas[1].sort_order, Some(1));
    assert!(personas
        .iter()
        .all(|persona| persona.source == PERSONA_SOURCE_BUILTIN));

    let settings = get_persona_settings(&db).unwrap();
    assert!(!settings.enabled);
    assert_eq!(settings.active_persona_id.as_deref(), Some("neutral"));
    assert_eq!(settings.default_mode, PersonaMode::Replace);
    assert_eq!(settings.append_position, PersonaAppendPosition::Prepend);
    assert_eq!(settings.scope_mode, PersonaScopeMode::All);
    assert!(settings.show_in_tray);
    assert_eq!(settings.github_mirror, "");
}

#[test]
fn upsert_preserves_created_at_and_delete_repairs_settings() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    list_personas(&db).unwrap();

    let created = upsert_persona(
        &db,
        PersonaRecord {
            id: "alpha".to_string(),
            name: "Alpha".to_string(),
            body: "Alpha body".to_string(),
            sort_order: Some(9),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!created.created_at.is_empty());
    assert!(!created.updated_at.is_empty());

    let updated = upsert_persona(
        &db,
        PersonaRecord {
            id: "alpha".to_string(),
            name: "Alpha renamed".to_string(),
            body: "Alpha body v2".to_string(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(updated.created_at, created.created_at);
    assert_eq!(updated.sort_order, Some(9));

    upsert_persona(
        &db,
        PersonaRecord {
            id: "beta".to_string(),
            name: "Beta".to_string(),
            body: "Beta body".to_string(),
            sort_order: Some(-1),
            ..Default::default()
        },
    )
    .unwrap();
    let ordered = list_personas(&db).unwrap();
    let ids = ordered
        .iter()
        .map(|persona| persona.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["beta", "neutral", "terse", "alpha"]);

    save_persona_settings(
        &db,
        json!({
            "enabled": true,
            "activePersonaId": "beta",
            "overrides": {
                "claude": { "personaId": "beta", "mode": "strict" },
                "codex": { "mode": "append" }
            }
        }),
    )
    .unwrap();

    assert!(delete_persona(&db, "beta").unwrap());
    assert!(get_persona(&db, "beta").unwrap().is_none());
    let settings = get_persona_settings(&db).unwrap();
    assert_eq!(settings.active_persona_id.as_deref(), Some("neutral"));
    assert!(!settings.overrides.contains_key("claude"));
    assert!(settings.overrides.contains_key("codex"));
    assert!(!delete_persona(&db, "missing").unwrap());
}

#[test]
fn markdown_frontmatter_supplies_identity_fields() {
    let parsed = parse_persona_markdown(
        "---\nid: My Persona\nname: \"Smart One\"\ndescription: 'A desc'\norder: 7\n---\nBody\n",
        "fallback",
    );
    assert_eq!(parsed.id, "my-persona");
    assert_eq!(parsed.name, "Smart One");
    assert_eq!(parsed.description, "A desc");
    assert_eq!(parsed.sort_order, Some(7));
    assert_eq!(parsed.body, "Body");

    let titled = parse_persona_markdown("---\ntitle: Titled\ndesc: D\n---\nhello", "file-name");
    assert_eq!(titled.id, "file-name");
    assert_eq!(titled.name, "Titled");
    assert_eq!(titled.description, "D");
    assert!(titled.sort_order.is_none());

    let reserved = parse_persona_markdown("---\nid: active\n---\nbody", "fallback-id");
    assert_eq!(reserved.id, "fallback-id");
}

#[test]
fn frontmatter_keeps_harness_model_and_unknown_metadata() {
    let parsed = parse_persona_markdown(
        "---\nid: scout\nharness: [codex, \"claude*\"]\nmodel: gpt-5*\nvendor: acme\ntier: 2\n---\nBody",
        "fallback",
    );
    assert_eq!(parsed.harness, vec!["codex", "claude*"]);
    assert_eq!(parsed.model, vec!["gpt-5*"]);
    assert_eq!(
        parsed.extra_meta,
        Some(json!({ "vendor": "acme", "tier": 2 }))
    );

    let scalar = parse_persona_markdown(
        "---\nharness: codex\nmodel: [\"gpt-*\"]\n---\nBody",
        "fallback",
    );
    assert_eq!(scalar.harness, vec!["codex"]);
    assert_eq!(scalar.model, vec!["gpt-*"]);
    assert!(scalar.extra_meta.is_none());

    let nested = parse_persona_markdown(
        "---\nname: Nested\nmeta:\n  vendor: acme\n  tags: [a, b]\nnotes: |\n  line1\n  line2\n---\nBody",
        "fallback",
    );
    let extra = nested.extra_meta.expect("nested extra metadata");
    assert_eq!(extra["meta"]["vendor"], "acme");
    assert_eq!(extra["meta"]["tags"], json!(["a", "b"]));
    assert!(extra["notes"]
        .as_str()
        .expect("multiline notes")
        .contains("line1"));

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let result = import_from_markdown(
        &db,
        Some("scouted".to_string()),
        None,
        None,
        "---\nharness: [codex]\nmodel: gpt-5*\nvendor: acme\n---\nScout body",
        false,
    )
    .unwrap();
    assert_eq!(result.total, 1);
    let saved = get_persona(&db, "scouted").unwrap().unwrap();
    assert_eq!(saved.harness, vec!["codex"]);
    assert_eq!(saved.model, vec!["gpt-5*"]);
    assert_eq!(saved.extra_meta, Some(json!({ "vendor": "acme" })));
}

#[test]
fn empty_persona_bodies_and_last_persona_deletion_are_rejected() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    list_personas(&db).unwrap();
    let error = upsert_persona(&db, sample_persona("blank", "Blank", "  \n ")).unwrap_err();
    assert!(error.contains("body cannot be empty"), "{error}");

    assert!(delete_persona(&db, "terse").unwrap());
    let error = delete_persona(&db, "neutral").unwrap_err();
    assert!(error.contains("last remaining persona"), "{error}");
    assert!(get_persona(&db, "neutral").unwrap().is_some());
}

#[test]
fn batch_delete_personas_falls_back_once_clears_overrides_and_guards_last() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    list_personas(&db).unwrap();
    upsert_persona(&db, sample_persona("alpha", "Alpha", "Alpha body")).unwrap();
    upsert_persona(&db, sample_persona("beta", "Beta", "Beta body")).unwrap();

    // Empty or unknown ids are a safe no-op.
    assert_eq!(delete_personas(&db, &[]).unwrap(), 0);
    assert_eq!(
        delete_personas(&db, &["missing".to_string(), "  ".to_string()]).unwrap(),
        0
    );

    // Deleting every persona must fail atomically without touching any row.
    let all_ids = vec![
        "neutral".to_string(),
        "terse".to_string(),
        "alpha".to_string(),
        "beta".to_string(),
        "alpha".to_string(),
    ];
    let error = delete_personas(&db, &all_ids).unwrap_err();
    assert!(error.contains("at least one persona must remain"), "{error}");
    assert_eq!(list_personas(&db).unwrap().len(), 4);

    // Activate alpha and point overrides at alpha, terse and beta.
    save_persona_settings(
        &db,
        json!({
            "activePersonaId": "alpha",
            "overrides": {
                "claude": { "personaId": "alpha" },
                "codex": { "personaId": "terse" },
                "gemini": { "personaId": "beta" }
            }
        }),
    )
    .unwrap();

    // Deleting active alpha + neutral + terse in one batch leaves beta,
    // falls back directly to beta, and keeps only gemini's override.
    let deleted = delete_personas(
        &db,
        &[
            "alpha".to_string(),
            "neutral".to_string(),
            "terse".to_string(),
            "alpha".to_string(),
            "missing".to_string(),
        ],
    )
    .unwrap();
    assert_eq!(deleted, 3);
    let remaining = list_personas(&db).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, "beta");

    let settings = get_persona_settings(&db).unwrap();
    assert_eq!(settings.active_persona_id.as_deref(), Some("beta"));
    assert!(!settings.overrides.contains_key("claude"));
    assert!(!settings.overrides.contains_key("codex"));
    assert_eq!(
        settings
            .overrides
            .get("gemini")
            .and_then(|entry| entry.persona_id.as_deref()),
        Some("beta")
    );
}

#[test]
fn overwrite_guard_rejects_existing_ids() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    list_personas(&db).unwrap();
    let duplicate = sample_persona("neutral", "Hijack", "Body");
    let error = upsert_persona_with_options(&db, duplicate.clone(), false).unwrap_err();
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(
        get_persona(&db, "neutral").unwrap().unwrap().name,
        "中性模板"
    );

    let saved = upsert_persona_with_options(&db, duplicate, true).unwrap();
    assert_eq!(saved.name, "Hijack");
}

#[test]
fn strip_identity_removes_self_identification_and_pi_docs() {
    assert_eq!(
        strip_identity("You are Claude Code.\nKeep this line\n你是 Gemini 助手\n你好"),
        "Keep this line\n你好"
    );
    assert_eq!(
        strip_identity("You are a helpful assistant."),
        "You are a helpful assistant."
    );

    let docs = "intro\n\n<docs>\nPi documentation (read only when the user asks about pi)\nmore\n</docs>\n\noutro";
    let stripped = strip_identity(docs);
    assert!(!stripped.contains("Pi documentation"));
    assert!(stripped.contains("intro"));
    assert!(stripped.contains("outro"));

    let bare = "intro\nPi documentation (read only when the user asks about pi) and following related cross-references.\ntail";
    assert_eq!(strip_identity(bare), "intro\n\ntail");
}

#[test]
fn anthropic_rewrites_keep_non_text_blocks_and_cache_control() {
    let mut body = json!({
        "system": [
            { "type": "text", "text": "You are Claude Code.", "cache_control": { "type": "ephemeral" } },
            { "type": "image", "source": { "data": "x" } },
            { "type": "text", "text": "Host rule" }
        ],
        "model": "m",
        "stream": true,
        "tools": [{ "name": "t" }]
    });
    assert!(rewrite_with_anthropic(&mut body, "strict", "prepend"));
    let blocks = body["system"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["text"], "PERSONA");
    assert_eq!(blocks[0]["cache_control"]["type"], "ephemeral");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(body["model"], "m");
    assert_eq!(body["stream"], true);
    assert_eq!(body["tools"], json!([{ "name": "t" }]));

    let mut replace_body = json!({
        "system": [
            { "type": "text", "text": "You are Claude Code." },
            { "type": "image" },
            { "type": "text", "text": "Host rule" }
        ]
    });
    assert!(rewrite_with_anthropic(
        &mut replace_body,
        "replace",
        "prepend"
    ));
    let blocks = replace_body["system"].as_array().unwrap();
    // The identity-only block is dropped instead of leaving an empty text block
    // that Anthropic would reject with a 400.
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0]["text"], "PERSONA");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[2]["text"], "Host rule");

    let mut prepend_body = json!({ "system": "Host" });
    assert!(rewrite_with_anthropic(
        &mut prepend_body,
        "append",
        "prepend"
    ));
    assert_eq!(
        prepend_body["system"],
        json!([
            { "type": "text", "text": "PERSONA" },
            { "type": "text", "text": "Host" }
        ])
    );

    let mut append_body = json!({ "system": "Host" });
    assert!(rewrite_with_anthropic(&mut append_body, "append", "append"));
    assert_eq!(append_body["system"][1]["text"], "PERSONA");

    // `replace` ignores append_position: the persona always leads.
    let mut replace_with_append_position = json!({ "system": "Host" });
    assert!(rewrite_with_anthropic(
        &mut replace_with_append_position,
        "replace",
        "append"
    ));
    assert_eq!(replace_with_append_position["system"][0]["text"], "PERSONA");
    assert_eq!(replace_with_append_position["system"][1]["text"], "Host");

    // Strict copies cache_control from the first text block that has it,
    // not merely from the first text block.
    let mut later_cache_control = json!({
        "system": [
            { "type": "text", "text": "first" },
            { "type": "text", "text": "second", "cache_control": { "type": "ephemeral" } }
        ]
    });
    assert!(rewrite_with_anthropic(
        &mut later_cache_control,
        "strict",
        "prepend"
    ));
    assert_eq!(
        later_cache_control["system"][0]["cache_control"]["type"],
        "ephemeral"
    );
}

#[test]
fn anthropic_replace_migrates_cache_control_from_dropped_empty_blocks() {
    let mut body = json!({
        "system": [
            {
                "type": "text",
                "text": "You are Claude Code.",
                "cache_control": { "type": "ephemeral", "ttl": 300 }
            }
        ]
    });
    assert!(rewrite_with_anthropic(&mut body, "replace", "prepend"));
    let blocks = body["system"].as_array().unwrap();
    assert_eq!(blocks.len(), 1, "empty identity block must be removed");
    assert_eq!(blocks[0]["text"], "PERSONA");
    assert_eq!(blocks[0]["cache_control"]["type"], "ephemeral");
    assert_eq!(blocks[0]["cache_control"]["ttl"], 300);
}

#[test]
fn openai_chat_rewrites_preserve_the_first_system_role() {
    let mut strict_body = json!({
        "messages": [
            { "role": "system", "content": "You are Claude Code." },
            { "role": "developer", "content": "dev rule" },
            { "role": "user", "content": "hi" }
        ],
        "model": "m",
        "stream": true
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiChat,
        &mut strict_body,
        "PERSONA",
        "strict",
        "prepend"
    ));
    let messages = strict_body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], "PERSONA");
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(strict_body["model"], "m");

    let mut developer_body = json!({
        "messages": [
            { "role": "developer", "name": "codex", "content": "You are Codex." },
            { "role": "system", "content": "sys" },
            { "role": "user", "content": "hi" }
        ]
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiChat,
        &mut developer_body,
        "PERSONA",
        "strict",
        "prepend"
    ));
    let messages = developer_body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "developer");
    assert_eq!(messages[0]["name"], "codex");
    assert_eq!(messages[0]["content"], "PERSONA");

    let mut replace_body = json!({
        "messages": [
            { "role": "system", "content": "You are Claude Code.\nKeep me." },
            { "role": "user", "content": "hi" }
        ]
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiChat,
        &mut replace_body,
        "PERSONA",
        "replace",
        "prepend"
    ));
    assert_eq!(
        replace_body["messages"][0]["content"],
        "PERSONA\n\nKeep me."
    );

    let mut append_body = json!({
        "messages": [{ "role": "system", "content": "Host" }]
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiChat,
        &mut append_body,
        "PERSONA",
        "append",
        "append"
    ));
    assert_eq!(append_body["messages"][0]["content"], "Host\n\nPERSONA");

    let mut no_system = json!({ "messages": [{ "role": "user", "content": "hi" }] });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiChat,
        &mut no_system,
        "PERSONA",
        "append",
        "append"
    ));
    assert_eq!(no_system["messages"][0]["role"], "system");
    assert_eq!(no_system["messages"][0]["content"], "PERSONA");
    assert_eq!(no_system["messages"][1]["role"], "user");
}

#[test]
fn openai_chat_replace_handles_every_system_message_and_array_content() {
    let mut body = json!({
        "messages": [
            {
                "role": "system",
                "content": [
                    {
                        "type": "text",
                        "text": "You are Claude Code.",
                        "cache_control": { "type": "ephemeral" }
                    },
                    { "type": "text", "text": "Keep me" }
                ]
            },
            { "role": "developer", "content": "You are Codex." },
            { "role": "developer", "content": "Second rule" },
            { "role": "user", "content": "hi" }
        ]
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiChat,
        &mut body,
        "PERSONA",
        "replace",
        "prepend"
    ));
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    let first_content = messages[0]["content"].as_array().unwrap();
    assert_eq!(first_content.len(), 2);
    assert_eq!(first_content[0]["text"], "PERSONA");
    assert_eq!(
        first_content[0]["cache_control"]["type"], "ephemeral",
        "cache_control must move to the persona block"
    );
    assert_eq!(first_content[1]["text"], "Keep me");
    // The identity-only developer message is removed, not left as "".
    assert_eq!(messages[1]["role"], "developer");
    assert_eq!(messages[1]["content"], "Second rule");
    assert_eq!(messages[2]["role"], "user");

    let mut append_array = json!({
        "messages": [{
            "role": "system",
            "content": [
                { "type": "text", "text": "Host", "cache_control": { "type": "ephemeral" } }
            ]
        }]
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiChat,
        &mut append_array,
        "PERSONA",
        "append",
        "append"
    ));
    let content = append_array["messages"][0]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["text"], "Host");
    assert_eq!(content[0]["cache_control"]["type"], "ephemeral");
    assert_eq!(content[1]["text"], "PERSONA");

    // Rewriting an already-persona strict body is a no-op.
    let mut noop = json!({
        "messages": [{ "role": "system", "content": "PERSONA" }]
    });
    assert!(!rewrite_body_for_protocol(
        AiProtocol::OpenAiChat,
        &mut noop,
        "PERSONA",
        "strict",
        "prepend"
    ));
}

#[test]
fn openai_responses_handles_instructions_and_input_systems() {
    let mut strict_body = json!({
        "instructions": "You are Codex.\nRule",
        "input": [{ "role": "user", "content": "hi" }],
        "model": "m",
        "stream": true
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiResponses,
        &mut strict_body,
        "PERSONA",
        "strict",
        "prepend"
    ));
    assert_eq!(strict_body["instructions"], "PERSONA");
    assert_eq!(strict_body["model"], "m");

    let mut replace_body = json!({ "instructions": "You are Codex.\nRule" });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiResponses,
        &mut replace_body,
        "PERSONA",
        "replace",
        "prepend"
    ));
    assert_eq!(replace_body["instructions"], "PERSONA\n\nRule");

    let mut append_body = json!({ "instructions": "Host" });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiResponses,
        &mut append_body,
        "PERSONA",
        "append",
        "append"
    ));
    assert_eq!(append_body["instructions"], "Host\n\nPERSONA");

    // Codex sends both `instructions` and `input[].role = "developer"`.
    // Strict must clear the duplicated host instruction from `input[]`.
    let mut developer_body = json!({
        "instructions": "You are Codex.",
        "input": [
            { "role": "developer", "content": "You are Codex." },
            { "role": "user", "content": "hi" }
        ]
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiResponses,
        &mut developer_body,
        "PERSONA",
        "strict",
        "prepend"
    ));
    let items = developer_body["input"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["role"], "user");
    assert_eq!(developer_body["instructions"], "PERSONA");

    // `replace` strips host identity from input system messages and removes
    // the ones that become empty.
    let mut replace_developer = json!({
        "instructions": "You are Codex.\nRule",
        "input": [
            { "role": "developer", "content": "You are Codex." },
            { "role": "developer", "content": "Keep" },
            { "role": "user", "content": "hi" }
        ]
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiResponses,
        &mut replace_developer,
        "PERSONA",
        "replace",
        "prepend"
    ));
    assert_eq!(replace_developer["instructions"], "PERSONA\n\nRule");
    let items = replace_developer["input"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["content"], "Keep");
    assert_eq!(items[1]["role"], "user");

    // An empty `instructions` string must not short-circuit input processing.
    let mut empty_instructions = json!({
        "instructions": "",
        "input": [{ "role": "system", "content": "You are Codex.\nKeep" }]
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiResponses,
        &mut empty_instructions,
        "PERSONA",
        "replace",
        "prepend"
    ));
    assert_eq!(
        empty_instructions["input"][0]["content"],
        "PERSONA\n\nKeep"
    );

    let mut empty_instructions_append = json!({
        "instructions": "",
        "input": [{ "role": "developer", "content": "Host" }]
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiResponses,
        &mut empty_instructions_append,
        "PERSONA",
        "append",
        "append"
    ));
    assert_eq!(
        empty_instructions_append["input"][0]["content"],
        "Host\n\nPERSONA"
    );

    let mut input_body = json!({
        "input": [
            { "role": "developer", "content": "You are Codex." },
            { "role": "system", "content": "sys" },
            { "role": "user", "content": "hi" }
        ]
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiResponses,
        &mut input_body,
        "PERSONA",
        "strict",
        "prepend"
    ));
    let items = input_body["input"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["role"], "user");
    assert_eq!(input_body["instructions"], "PERSONA");

    let mut empty_body = json!({
        "input": [{ "role": "user", "content": "hi" }]
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::OpenAiResponses,
        &mut empty_body,
        "PERSONA",
        "replace",
        "prepend"
    ));
    assert_eq!(empty_body["instructions"], "PERSONA");
    assert_eq!(empty_body["input"][0]["role"], "user");
}

#[test]
fn gemini_rewrites_support_both_keys_and_keep_non_text_parts() {
    let mut camel_body = json!({
        "systemInstruction": {
            "role": "system",
            "parts": [
                { "text": "You are Gemini." },
                { "inlineData": { "mimeType": "text/plain" } }
            ]
        },
        "contents": []
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::GeminiNative,
        &mut camel_body,
        "PERSONA",
        "strict",
        "prepend"
    ));
    let parts = camel_body["systemInstruction"]["parts"]
        .as_array()
        .unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["text"], "PERSONA");
    assert!(parts[1].get("inlineData").is_some());
    assert_eq!(camel_body["systemInstruction"]["role"], "system");

    let mut snake_body = json!({
        "system_instruction": { "parts": [{ "text": "You are Gemini." }] }
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::GeminiNative,
        &mut snake_body,
        "PERSONA",
        "replace",
        "prepend"
    ));
    assert!(snake_body.get("systemInstruction").is_none());
    let parts = snake_body["system_instruction"]["parts"]
        .as_array()
        .unwrap();
    // Empty text parts are filtered instead of serializing `{"text": ""}`.
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["text"], "PERSONA");

    let mut replace_with_non_text = json!({
        "systemInstruction": {
            "parts": [
                { "text": "You are Gemini." },
                { "inlineData": { "mimeType": "text/plain" } }
            ]
        }
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::GeminiNative,
        &mut replace_with_non_text,
        "PERSONA",
        "replace",
        "prepend"
    ));
    let parts = replace_with_non_text["systemInstruction"]["parts"]
        .as_array()
        .unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["text"], "PERSONA");
    assert!(parts[1].get("inlineData").is_some());

    let mut append_body = json!({
        "systemInstruction": { "parts": [{ "text": "Host" }] }
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::GeminiNative,
        &mut append_body,
        "PERSONA",
        "append",
        "append"
    ));
    let parts = append_body["systemInstruction"]["parts"]
        .as_array()
        .unwrap();
    assert_eq!(parts[0]["text"], "Host");
    assert_eq!(parts[1]["text"], "PERSONA");

    // A null camelCase key must not shadow a real snake_case one.
    let mut null_camel = json!({
        "systemInstruction": null,
        "system_instruction": { "parts": [{ "text": "Host" }] }
    });
    assert!(rewrite_body_for_protocol(
        AiProtocol::GeminiNative,
        &mut null_camel,
        "PERSONA",
        "strict",
        "prepend"
    ));
    assert!(null_camel["systemInstruction"].is_null());
    assert_eq!(
        null_camel["system_instruction"]["parts"][0]["text"],
        "PERSONA"
    );
}

#[test]
fn rewrites_reject_non_objects_empty_personas_and_off() {
    let mut array_body = json!([{ "role": "user" }]);
    assert!(!rewrite_body_for_protocol(
        AiProtocol::OpenAiChat,
        &mut array_body,
        "PERSONA",
        "replace",
        "prepend"
    ));
    let mut body = json!({ "messages": [] });
    assert!(!rewrite_body_for_protocol(
        AiProtocol::OpenAiChat,
        &mut body,
        "   ",
        "replace",
        "prepend"
    ));
    assert!(!rewrite_body_for_protocol(
        AiProtocol::OpenAiChat,
        &mut body,
        "PERSONA",
        "off",
        "prepend"
    ));
}

#[test]
fn runtime_respects_scope_overrides_and_subagents() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    list_personas(&db).unwrap();
    upsert_persona(&db, sample_persona("alt", "Alt", "ALT BODY")).unwrap();
    let runtime = PersonaRuntime::new();

    save_persona_settings(
        &db,
        json!({
            "enabled": true,
            "activePersonaId": "neutral",
            "scopeMode": "include",
            "scopeTargets": ["claude"]
        }),
    )
    .unwrap();
    runtime.refresh(&db).unwrap();
    let raw =
        br#"{"messages":[{"role":"system","content":"Host"},{"role":"user","content":"hi"}]}"#;
    assert!(runtime
        .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
        .is_some());
    assert!(runtime
        .apply_gateway_persona_rewrite("codex", false, AiProtocol::OpenAiChat, "", raw)
        .is_none());

    save_persona_settings(
        &db,
        json!({ "scopeMode": "exclude", "scopeTargets": ["codex"] }),
    )
    .unwrap();
    runtime.refresh(&db).unwrap();
    assert!(runtime
        .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
        .is_some());
    assert!(runtime
        .apply_gateway_persona_rewrite("codex", false, AiProtocol::OpenAiChat, "", raw)
        .is_none());

    save_persona_settings(
        &db,
        json!({
            "scopeMode": "all",
            "skipSubagents": true,
            "overrides": {
                "claude": { "personaId": "alt", "mode": "strict" },
                "codex": { "mode": "off" }
            }
        }),
    )
    .unwrap();
    runtime.refresh(&db).unwrap();
    let result = runtime
        .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
        .unwrap();
    assert_eq!(result.persona_id, "alt");
    assert_eq!(result.mode, "strict");
    let rewritten: Value = serde_json::from_slice(&result.body).unwrap();
    assert_eq!(rewritten["messages"][0]["content"], "ALT BODY");
    assert!(runtime
        .apply_gateway_persona_rewrite("claude", true, AiProtocol::OpenAiChat, "", raw)
        .is_none());
    assert!(runtime
        .apply_gateway_persona_rewrite("codex", false, AiProtocol::OpenAiChat, "", raw)
        .is_none());
}

#[test]
fn runtime_short_circuits_disabled_off_and_bad_json() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let runtime = PersonaRuntime::new();
    runtime.refresh(&db).unwrap();
    let raw = br#"{"messages":[{"role":"user","content":"hi"}]}"#;
    assert!(runtime
        .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
        .is_none());

    save_persona_settings(&db, json!({ "enabled": true })).unwrap();
    runtime.refresh(&db).unwrap();
    let result = runtime
        .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
        .unwrap();
    assert_eq!(result.persona_name, "中性模板");

    save_persona_settings(&db, json!({ "defaultMode": "off" })).unwrap();
    runtime.refresh(&db).unwrap();
    assert!(runtime
        .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
        .is_none());

    save_persona_settings(&db, json!({ "defaultMode": "replace" })).unwrap();
    runtime.refresh(&db).unwrap();
    assert!(runtime
        .apply_gateway_persona_rewrite(
            "claude",
            false,
            AiProtocol::OpenAiChat,
            "",
            b"{not json"
        )
        .is_none());
    assert!(runtime
        .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", b"[1,2,3]")
        .is_none());
}

#[test]
fn runtime_refresh_keeps_cache_and_enabled_state_on_read_errors() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    save_persona_settings(&db, json!({ "enabled": true })).unwrap();
    let runtime = PersonaRuntime::new();
    runtime.refresh(&db).unwrap();
    assert!(runtime.is_enabled());

    // Inject a corrupt persona row so the next refresh fails during parsing.
    db.with_conn(|conn| {
        db_put(
            conn,
            DbTable::PluginEntity(PluginEntityKind::Persona),
            "broken",
            &json!({ "name": "Broken" }),
        )
    })
    .unwrap();
    assert!(runtime.refresh(&db).is_err());
    assert!(
        runtime.is_enabled(),
        "a transient read error must not disable the engine"
    );
    let raw = br#"{"messages":[{"role":"user","content":"hi"}]}"#;
    assert!(
        runtime
            .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
            .is_some(),
        "the last known-good cache must stay in use"
    );
}

#[test]
fn runtime_auto_matches_explicit_harness_and_model_metadata() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    list_personas(&db).unwrap();
    for (id, harness, model) in [
        ("codex-persona", vec!["codex"], vec![]),
        ("gpt-persona", vec![], vec!["GPT-5*"]),
        ("combo-persona", vec!["code*"], vec!["gpt-5*"]),
        ("wildcard-persona", vec!["*"], vec![]),
    ] {
        upsert_persona(
            &db,
            PersonaRecord {
                id: id.to_string(),
                name: id.to_string(),
                body: format!("{id} body"),
                harness: harness.into_iter().map(str::to_string).collect(),
                model: model.into_iter().map(str::to_string).collect(),
                ..Default::default()
            },
        )
        .unwrap();
    }
    save_persona_settings(
        &db,
        json!({
            "enabled": true,
            "activePersonaId": "neutral",
            "defaultMode": "strict",
        }),
    )
    .unwrap();
    let runtime = PersonaRuntime::new();
    runtime.refresh(&db).unwrap();
    let raw = br#"{"messages":[{"role":"user","content":"hi"}]}"#;

    // Explicit model outranks explicit harness, and both outrank nothing.
    let result = runtime
        .apply_gateway_persona_rewrite("codex", false, AiProtocol::OpenAiChat, "gpt-5.1", raw)
        .unwrap();
    assert_eq!(result.persona_id, "combo-persona");

    let result = runtime
        .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "gpt-5.1", raw)
        .unwrap();
    assert_eq!(result.persona_id, "gpt-persona");

    // The wildcard-only persona scores 0 and never displaces `active`.
    let result = runtime
        .apply_gateway_persona_rewrite(
            "claude",
            false,
            AiProtocol::OpenAiChat,
            "claude-sonnet",
            raw,
        )
        .unwrap();
    assert_eq!(result.persona_id, "neutral");

    // A per-target override still wins over automatic matching.
    save_persona_settings(
        &db,
        json!({ "overrides": { "codex": { "personaId": "terse" } } }),
    )
    .unwrap();
    runtime.refresh(&db).unwrap();
    let result = runtime
        .apply_gateway_persona_rewrite("codex", false, AiProtocol::OpenAiChat, "gpt-5.1", raw)
        .unwrap();
    assert_eq!(result.persona_id, "terse");
}

#[test]
fn grok_push_content_is_truncated_on_character_boundaries() {
    let long = "汉".repeat(GROK_PROMPT_MAX_CHARS + 1);
    let (content, truncated) = persona_push_content("grok", &long);
    assert!(truncated);
    assert_eq!(content.chars().count(), GROK_PROMPT_MAX_CHARS);
    assert_eq!(content, "汉".repeat(GROK_PROMPT_MAX_CHARS));

    let (content, truncated) = persona_push_content("codex", &long);
    assert!(!truncated);
    assert_eq!(content.chars().count(), GROK_PROMPT_MAX_CHARS + 1);

    let (content, truncated) = persona_push_content("grok", "short");
    assert!(!truncated);
    assert_eq!(content, "short");
}

#[test]
fn builtin_prompt_targets_disclose_file_layer_and_limits() {
    let grok = BUILTIN_PROMPT_TARGETS
        .iter()
        .find(|target| target.key == "grok")
        .expect("grok target");
    assert_eq!(grok.target_file, "~/.grok/AGENTS.md");
    assert_eq!(grok.layer, "rules");
    assert_eq!(grok.max_chars, Some(GROK_PROMPT_MAX_CHARS));

    let claude = BUILTIN_PROMPT_TARGETS
        .iter()
        .find(|target| target.key == "claudecode")
        .expect("claude target");
    assert_eq!(claude.target_file, "~/.claude/CLAUDE.md");
    assert_eq!(claude.layer, "user_context");

    let hermes = BUILTIN_PROMPT_TARGETS
        .iter()
        .find(|target| target.key == "hermes")
        .expect("hermes target");
    assert_eq!(hermes.target_file, "~/.hermes/SOUL.md");
    assert_eq!(hermes.layer, "system");

    assert!(BUILTIN_PROMPT_TARGETS
        .iter()
        .all(|target| !target.note.trim().is_empty()));
}

#[derive(Clone)]
struct FakePromptView {
    id: &'static str,
    name: &'static str,
    content: &'static str,
    applied: bool,
}

impl PromptPresetView for FakePromptView {
    fn preset_id(&self) -> &str {
        self.id
    }
    fn preset_name(&self) -> &str {
        self.name
    }
    fn preset_content(&self) -> &str {
        self.content
    }
    fn preset_is_applied(&self) -> bool {
        self.applied
    }
}

#[test]
fn local_backup_follows_the_applied_preset_not_the_preset_list() {
    let bodies = std::collections::HashSet::new();
    let local = FakePromptView {
        id: "__local__",
        name: "default",
        content: "  handwritten rules  ",
        applied: true,
    };
    let managed = FakePromptView {
        id: "preset-1",
        name: "Team rules",
        content: "Rules",
        applied: false,
    };
    // An unapplied DB preset must not stop a backup of the live local prompt.
    assert_eq!(
        local_backup_content(&[managed.clone(), local.clone()], &bodies),
        Some("handwritten rules".to_string())
    );

    // When a DB preset is the applied one, the local prompt is not live.
    let applied_managed = FakePromptView {
        id: "preset-1",
        name: "Team rules",
        content: "Rules",
        applied: true,
    };
    let unapplied_local = FakePromptView {
        id: "__local__",
        name: "default",
        content: "handwritten",
        applied: false,
    };
    assert_eq!(
        local_backup_content(&[applied_managed, unapplied_local.clone()], &bodies),
        None
    );

    // An existing backup preset is never duplicated.
    let backup = FakePromptView {
        id: "preset-2",
        name: "Original Local Backup",
        content: "older copy",
        applied: false,
    };
    assert_eq!(
        local_backup_content(&[backup, unapplied_local], &bodies),
        None
    );

    let persona_local = FakePromptView {
        id: "__local__",
        name: "default",
        content: "Persona: Scout",
        applied: true,
    };
    let mut bodies = std::collections::HashSet::new();
    bodies.insert("Persona: Scout".to_string());
    assert_eq!(local_backup_content(&[persona_local], &bodies), None);
}

#[test]
fn rollback_targets_cover_disable_target_change_and_removed_keys() {
    let enabled_sync = persona_settings(
        true,
        PersonaApplyTarget::GatewayAndPrompts,
        &["codex", "kimi"],
    );

    let disabled = persona_settings(
        false,
        PersonaApplyTarget::GatewayAndPrompts,
        &["codex", "kimi"],
    );
    assert_eq!(
        persona_rollback_targets(&enabled_sync, &disabled),
        vec!["codex".to_string(), "kimi".to_string()]
    );

    let gateway_only = persona_settings(
        true,
        PersonaApplyTarget::GatewayOnly,
        &["codex", "kimi"],
    );
    assert_eq!(
        persona_rollback_targets(&enabled_sync, &gateway_only),
        vec!["codex".to_string(), "kimi".to_string()]
    );

    let narrowed = persona_settings(
        true,
        PersonaApplyTarget::GatewayAndPrompts,
        &["codex"],
    );
    assert_eq!(
        persona_rollback_targets(&enabled_sync, &narrowed),
        vec!["kimi".to_string()]
    );

    assert!(persona_rollback_targets(&disabled, &disabled).is_empty());
    assert!(persona_rollback_targets(&gateway_only, &gateway_only).is_empty());
}

#[test]
fn preview_reports_before_after_and_character_counts() {
    let sample = json!({
        "system": "You are Claude Code.",
        "model": "m"
    });
    let preview = build_persona_preview(
        AiProtocol::AnthropicMessages,
        &sample,
        "PERSONA",
        "replace",
        "prepend",
    )
    .unwrap();
    assert!(preview.changed);
    assert_eq!(preview.before_body, sample);
    assert_ne!(preview.after_body, sample);
    assert_eq!(preview.after_body["system"][0]["text"], "PERSONA");
    assert_eq!(
        preview.before_chars,
        serde_json::to_string(&preview.before_body)
            .unwrap()
            .chars()
            .count()
    );
    assert_eq!(
        preview.after_chars,
        serde_json::to_string(&preview.after_body)
            .unwrap()
            .chars()
            .count()
    );
}

#[test]
fn settings_merge_supports_partial_updates_and_github_mirror() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let saved = save_persona_settings(&db, json!({ "enabled": true })).unwrap();
    assert!(saved.enabled);
    assert_eq!(saved.active_persona_id.as_deref(), Some("neutral"));

    let saved =
        save_persona_settings(&db, json!({ "githubMirror": "  https://gh-proxy.com  " }))
            .unwrap();
    assert!(saved.enabled);
    assert_eq!(saved.github_mirror, "https://gh-proxy.com");

    assert!(save_persona_settings(&db, json!({ "defaultMode": "weird" })).is_err());
    assert!(save_persona_settings(&db, json!({ "appendPosition": "middle" })).is_err());
    assert!(save_persona_settings(&db, json!({ "scopeMode": "some" })).is_err());
    assert!(save_persona_settings(&db, json!({ "activePersonaId": "missing" })).is_err());
    assert!(save_persona_settings(
        &db,
        json!({ "overrides": { "claude": { "mode": "weird" } } })
    )
    .is_err());
}

#[test]
fn persona_settings_apply_target_defaults_to_gateway_only() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let settings = get_persona_settings(&db).unwrap();
    assert_eq!(settings.apply_target, PersonaApplyTarget::GatewayOnly);
    assert!(settings.sync_prompt_clis.is_empty());

    // Old stored records without the new keys keep the safe default.
    let legacy: PersonaSettings = serde_json::from_value(json!({
        "enabled": true,
        "activePersonaId": "neutral",
    }))
    .unwrap();
    assert_eq!(legacy.apply_target, PersonaApplyTarget::GatewayOnly);
    assert!(legacy.sync_prompt_clis.is_empty());
}

#[test]
fn persona_settings_apply_target_validates_and_persists() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let saved = save_persona_settings(
        &db,
        json!({
            "applyTarget": " gateway_and_prompts ",
            "syncPromptClis": [" codex ", "kimi", "codex", "", "  "],
        }),
    )
    .unwrap();
    assert_eq!(saved.apply_target, PersonaApplyTarget::GatewayAndPrompts);
    assert_eq!(
        saved.sync_prompt_clis,
        vec!["codex".to_string(), "kimi".to_string()]
    );

    // A partial update of an unrelated field keeps both new values.
    let saved = save_persona_settings(&db, json!({ "enabled": true })).unwrap();
    assert_eq!(saved.apply_target, PersonaApplyTarget::GatewayAndPrompts);
    assert_eq!(
        saved.sync_prompt_clis,
        vec!["codex".to_string(), "kimi".to_string()]
    );

    // An empty array clears the list without changing the target.
    let saved = save_persona_settings(&db, json!({ "syncPromptClis": [] })).unwrap();
    assert_eq!(saved.apply_target, PersonaApplyTarget::GatewayAndPrompts);
    assert!(saved.sync_prompt_clis.is_empty());

    assert!(save_persona_settings(&db, json!({ "applyTarget": "everywhere" })).is_err());
    assert!(save_persona_settings(&db, json!({ "applyTarget": 1 })).is_err());
    assert!(save_persona_settings(&db, json!({ "syncPromptClis": "codex" })).is_err());
    assert!(save_persona_settings(&db, json!({ "syncPromptClis": ["codex", 1] })).is_err());
    // A rejected update must not alter what was already stored.
    let stored = get_persona_settings(&db).unwrap();
    assert_eq!(stored.apply_target, PersonaApplyTarget::GatewayAndPrompts);
}

#[test]
fn local_directory_import_ignores_docs_and_honours_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("readme.md"), "# Readme").unwrap();
    std::fs::write(
        dir.path().join("alpha.md"),
        "---\nid: alpha\nname: Alpha\ndescription: first\norder: 3\n---\nAlpha body",
    )
    .unwrap();
    std::fs::write(dir.path().join("empty.md"), "---\nname: Empty\n---\n   ").unwrap();
    std::fs::write(dir.path().join("beta.markdown"), "Beta body").unwrap();
    std::fs::write(dir.path().join(".secret.md"), "Hidden body").unwrap();

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let first = import_from_local_dir(&db, &dir.path().to_string_lossy(), false).unwrap();
    assert_eq!(first.total, 2);
    assert!(first.imported.iter().any(|entry| entry.id == "alpha"));
    assert!(first.imported.iter().any(|entry| entry.id == "beta"));
    assert!(first
        .skipped
        .iter()
        .any(|skip| skip.file.as_deref() == Some("readme.md")));
    assert!(first
        .skipped
        .iter()
        .any(|skip| skip.file.as_deref() == Some("empty.md")));
    assert_eq!(first.errors.len(), 0);

    let alpha = get_persona(&db, "alpha").unwrap().unwrap();
    assert_eq!(alpha.description, "first");
    assert_eq!(alpha.sort_order, Some(3));
    assert_eq!(alpha.source, PERSONA_SOURCE_FILE);

    let second = import_from_local_dir(&db, &dir.path().to_string_lossy(), false).unwrap();
    assert_eq!(second.total, 0);
    assert!(second
        .skipped
        .iter()
        .any(|skip| skip.reason.contains("already exists")));

    let overwritten = import_from_local_dir(&db, &dir.path().to_string_lossy(), true).unwrap();
    assert_eq!(overwritten.total, 2);
    assert!(overwritten
        .imported
        .iter()
        .all(|entry| entry.action == "updated"));
}

#[test]
fn agent_purge_detection_and_import_use_the_personas_directory() {
    let root = tempfile::tempdir().unwrap();
    let personas_dir = root.path().join(".agent-purge").join("personas");
    std::fs::create_dir_all(&personas_dir).unwrap();
    std::fs::write(personas_dir.join("one.md"), "One body").unwrap();
    std::fs::write(personas_dir.join("two.markdown"), "Two body").unwrap();

    let detection = detect_personas_dir(&personas_dir);
    assert!(detection.exists);
    assert_eq!(detection.count, 2);

    let absolute = root.path().join("external-home");
    assert_eq!(
        resolve_agent_purge_home(Some(&absolute.to_string_lossy()), None, root.path()).unwrap(),
        absolute
    );
    assert_eq!(
        resolve_agent_purge_home(Some("relative-home"), None, root.path()).unwrap(),
        root.path().join("relative-home")
    );
    assert_eq!(
        resolve_agent_purge_home(None, Some(root.path().to_path_buf()), root.path()).unwrap(),
        root.path().join(".agent-purge")
    );

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let result = import_from_local_dir_with_source(
        &db,
        &personas_dir.to_string_lossy(),
        true,
        PERSONA_SOURCE_AGENT_PURGE,
    )
    .unwrap();
    assert_eq!(result.total, 2);
    assert_eq!(
        get_persona(&db, "one").unwrap().unwrap().source,
        PERSONA_SOURCE_AGENT_PURGE
    );
}

#[test]
fn markdown_import_overrides_parsed_fields_and_skips_existing() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let first = import_from_markdown(
        &db,
        Some("manual-one".to_string()),
        Some("Manual Name".to_string()),
        Some("Manual description".to_string()),
        "# Body",
        false,
    )
    .unwrap();
    assert_eq!(first.total, 1);
    assert_eq!(first.imported[0].id, "manual-one");
    assert_eq!(first.imported[0].action, "created");

    let saved = get_persona(&db, "manual-one").unwrap().unwrap();
    assert_eq!(saved.name, "Manual Name");
    assert_eq!(saved.description, "Manual description");
    assert_eq!(saved.source, PERSONA_SOURCE_MANUAL);
    assert_eq!(saved.body, "# Body");

    let second = import_from_markdown(
        &db,
        Some("manual-one".to_string()),
        None,
        None,
        "# Changed",
        false,
    )
    .unwrap();
    assert_eq!(second.total, 0);
    assert!(second.skipped[0].reason.contains("already exists"));

    let overwritten = import_from_markdown(
        &db,
        Some("manual-one".to_string()),
        None,
        None,
        "# Changed",
        true,
    )
    .unwrap();
    assert_eq!(overwritten.total, 1);
    assert_eq!(overwritten.imported[0].action, "updated");
    assert_eq!(
        get_persona(&db, "manual-one").unwrap().unwrap().body,
        "# Changed"
    );
}

#[test]
fn github_sources_and_mirror_priority_are_resolved() {
    let default_source = parse_github_source("").unwrap();
    assert_eq!(default_source.owner, "ZiChuanLan");
    assert_eq!(default_source.repo, "some-magic");
    assert_eq!(default_source.git_ref, "main");
    assert!(!default_source.explicit_ref);

    let shorthand = parse_github_source("owner/repo/sub/dir").unwrap();
    assert_eq!(shorthand.owner, "owner");
    assert_eq!(shorthand.repo, "repo");
    assert_eq!(shorthand.subpath, "sub/dir");

    let with_ref = parse_github_source("owner/repo@dev").unwrap();
    assert_eq!(with_ref.git_ref, "dev");
    assert!(with_ref.explicit_ref);

    let url_source =
        parse_github_source("https://github.com/owner/repo/tree/dev/path").unwrap();
    assert_eq!(url_source.owner, "owner");
    assert_eq!(url_source.repo, "repo");
    assert_eq!(url_source.git_ref, "dev");
    assert_eq!(url_source.subpath, "path");
    assert!(url_source.explicit_ref);

    let www_source = parse_github_source("https://www.github.com/owner/repo").unwrap();
    assert_eq!(www_source.owner, "owner");
    assert!(!www_source.explicit_ref);

    let mirrored =
        parse_github_source("https://gh-proxy.com/https://github.com/owner/repo").unwrap();
    assert_eq!(mirrored.mirror, "https://gh-proxy.com");
    assert_eq!(mirrored.owner, "owner");
    assert_eq!(mirrored.repo, "repo");

    // Exact host matching rejects look-alike domains.
    for source in [
        "https://github.com.evil.com/owner/repo",
        "https://notgithub.com/owner/repo",
        "https://evilgithub.com/owner/repo",
    ] {
        assert!(
            parse_github_source(source).is_err(),
            "{source} must be rejected"
        );
    }

    // An empty explicit value is "not specified": the embedded mirror wins.
    assert_eq!(
        resolve_github_mirror(Some(""), "https://m1", "https://m2").unwrap(),
        "https://m1"
    );
    assert_eq!(
        resolve_github_mirror(Some("   "), "", "https://m2").unwrap(),
        "https://m2"
    );
    assert_eq!(
        resolve_github_mirror(None, "https://m1", "https://m2").unwrap(),
        "https://m1"
    );
    assert_eq!(
        resolve_github_mirror(None, "", "https://m2").unwrap(),
        "https://m2"
    );
    assert_eq!(
        resolve_github_mirror(Some("https://m3/"), "https://m1", "https://m2").unwrap(),
        "https://m3"
    );

    assert_eq!(
        apply_github_mirror("https://api.github.com/x", "https://gh-proxy.com"),
        "https://gh-proxy.com/https://api.github.com/x"
    );
    assert_eq!(
        apply_github_mirror("https://api.github.com/x", "https://gh-proxy.com/?url="),
        "https://gh-proxy.com/?url=https%3A%2F%2Fapi.github.com%2Fx"
    );
    assert_eq!(
        apply_github_mirror(
            "https://api.github.com/x",
            "https://mirror.example/{encodedUrl}"
        ),
        "https://mirror.example/https%3A%2F%2Fapi.github.com%2Fx"
    );
}

#[test]
fn github_ref_candidates_fall_back_to_main_then_master() {
    assert_eq!(
        github_ref_candidates(false, "main", Some("develop".to_string())),
        vec!["develop".to_string(), "main".to_string(), "master".to_string()]
    );
    assert_eq!(
        github_ref_candidates(false, "main", Some("main".to_string())),
        vec!["main".to_string(), "master".to_string()]
    );
    assert_eq!(
        github_ref_candidates(false, "main", None),
        vec!["main".to_string(), "master".to_string()]
    );
    assert_eq!(
        github_ref_candidates(true, "dev", Some("develop".to_string())),
        vec!["dev".to_string()]
    );
}

#[test]
fn github_import_limits_are_bounded() {
    assert_eq!(MAX_GITHUB_PERSONA_FILES, 100);
    assert_eq!(MAX_GITHUB_PERSONA_FILE_BYTES, 512 * 1024);
}

#[test]
fn import_mirror_resolution_defers_persistence() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    persist_github_mirror(&db, "https://stored").unwrap();

    // `Some("")` must not clobber a mirror embedded in the source URL, and
    // resolving alone never writes the setting.
    let plan = resolve_import_mirror(&db, Some(""), false, "https://embedded").unwrap();
    assert_eq!(plan.effective, "https://embedded");
    assert!(plan.persist.is_none());
    assert_eq!(
        get_persona_settings(&db).unwrap().github_mirror,
        "https://stored"
    );

    // `clear_mirror` persists an empty value only after a successful listing.
    let plan = resolve_import_mirror(&db, None, true, "https://embedded/inner").unwrap();
    assert_eq!(plan.effective, "https://embedded/inner");
    assert_eq!(plan.persist.as_deref(), Some(""));
    assert_eq!(
        get_persona_settings(&db).unwrap().github_mirror,
        "https://stored",
        "resolution must not persist on its own"
    );

    // A non-empty explicit mirror is what gets persisted.
    let plan = resolve_import_mirror(&db, Some("https://explicit/"), false, "https://embedded")
        .unwrap();
    assert_eq!(plan.effective, "https://explicit");
    assert_eq!(plan.persist.as_deref(), Some("https://explicit"));
}
