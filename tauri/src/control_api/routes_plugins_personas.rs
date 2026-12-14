//! `/v1/plugins/personas` and `/v1/plugins/persona-settings` routes.
//!
//! `personas` and `persona-settings` are reserved plugin namespaces: they are
//! dispatched before the generic plugin `:id` arms, so `GET
//! /v1/plugins/personas/neutral` is a persona lookup instead of a plugin id.
//!
//! Every handler calls the existing `plugins_persona_*` Tauri commands. This
//! module only verifies the HTTP request shape, validates bodies before asking
//! the desktop user for approval, and redacts the response boundary; it never
//! reads SQLite or writes a file itself.

use hyper::Method;
use serde_json::{json, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::redact::redact_value;
use super::routes::approve_write;
use super::ServerContext;
use crate::plugins::personas::{self, PersonaImportInput, PersonaPreviewInput, PersonaRecord};
use crate::plugins::PluginManagerState;
use serde::Serialize;

/// Reserved namespace check used by `routes_plugins.rs` before its plugin-id
/// arms. Wrong methods still count: the path must never fall through.
pub fn is_persona_route(segments: &[String]) -> bool {
    segments.first().map(String::as_str) == Some("plugins")
        && matches!(
            segments.get(1).map(String::as_str),
            Some("personas") | Some("persona-settings")
        )
}

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    match segments.get(1).map(String::as_str) {
        Some("personas") => personas_routes(context, method, segments, body).await,
        Some("persona-settings") => persona_settings(context, method, segments, body).await,
        _ => Err(ApiError::not_found(format!(
            "Unknown plugin route '/{}'",
            segments.join("/")
        ))),
    }
}

async fn personas_routes(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    let second = segments.get(2).map(String::as_str);
    let third = segments.get(3).map(String::as_str);
    match (method, segments.len(), second, third) {
        (&Method::GET, 2, _, _) => {
            let records = personas::plugins_persona_list(manager_state(context))
                .map_err(persona_command_error)?;
            persona_value(records)
        }
        (&Method::POST, 2, _, _) => create_persona(context, body).await,
        // Reserved sub-paths are matched before the `:id` arms.
        (&Method::POST, 3, Some("import"), _) => import_personas(context, body).await,
        (&Method::POST, 3, Some("preview"), _) => preview_persona(context, body),
        (&Method::PUT, 3, Some("order"), _) => reorder_personas(context, body).await,
        (&Method::GET, 3, Some("detect-agent-purge"), _) => {
            let detection =
                personas::plugins_persona_detect_agent_purge().map_err(persona_command_error)?;
            Ok(redacted(serde_json::to_value(detection)?))
        }
        (_, 3, Some("import" | "preview" | "order" | "detect-agent-purge"), _) => {
            Err(persona_route_error(method, segments))
        }
        (&Method::GET, 3, Some(id), _) => get_persona(context, id),
        (&Method::PUT, 3, Some(id), _) => update_persona(context, id, body).await,
        (&Method::DELETE, 3, Some(id), _) => delete_persona(context, id).await,
        (&Method::GET, 4, Some("targets"), Some("gateway")) => gateway_targets(context).await,
        (&Method::GET, 4, Some("targets"), Some("prompt")) => prompt_targets(context),
        (&Method::POST, 4, Some(id), Some("push")) => push_persona(context, id, body).await,
        (_, 4, Some("targets"), Some("gateway" | "prompt")) => {
            Err(persona_route_error(method, segments))
        }
        _ => Err(persona_route_error(method, segments)),
    }
}

// ---- Personas ---------------------------------------------------------------

async fn create_persona(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let input = parse_persona_record(body)?;
    personas::validate_persona_id(&input.id).map_err(ApiError::bad_request)?;
    approve_write(
        context,
        RiskLevel::L1,
        "persona.upsert",
        format!("Create or update persona '{}'", input.id.trim()),
        Some(input.id.trim().to_string()),
        false,
    )
    .await?;
    let saved = personas::plugins_persona_upsert(
        manager_state(context),
        context.app.clone(),
        input,
        Some(false),
    )
    .await
    .map_err(persona_write_error)?;
    persona_value(saved)
}

