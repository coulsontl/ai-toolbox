//! Persona wiring for inbound `response.create` frames.

use super::*;
use crate::coding::proxy_gateway::runtime::observations::REWRITE_BUILTIN_PERSONA;
use crate::coding::proxy_gateway::types::ProxyGatewaySettings;
use crate::db::SqliteDbState;

/// Seed one strict persona and a plugin manager whose engine state is
/// controlled by `settings`, mirroring the HTTP request middleware tests.
fn persona_manager(
    db: &SqliteDbState,
    root: &tempfile::TempDir,
    settings: Value,
) -> crate::plugins::PluginManagerState {
    use crate::plugins::personas::{save_persona_settings, upsert_persona, PersonaRecord};

    upsert_persona(
        db,
        PersonaRecord {
            id: "test-persona".to_string(),
            name: "Test Persona".to_string(),
            body: "You are Test Persona.".to_string(),
            ..Default::default()
        },
    )
    .expect("seed persona");
    save_persona_settings(db, settings).expect("save persona settings");
    crate::plugins::PluginManager::new(db.clone(), root.path().join("app-data"))
}

fn response_create_frame() -> (DebugHttpRequest, Value) {
    let value = json!({
        "type": "response.create",
        "model": "gpt-5",
        "instructions": "You are Codex.",
        "input": [{"role": "user", "content": "hi"}],
        "stream": true,
    });
    let request = DebugHttpRequest {
        id: 1,
        method: "WS".to_string(),
        path: "/openai/v1/responses".to_string(),
        headers: Vec::new(),
        body: serde_json::to_vec(&value).expect("frame json"),
    };
    (request, value)
}

#[test]
fn enabled_persona_rewrites_the_response_create_frame() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let root = tempfile::tempdir().unwrap();
    let manager = persona_manager(
        &db,
        &root,
        json!({
            "enabled": true,
            "activePersonaId": "test-persona",
            "defaultMode": "strict",
        }),
    );
    let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), Some(db), None)
        .with_plugin_manager(manager);
    let route = match_gateway_route("/openai/v1/responses").expect("codex route");
    let (mut request, mut value) = response_create_frame();
    let original_body = request.body.clone();
    let original_input = value["input"].clone();

    let marker = apply_websocket_persona_rewrite(&context, &route, &mut request, &mut value);

    assert_eq!(marker.as_deref(), Some("Test Persona"));
    assert_ne!(request.body, original_body);
    let rewritten: Value = serde_json::from_slice(&request.body).expect("rewritten json");
    // Strict mode replaces the Responses instructions with the persona while
    // every unrelated field survives.
    assert_eq!(rewritten["instructions"], "You are Test Persona.");
    assert_eq!(rewritten["input"], original_input);
    assert_eq!(rewritten["model"], "gpt-5");
    // Auxiliary turns rebuild their body from `value`, so it must match.
    assert_eq!(value["instructions"], "You are Test Persona.");
}

#[test]
fn disabled_persona_leaves_the_response_create_frame_untouched() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let root = tempfile::tempdir().unwrap();
    let manager = persona_manager(&db, &root, json!({"enabled": false}));
    let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), Some(db), None)
        .with_plugin_manager(manager);
    let route = match_gateway_route("/openai/v1/responses").expect("codex route");
    let (mut request, mut value) = response_create_frame();
    let original_body = request.body.clone();
    let original_value = value.clone();

    let marker = apply_websocket_persona_rewrite(&context, &route, &mut request, &mut value);

    assert!(marker.is_none());
    assert_eq!(request.body, original_body);
    assert_eq!(value, original_value);

    let mut observations =
        crate::coding::proxy_gateway::runtime::observations::RequestObservations::default();
    observations.merge_persona_rewrite(marker.as_deref());
    assert!(observations
        .rewrites
        .iter()
        .all(|rewrite| rewrite.kind != REWRITE_BUILTIN_PERSONA));
}
