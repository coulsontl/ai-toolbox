//! `/v1/skills` routes for listing managed Skills and updating one Skill.
//!
//! Both routes reuse the existing Skills commands so the CLI sees exactly the
//! same validation, built-in Skill refresh, per-target sync bookkeeping and
//! `skills-changed` event as the desktop UI. The update route validates the
//! request before approval so a malformed call never opens a desktop dialog.

use hyper::Method;
use serde_json::Value;
use crate::host::Manager;

use super::approval::{decide, ApprovalDecision, RiskLevel};
use super::error::{ApiError, ApiResult};
use super::routes::approve_write;
use super::settings::ControlApiSettings;
use super::ServerContext;
use crate::coding::skills::{commands as skill_commands, skill_store};
use crate::coding::skills::types::UpdateResultDto;
use crate::db::SqliteDbState;

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: Value,
) -> ApiResult<Value> {
    match resolve_skills_route(method, segments)? {
        SkillsRoute::List => list_skills(context).await,
        SkillsRoute::Update { id } => update_skill(context, id, &body).await,
    }
}

#[derive(Debug)]
enum SkillsRoute<'a> {
    List,
    Update { id: &'a str },
}

fn resolve_skills_route<'a>(
    method: &Method,
    segments: &'a [String],
) -> ApiResult<SkillsRoute<'a>> {
    let parts: Vec<&'a str> = segments.iter().map(String::as_str).collect();
    match parts.as_slice() {
        ["skills"] if method == Method::GET => Ok(SkillsRoute::List),
        ["skills"] => Err(method_not_allowed(method, "/v1/skills")),
        ["skills", id, "update"] if method == Method::POST => Ok(SkillsRoute::Update { id }),
        ["skills", _, "update"] => Err(method_not_allowed(method, "/v1/skills/:id/update")),
        _ => Err(ApiError::not_found(format!(
            "Unknown control API path '/{}'",
            segments.join("/")
        ))),
    }
}

fn method_not_allowed(method: &Method, path: &str) -> ApiError {
    ApiError::new(
        405,
        "method_not_allowed",
        format!("Method {method} is not allowed on '{path}'"),
    )
}

async fn list_skills(context: &ServerContext) -> ApiResult<Value> {
    let skills = skill_commands::skills_get_managed_skills(
        context.app.clone(),
        context.app.state::<SqliteDbState>(),
    )
    .await
    .map_err(ApiError::from)?;
    Ok(super::routes::redacted(serde_json::to_value(skills)?))
}

async fn update_skill(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    validate_update_request(id, body)?;

    let skill = skill_store::get_skill_by_id(&context.db, id)
        .await
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Skill not found: {id}")))?;
    ensure_updatable_source_type(&skill.source_type)?;
    ensure_skill_update_allowed(&context.settings())?;
    approve_write(
        context,
        RiskLevel::L1,
        "skill.update",
        format!("Update Skill '{}' ({})", skill.name, skill.source_type),
        Some(skill.id.clone()),
        false,
    )
    .await?;

    // The approval dialog can stay open for a while; the Skill may have been
    // deleted meanwhile. Re-check after approval before mutating anything.
    if skill_store::get_skill_by_id(&context.db, id)
        .await
        .map_err(ApiError::from)?
        .is_none()
    {
        return Err(ApiError::not_found(format!("Skill not found: {id}")));
    }

    let result = skill_commands::update_managed_skill_and_notify(&context.app, &context.db, id)
        .await
        .map_err(ApiError::from)?;
    skill_update_response(result)
}

fn validate_update_request(id: &str, body: &Value) -> ApiResult<()> {
    if id.trim().is_empty() {
        return Err(ApiError::bad_request("Skill ID cannot be empty"));
    }
    parse_update_body(body)
}

/// The update request carries no fields: an empty object or JSON `null` only.
/// Any top-level key (or a non-object value) is a 400 before approval.
fn parse_update_body(body: &Value) -> ApiResult<()> {
    match body {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        Value::Object(map) => {
            let field = map.keys().next().map(String::as_str).unwrap_or_default();
            Err(ApiError::bad_request(format!(
                "Unknown skill update field '{field}'"
            )))
        }
        _ => Err(ApiError::bad_request(
            "Request body must be an empty JSON object",
        )),
    }
}