fn get_persona(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = id.trim();
    let record = personas::plugins_persona_get(manager_state(context), id.to_string())
        .map_err(persona_command_error)?
        .ok_or_else(|| ApiError::not_found(format!("Persona '{id}' was not found")))?;
    persona_value(record)
}

async fn update_persona(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let id = id.trim().to_string();
    personas::validate_persona_id(&id).map_err(ApiError::bad_request)?;
    let existing = personas::plugins_persona_get(manager_state(context), id.clone())
        .map_err(persona_command_error)?
        .ok_or_else(|| ApiError::not_found(format!("Persona '{id}' was not found")))?;
    // Validate the patch (shape, types) before asking the desktop user.
    merge_persona_update(&existing, body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "persona.upsert",
        format!("Update persona '{id}'"),
        Some(id.clone()),
        false,
    )
    .await?;
    // The approval can take a while; another writer may have changed or deleted
    // the persona. Re-read the latest record and merge the same patch again so
    // the approval window cannot roll back a concurrent write.
    let latest = personas::plugins_persona_get(manager_state(context), id.clone())
        .map_err(persona_command_error)?;
    let input = merge_persona_update_from_latest(latest, &id, body)?;
    let saved = personas::plugins_persona_upsert(
        manager_state(context),
        context.app.clone(),
        input,
        Some(true),
    )
    .await
    .map_err(persona_write_error)?;
    persona_value(saved)
}

async fn delete_persona(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = id.trim().to_string();
    personas::plugins_persona_get(manager_state(context), id.clone())
        .map_err(persona_command_error)?
        .ok_or_else(|| ApiError::not_found(format!("Persona '{id}' was not found")))?;
    approve_write(
        context,
        RiskLevel::L2,
        "persona.delete",
        format!("Delete persona '{id}'"),
        Some(id.clone()),
        false,
    )
    .await?;
    personas::plugins_persona_delete(manager_state(context), context.app.clone(), id.clone())
        .await
        .map_err(persona_command_error)?;
    Ok(redacted(json!({ "ok": true, "id": id })))
}

async fn reorder_personas(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let ids = parse_persona_order(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "persona.reorder",
        "Reorder prompt personas",
        None,
        false,
    )
    .await?;
    let records =
        personas::plugins_persona_reorder(manager_state(context), context.app.clone(), ids)
            .map_err(persona_command_error)?;
    persona_value(records)
}

async fn import_personas(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let input: PersonaImportInput = serde_json::from_value(body.clone()).map_err(|error| {
        ApiError::bad_request(format!("Invalid persona import payload: {error}"))
    })?;
    let kind = input.kind.trim().to_ascii_lowercase();
    if !matches!(
        kind.as_str(),
        "github" | "local_dir" | "agent_purge" | "markdown"
    ) {
        return Err(ApiError::bad_request(format!(
            "Provide 'kind' as one of 'github', 'local_dir', 'agent_purge' or 'markdown'"
        )));
    }
    let mut import_details = vec![format!("kind: {kind}")];
    if !input.source.trim().is_empty() {
        import_details.push(format!("source: {}", input.source.trim()));
    }
    if !input.dir_path.trim().is_empty() {
        import_details.push(format!("dirPath: {}", input.dir_path.trim()));
    }
    if let Some(mirror) = input
        .mirror
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        import_details.push(format!("mirror: {mirror}"));
    }
    if input.clear_mirror == Some(true) {
        import_details.push("clearMirror: true".to_string());
    }
    approve_write(
        context,
        RiskLevel::L1,
        "persona.import",
        format!("Import personas ({})", import_details.join(", ")),
        None,
        false,
    )
    .await?;
    let result =
        personas::plugins_persona_import(manager_state(context), context.app.clone(), input)
            .await
            .map_err(persona_command_error)?;
    Ok(redacted(serde_json::to_value(result)?))
}

fn preview_persona(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let input: PersonaPreviewInput = serde_json::from_value(body.clone()).map_err(|error| {
        ApiError::bad_request(format!("Invalid persona preview payload: {error}"))
    })?;
    let result = personas::plugins_persona_preview(manager_state(context), input)
        .map_err(persona_command_error)?;
    persona_value(result)
}

async fn push_persona(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let id = id.trim().to_string();
    let cli_keys = parse_push_request(body)?;
    let existing = personas::plugins_persona_get(manager_state(context), id.clone())
        .map_err(persona_command_error)?
        .ok_or_else(|| ApiError::not_found(format!("Persona '{id}' was not found")))?;
    approve_write(
        context,
        RiskLevel::L1,
        "persona.push",
        format!(
            "Push persona '{}' to {}",
            existing.name.trim(),
            cli_keys.join(", ")
        ),
        Some(id.clone()),
        false,
    )
    .await?;
    let results = personas::plugins_persona_push_to_clis(context.app.clone(), id, cli_keys)
        .await
        .map_err(persona_command_error)?;
    Ok(redacted(serde_json::to_value(results)?))
}

async fn gateway_targets(context: &ServerContext) -> ApiResult<Value> {
    let targets = personas::plugins_persona_list_gateway_targets(context.app.clone())
        .await
        .map_err(persona_command_error)?;
    Ok(redacted(serde_json::to_value(targets)?))
}

fn prompt_targets(context: &ServerContext) -> ApiResult<Value> {
    let targets = personas::plugins_persona_list_prompt_targets(context.app.clone())
        .map_err(persona_command_error)?;
    Ok(redacted(serde_json::to_value(targets)?))
}

// ---- Settings ---------------------------------------------------------------

async fn persona_settings(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    if segments.len() != 2 {
        return Err(ApiError::not_found(format!(
            "Unknown plugin route '/{}'",
            segments.join("/")
        )));
    }
    match method {
        &Method::GET => {
            let settings = personas::plugins_persona_get_settings(manager_state(context))
                .map_err(persona_command_error)?;
            Ok(redacted(serde_json::to_value(settings)?))
        }
        &Method::PUT => {
            let settings = parse_settings_body(body)?;
            approve_write(
                context,
                RiskLevel::L1,
                "persona.settings.save",
                "Update the persona engine settings",
                None,
                false,
            )
            .await?;
            let saved = personas::plugins_persona_save_settings(
                manager_state(context),
                context.app.clone(),
                settings,
            )
            .await
            .map_err(persona_command_error)?;
            Ok(redacted(serde_json::to_value(saved)?))
        }
        _ => Err(persona_route_error(method, segments)),
    }
}

// ---- Request parsing --------------------------------------------------------

fn parse_persona_record(body: &Value) -> ApiResult<PersonaRecord> {
    serde_json::from_value(body.clone())
        .map_err(|error| ApiError::bad_request(format!("Invalid persona payload: {error}")))
}

/// Partial update: keep every stored field the body omits, then force the path
/// id so the URL always decides which persona is written.
fn merge_persona_update(existing: &PersonaRecord, body: &Value) -> ApiResult<PersonaRecord> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    let mut merged = serde_json::to_value(existing)?;
    if let Some(merged_object) = merged.as_object_mut() {
        for (key, value) in object {
            merged_object.insert(key.clone(), value.clone());
        }
        merged_object.insert("id".to_string(), Value::String(existing.id.clone()));
    }
    serde_json::from_value(merged)
        .map_err(|error| ApiError::bad_request(format!("Invalid persona payload: {error}")))
}

/// Re-read + re-merge after approval. Using the pre-approval snapshot here
/// would overwrite anything written while the dialog was open.
fn merge_persona_update_from_latest(
    latest: Option<PersonaRecord>,
    id: &str,
    body: &Value,
) -> ApiResult<PersonaRecord> {
    let latest = latest
        .ok_or_else(|| ApiError::not_found(format!("Persona '{id}' was not found")))?;
    merge_persona_update(&latest, body)
}