fn is_updatable_source_type(source_type: &str) -> bool {
    matches!(source_type, "local" | "git" | "central" | "builtin")
}

fn ensure_updatable_source_type(source_type: &str) -> ApiResult<()> {
    if is_updatable_source_type(source_type) {
        Ok(())
    } else {
        Err(ApiError::new(
            400,
            "unsupported",
            format!("Skill source type '{source_type}' cannot be updated"),
        ))
    }
}

/// Early read-only rejection sharing the same policy table as `approve_write`.
/// `approve_write` still runs the authoritative check for every non-read-only
/// mode; this gate keeps the 403 `read_only` path pure and testable without a
/// desktop app handle.
fn ensure_skill_update_allowed(settings: &ControlApiSettings) -> ApiResult<()> {
    match decide(
        settings.approval_mode,
        RiskLevel::L1,
        settings.auto_approve_local_plugin_reload,
        false,
    ) {
        ApprovalDecision::Deny => Err(ApiError::read_only(
            "The control API is in read-only mode; enable writes in Settings > Agent Integration",
        )),
        ApprovalDecision::Allow | ApprovalDecision::Ask => Ok(()),
    }
}

/// Map the backend update outcome to the HTTP response contract.
///
/// - No target failed: 200 with the (redacted) update result.
/// - At least one target failed: 500 `skill_sync_failed` with a summary message
///   and the full update result under `error.details`. The Skill content was
///   still refreshed, and the next update retries failed targets.
fn skill_update_response(result: UpdateResultDto) -> ApiResult<Value> {
    let has_failed_target = result.targets.iter().any(|target| target.status == "error");
    if has_failed_target {
        let message = skill_commands::format_skill_sync_failure_message(&result);
        let details = serde_json::to_value(&result)?;
        return Err(ApiError::new(500, "skill_sync_failed", message).with_details(details));
    }
    Ok(super::routes::redacted(serde_json::to_value(&result)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::skills::types::UpdateTargetResultDto;
    use crate::control_api::settings::ControlApiApprovalMode;
    use serde_json::json;

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn sample_result(targets: Vec<UpdateTargetResultDto>) -> UpdateResultDto {
        UpdateResultDto {
            skill_id: "local:demo".to_string(),
            name: "demo-skill".to_string(),
            content_hash: Some("hash-1".to_string()),
            source_revision: None,
            updated_targets: targets
                .iter()
                .filter(|target| target.status == "ok")
                .map(|target| target.tool.clone())
                .collect(),
            content_changed: true,
            targets,
        }
    }

    fn target(tool: &str, status: &str, error: Option<&str>) -> UpdateTargetResultDto {
        UpdateTargetResultDto {
            tool: tool.to_string(),
            mode: "copy".to_string(),
            status: status.to_string(),
            target_path: format!("/tmp/{tool}/demo-skill"),
            synced_at: Some(42),
            error: error.map(str::to_string),
        }
    }

    #[test]
    fn route_resolution_handles_methods_and_unknown_paths() {
        let list = segments(&["skills"]);
        assert!(matches!(
            resolve_skills_route(&Method::GET, &list).unwrap(),
            SkillsRoute::List
        ));

        let update = segments(&["skills", "builtin:ai-toolbox", "update"]);
        match resolve_skills_route(&Method::POST, &update).unwrap() {
            SkillsRoute::Update { id } => assert_eq!(id, "builtin:ai-toolbox"),
            SkillsRoute::List => panic!("expected update route"),
        }

        let wrong_list_method = resolve_skills_route(&Method::POST, &list).unwrap_err();
        assert_eq!(wrong_list_method.status, 405);
        assert_eq!(wrong_list_method.code, "method_not_allowed");

        let wrong_update_method = resolve_skills_route(&Method::GET, &update).unwrap_err();
        assert_eq!(wrong_update_method.status, 405);
        assert_eq!(wrong_update_method.code, "method_not_allowed");

        for parts in [
            vec!["skills", "local:demo"],
            vec!["skills", "local:demo", "update", "extra"],
            vec!["skills", "local:demo", "other"],
            vec!["skills", "local:demo", "update", "extra", "segments"],
        ] {
            let error = resolve_skills_route(&Method::GET, &segments(&parts)).unwrap_err();
            assert_eq!(error.status, 404, "{parts:?}");
            assert_eq!(error.code, "not_found", "{parts:?}");
        }
    }

    #[test]
    fn empty_id_is_rejected_before_body_validation() {
        for id in ["", "   ", "\t"] {
            let error = validate_update_request(id, &json!({ "unexpected": true })).unwrap_err();
            assert_eq!(error.status, 400, "id={id:?}");
            assert_eq!(error.code, "bad_request", "id={id:?}");
            assert!(error.message.contains("Skill ID"), "{}", error.message);
        }
    }

    #[test]
    fn update_body_accepts_only_empty_object_or_null() {
        assert!(validate_update_request("local:demo", &json!({})).is_ok());
        assert!(validate_update_request("local:demo", &Value::Null).is_ok());

        let unknown = validate_update_request("local:demo", &json!({ "force": true }))
            .unwrap_err();
        assert_eq!(unknown.status, 400);
        assert!(unknown.message.contains("force"), "{}", unknown.message);

        for body in [json!([]), json!("update"), json!(1), json!(false)] {
            let error = validate_update_request("local:demo", &body).unwrap_err();
            assert_eq!(error.status, 400, "body={body}");
        }
    }

    #[test]
    fn only_local_git_central_and_builtin_sources_are_updatable() {
        for source_type in ["local", "git", "central", "builtin"] {
            assert!(is_updatable_source_type(source_type));
            assert!(ensure_updatable_source_type(source_type).is_ok());
        }
        for source_type in ["plugin", "repo", "market", ""] {
            assert!(!is_updatable_source_type(source_type));
            let error = ensure_updatable_source_type(source_type).unwrap_err();
            assert_eq!(error.status, 400, "source_type={source_type}");
            assert_eq!(error.code, "unsupported", "source_type={source_type}");
        }
    }

    #[test]
    fn read_only_mode_rejects_skill_update_with_403_read_only() {
        let read_only = ControlApiSettings {
            approval_mode: ControlApiApprovalMode::ReadOnly,
            ..ControlApiSettings::default()
        };
        let error = ensure_skill_update_allowed(&read_only).unwrap_err();
        assert_eq!(error.status, 403);
        assert_eq!(error.code, "read_only");

        assert!(ensure_skill_update_allowed(&ControlApiSettings::default()).is_ok());
    }

    #[test]
    fn successful_update_maps_to_200_with_targets() {
        let result = sample_result(vec![
            target("a_copy", "ok", None),
            target("b_missing", "skipped", Some("tool is not installed")),
        ]);
        let value = skill_update_response(result).expect("success response");
        assert_eq!(value["skill_id"], "local:demo");
        assert_eq!(value["name"], "demo-skill");
        assert_eq!(value["content_changed"], true);
        assert_eq!(value["updated_targets"], json!(["a_copy"]));
        assert_eq!(value["targets"][0]["status"], "ok");
        assert_eq!(value["targets"][1]["status"], "skipped");
        assert_eq!(value["targets"][1]["error"], "tool is not installed");
    }

    #[test]
    fn partial_target_failure_maps_to_500_with_redacted_details() {
        let result = sample_result(vec![
            target("a_fail", "error", Some("api_key = \"sk-live-secret\"")),
            target("z_ok", "ok", None),
        ]);
        let error = skill_update_response(result).unwrap_err();
        assert_eq!(error.status, 500);
        assert_eq!(error.code, "skill_sync_failed");
        assert!(error.message.contains("demo-skill"), "{}", error.message);
        assert!(error.message.contains("hash-1"), "{}", error.message);
        assert!(error.message.contains("1 target(s)"), "{}", error.message);
        assert!(error.message.contains("a_fail: "), "{}", error.message);

        let body = error.body();
        let serialized = body.to_string();
        assert!(
            !serialized.contains("sk-live-secret"),
            "failure details leaked a secret: {serialized}"
        );
        let details = &body["error"]["details"];
        assert_eq!(details["skill_id"], "local:demo");
        assert_eq!(details["content_changed"], true);
        assert_eq!(details["updated_targets"], json!(["z_ok"]));
        assert_eq!(details["targets"][0]["tool"], "a_fail");
        assert_eq!(details["targets"][0]["status"], "error");
        assert_eq!(details["targets"][1]["tool"], "z_ok");
    }
}