/// `{ "ids": ["id1", "id2", ...] }` with at least one non-empty string.
fn parse_persona_order(body: &Value) -> ApiResult<Vec<String>> {
    let invalid = || ApiError::bad_request("'ids' must be a non-empty array of strings");
    let object = body.as_object().ok_or_else(invalid)?;
    let ids = object
        .get("ids")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    if ids.is_empty() {
        return Err(invalid());
    }
    let mut ordered = Vec::with_capacity(ids.len());
    for id in ids {
        let id = id.as_str().ok_or_else(invalid)?;
        if id.trim().is_empty() {
            return Err(ApiError::bad_request("'ids' entries must not be empty"));
        }
        ordered.push(id.to_string());
    }
    Ok(ordered)
}

/// `{ "cliKeys": ["codex", ...] }` with at least one non-empty string.
fn parse_push_request(body: &Value) -> ApiResult<Vec<String>> {
    let invalid = || ApiError::bad_request("'cliKeys' must be a non-empty array of strings");
    let object = body.as_object().ok_or_else(invalid)?;
    let keys = object
        .get("cliKeys")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let mut cli_keys = Vec::with_capacity(keys.len());
    for key in keys {
        let key = key.as_str().ok_or_else(invalid)?.trim();
        if !key.is_empty() {
            cli_keys.push(key.to_string());
        }
    }
    if cli_keys.is_empty() {
        return Err(invalid());
    }
    Ok(cli_keys)
}

fn parse_settings_body(body: &Value) -> ApiResult<Value> {
    if !body.is_object() {
        return Err(ApiError::bad_request("Request body must be a JSON object"));
    }
    Ok(body.clone())
}

// ---- Shared helpers ---------------------------------------------------------

fn manager_state(context: &ServerContext) -> crate::host::State<'_, PluginManagerState> {
    context.app.state::<PluginManagerState>()
}

fn redacted(mut value: Value) -> Value {
    redact_value(&mut value);
    value
}

/// Persona text is authored by the desktop user and must round-trip exactly.
/// The generic redactor treats `token:` / YAML-like prose and `{...}` JSON
/// blocks as credentials, which corrupts legitimate persona bodies.
fn persona_value<T: Serialize>(value: T) -> ApiResult<Value> {
    serde_json::to_value(value).map_err(ApiError::from)
}

/// Persona validation errors are user input errors, not server faults.
fn persona_command_error(message: String) -> ApiError {
    super::routes_plugins_routing::command_error(message)
}

/// A create with an existing id is a conflict, not a validation failure.
fn persona_write_error(message: String) -> ApiError {
    if message.contains("already exists") {
        ApiError::conflict(message)
    } else {
        persona_command_error(message)
    }
}

fn is_known_persona_path(segments: &[String]) -> bool {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    matches!(
        parts.as_slice(),
        ["plugins", "personas"]
            | ["plugins", "personas", _]
            | ["plugins", "personas", _, "push"]
            | ["plugins", "personas", "targets", "gateway" | "prompt"]
            | ["plugins", "persona-settings"]
    )
}

fn persona_route_error(method: &Method, segments: &[String]) -> ApiError {
    // Only known paths return 405 Method Not Allowed; unknown leaf segments
    // (e.g. `/v1/plugins/personas/:id/bogus`) return 404.
    if is_known_persona_path(segments) {
        ApiError::new(
            405,
            "method_not_allowed",
            format!(
                "Method {method} is not allowed on '/{}'",
                segments.join("/")
            ),
        )
    } else {
        ApiError::not_found(format!("Unknown plugin route '/{}'", segments.join("/")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn sample_persona() -> PersonaRecord {
        PersonaRecord {
            id: "neutral".to_string(),
            name: "Neutral".to_string(),
            description: "Starter".to_string(),
            body: "BODY".to_string(),
            source: "builtin".to_string(),
            sort_order: Some(0),
            harness: Vec::new(),
            model: Vec::new(),
            extra_meta: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn reserved_namespaces_never_fall_through_to_plugin_ids() {
        for parts in [
            vec!["plugins", "personas"],
            vec!["plugins", "personas", "neutral"],
            vec!["plugins", "personas", "targets", "gateway"],
            vec!["plugins", "personas", "neutral", "push"],
            vec!["plugins", "persona-settings"],
        ] {
            assert!(
                is_persona_route(&segments(&parts)),
                "/{} must stay in the persona namespace",
                parts.join("/")
            );
        }
        for parts in [
            vec!["plugins"],
            vec!["plugins", "persona"],
            vec!["plugins", "personas-x"],
            vec!["plugins", "demo"],
            vec!["plugins", "model-routes"],
        ] {
            assert!(
                !is_persona_route(&segments(&parts)),
                "/{} must not be captured",
                parts.join("/")
            );
        }
    }

    #[test]
    fn route_errors_distinguish_405_from_404() {
        let error = persona_route_error(&Method::PATCH, &segments(&["plugins", "personas"]));
        assert_eq!(error.status, 405);

        let error = persona_route_error(&Method::POST, &segments(&["plugins", "persona-settings"]));
        assert_eq!(error.status, 405);

        let error = persona_route_error(
            &Method::GET,
            &segments(&["plugins", "personas", "neutral", "bogus"]),
        );
        assert_eq!(error.status, 404);

        let error = persona_route_error(
            &Method::GET,
            &segments(&["plugins", "personas", "neutral", "extra", "deep"]),
        );
        assert_eq!(error.status, 404);

        let error = persona_route_error(
            &Method::GET,
            &segments(&["plugins", "personas", "targets", "gateway"]),
        );
        assert_eq!(error.status, 405);

        // Reserved sub-paths reject every method except their own.
        for parts in [
            vec!["plugins", "personas", "import"],
            vec!["plugins", "personas", "preview"],
            vec!["plugins", "personas", "order"],
            vec!["plugins", "personas", "detect-agent-purge"],
        ] {
            let error = persona_route_error(&Method::GET, &segments(&parts));
            assert_eq!(error.status, 405, "/{}", parts.join("/"));
        }
    }

    #[test]
    fn create_payload_requires_the_identity_fields() {
        assert!(parse_persona_record(&json!({
            "id": "demo",
            "name": "Demo",
            "body": "Body",
        }))
        .is_ok());

        for body in [
            json!({}),
            json!({"id": "demo"}),
            json!({"id": "demo", "name": "Demo"}),
            json!({"id": 1, "name": "Demo", "body": "Body"}),
        ] {
            let error = parse_persona_record(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn update_merges_omitted_fields_and_forces_the_path_id() {
        let existing = sample_persona();
        let updated =
            merge_persona_update(&existing, &json!({"name": "Renamed", "id": "evil"})).unwrap();
        assert_eq!(updated.id, "neutral");
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.description, "Starter");
        assert_eq!(updated.body, "BODY");
        assert_eq!(updated.sort_order, Some(0));

        let full = merge_persona_update(
            &existing,
            &json!({"name": "N", "description": "", "body": "B2", "source": "manual"}),
        )
        .unwrap();
        assert_eq!(full.name, "N");
        assert!(full.description.is_empty());
        assert_eq!(full.body, "B2");
        assert_eq!(full.source, "manual");
        assert_eq!(full.id, "neutral");

        assert_eq!(
            merge_persona_update(&existing, &json!([]))
                .unwrap_err()
                .status,
            400
        );
        assert_eq!(
            merge_persona_update(&existing, &json!({"name": 42}))
                .unwrap_err()
                .status,
            400
        );
    }

    /// The approval dialog can stay open while another writer updates the same
    /// persona. The post-approval merge must start from the latest record, not
    /// from the pre-approval snapshot.
    #[test]
    fn update_merges_the_patch_into_the_latest_record_after_approval() {
        let stale = sample_persona();
        let mut latest = sample_persona();
        latest.name = "Concurrent rename".to_string();
        latest.description = "Concurrent description".to_string();
        latest.body = "Concurrent body".to_string();

        let merged =
            merge_persona_update_from_latest(Some(latest), "neutral", &json!({"body": "NEW"}))
                .unwrap();
        assert_eq!(merged.id, "neutral");
        assert_eq!(merged.body, "NEW");
        assert_eq!(
            merged.name, "Concurrent rename",
            "the pre-approval snapshot must not overwrite the latest name"
        );
        assert_eq!(merged.description, "Concurrent description");

        // A concurrent delete turns the post-approval merge into a 404.
        let error = merge_persona_update_from_latest(None, "neutral", &json!({"body": "NEW"}))
            .unwrap_err();
        assert_eq!(error.status, 404);

        // The stale record is only used for pre-approval validation; merging
        // it would keep its name instead of the concurrent one.
        let stale_merge = merge_persona_update(&stale, &json!({"body": "NEW"})).unwrap();
        assert_eq!(stale_merge.name, "Neutral");
    }

    #[test]
    fn order_body_requires_a_non_empty_string_array() {
        assert_eq!(
            parse_persona_order(&json!({"ids": ["b", "a"]})).unwrap(),
            vec!["b".to_string(), "a".to_string()]
        );

        for body in [
            json!([]),
            json!({}),
            json!({"ids": null}),
            json!({"ids": "demo"}),
            json!({"ids": []}),
            json!({"ids": ["demo", 42]}),
            json!({"ids": [""]}),
            json!({"ids": ["   "]}),
        ] {
            let error = parse_persona_order(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn push_body_requires_non_empty_cli_keys() {
        assert_eq!(
            parse_push_request(&json!({"cliKeys": ["codex", " kimi "]})).unwrap(),
            vec!["codex".to_string(), "kimi".to_string()]
        );

        for body in [
            json!([]),
            json!({}),
            json!({"cliKeys": null}),
            json!({"cliKeys": "codex"}),
            json!({"cliKeys": []}),
            json!({"cliKeys": [""]}),
            json!({"cliKeys": ["  "]}),
            json!({"cliKeys": [42]}),
        ] {
            let error = parse_push_request(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn persona_text_round_trips_without_generic_redaction() {
        let body = "# Rules\n\nUse token: example when debugging.\n\n```json\n{\"apiKey\":\"not-a-secret\"}\n```";
        let record = PersonaRecord {
            body: body.to_string(),
            name: "Token: example".to_string(),
            description: "YAML: {host: demo}".to_string(),
            extra_meta: Some(json!({"vendor": {"token": "example"}})),
            ..sample_persona()
        };
        let value = persona_value(record.clone()).unwrap();
        assert_eq!(value["body"], body);
        assert_eq!(value["name"], "Token: example");
        assert_eq!(value["description"], "YAML: {host: demo}");
        assert_eq!(value["extraMeta"]["vendor"]["token"], "example");

        let preview = crate::plugins::personas::PersonaPreviewResult {
            before_body: json!({"system": "token: example"}),
            after_body: json!({"system": "token: example\n{\"nested\": true}"}),
            changed: true,
            before_chars: 1,
            after_chars: 2,
        };
        let value = persona_value(preview.clone()).unwrap();
        assert_eq!(value["beforeBody"], preview.before_body);
        assert_eq!(value["afterBody"], preview.after_body);
    }

    #[test]
    fn duplicate_create_is_a_conflict() {
        let error = persona_write_error("Persona 'demo' already exists".to_string());
        assert_eq!(error.status, 409);
        assert_eq!(error.code, "conflict");

        let error = persona_write_error("Invalid persona id 'x'".to_string());
        assert_ne!(error.status, 409);
    }

    #[test]
    fn settings_body_must_be_an_object() {
        assert_eq!(
            parse_settings_body(&json!({"enabled": true})).unwrap(),
            json!({"enabled": true})
        );
        for body in [json!([]), json!("enabled"), json!(42)] {
            let error = parse_settings_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }
}
