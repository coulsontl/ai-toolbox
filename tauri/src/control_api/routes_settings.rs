//! `/v1/settings` (application settings) and `/v1/privacy/settings` routes.
//!
//! Both writes reuse the desktop commands (`settings::commands::save_settings`
//! and `proxy_gateway_update_privacy_settings`), so validation, tray refresh,
//! policy recompilation and event broadcasting stay in one place. This module
//! only parses the partial patch and redacts the read boundary.
//!
//! Redaction is deliberately asymmetric:
//! - `GET /v1/settings` masks credentials; its response must never be saved
//!   back verbatim.
//! - `GET /v1/privacy/settings` is returned as stored: `words` and custom rule
//!   patterns are the user's own masking configuration, and the generic text
//!   redaction would corrupt them.

use hyper::Method;
use serde_json::Value;
use tauri::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::redact::redact_value;
use super::routes::{approve_write, merge_settings_patch, merge_settings_patch_after_approval};
use super::ServerContext;
use crate::coding::proxy_gateway::commands as gateway_commands;
use crate::coding::proxy_gateway::privacy::PrivacySettingsUpdate;
use crate::coding::proxy_gateway::ProxyGatewayState;
use crate::db::SqliteDbState;
use crate::settings::commands as settings_commands;
use crate::settings::types::AppSettings;

/// Fields `PrivacySettingsUpdate` understands. Used to reject typos instead of
/// accepting a body that silently updates nothing.
const PRIVACY_SETTING_FIELDS: &[&str] = &[
    "enabled",
    "rules",
    "actions",
    "words",
    "words_any_case",
    "words_whole",
    "keep_key_shape",
    "notify_masked",
    "route_to",
    "model",
    "model_scores",
];

pub async fn dispatch_app_settings(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: Value,
) -> ApiResult<Value> {
    if segments.len() != 1 || segments.first().map(String::as_str) != Some("settings") {
        return Err(ApiError::not_found(format!(
            "Unknown control API path '/{}'",
            segments.join("/")
        )));
    }
    match method {
        &Method::GET => {
            let settings = settings_commands::get_settings(sqlite_state(context))
                .await
                .map_err(ApiError::from)?;
            redacted_app_settings(settings)
        }
        &Method::PUT => save_app_settings(context, &body).await,
        _ => Err(method_not_allowed(method, "/v1/settings")),
    }
}

async fn save_app_settings(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    // Read the raw record first: merging into the redacted DTO would write
    // `***` over real WebDAV/S3 credentials. This pass only validates the
    // patch (unknown top-level field, wrong type, empty object) so the caller
    // gets a 400 before a desktop dialog ever appears.
    let current = settings_commands::get_settings(sqlite_state(context))
        .await
        .map_err(ApiError::from)?;
    merge_settings_patch(&current, body, "settings")?;
    approve_write(
        context,
        RiskLevel::L1,
        "settings.update",
        "Update the application settings",
        None,
        false,
    )
    .await?;
    // The approval wait spans up to `approvalTimeoutSecs`; saving the snapshot
    // validated above would roll back settings written while the dialog was
    // open. Re-read the latest record and re-apply the same patch, so only the
    // post-approval read-merge-write window remains (same class as
    // `set_manual_cli_path`).
    let merged = merge_settings_patch_after_approval(
        async {
            settings_commands::get_settings(sqlite_state(context))
                .await
                .map_err(ApiError::from)
        },
        body,
        "settings",
    )
    .await?;
    settings_commands::save_settings(sqlite_state(context), context.app.clone(), merged)
        .await
        .map_err(ApiError::from)?;
    let saved = settings_commands::get_settings(sqlite_state(context))
        .await
        .map_err(ApiError::from)?;
    redacted_app_settings(saved)
}

fn redacted_app_settings(settings: AppSettings) -> ApiResult<Value> {
    let mut value = serde_json::to_value(settings)?;
    redact_value(&mut value);
    Ok(value)
}

pub async fn dispatch_privacy(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: Value,
) -> ApiResult<Value> {
    if segments.len() != 2
        || segments.first().map(String::as_str) != Some("privacy")
        || segments.get(1).map(String::as_str) != Some("settings")
    {
        return Err(ApiError::not_found(format!(
            "Unknown control API path '/{}'",
            segments.join("/")
        )));
    }
    match method {
        &Method::GET => {
            let settings = gateway_commands::proxy_gateway_get_privacy_settings(
                sqlite_state(context),
            )
            .await
            .map_err(ApiError::from)?;
            // Deliberately NOT redacted: `words` / `rules` are the user's own
            // masking configuration, not credentials.
            Ok(serde_json::to_value(settings)?)
        }
        &Method::PUT => {
            let update = parse_privacy_update(&body)?;
            approve_write(
                context,
                RiskLevel::L1,
                "privacy.settings.update",
                "Update the gateway data-masking settings",
                None,
                false,
            )
            .await?;
            let saved = gateway_commands::proxy_gateway_update_privacy_settings(
                gateway_state(context),
                sqlite_state(context),
                update,
            )
            .await
            .map_err(privacy_update_error)?;
            Ok(serde_json::to_value(saved)?)
        }
        _ => Err(method_not_allowed(method, "/v1/privacy/settings")),
    }
}

fn parse_privacy_update(body: &Value) -> ApiResult<PrivacySettingsUpdate> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    for key in object.keys() {
        if !PRIVACY_SETTING_FIELDS.contains(&key.as_str()) {
            return Err(ApiError::bad_request(format!(
                "Unknown privacy settings field '{key}'"
            )));
        }
    }
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one privacy settings field",
        ));
    }
    serde_json::from_value(body.clone())
        .map_err(|error| ApiError::bad_request(format!("Invalid privacy settings patch: {error}")))
}

/// Privacy validation failures carry stable `privacy_*` codes; they are
/// fixable input errors, not internal failures.
fn privacy_update_error(message: String) -> ApiError {
    if message.starts_with("privacy_") {
        ApiError::bad_request(message)
    } else {
        ApiError::from(message)
    }
}

fn method_not_allowed(method: &Method, path: &str) -> ApiError {
    ApiError::new(
        405,
        "method_not_allowed",
        format!("Method {method} is not allowed on '{path}'"),
    )
}

fn sqlite_state(context: &ServerContext) -> tauri::State<'_, SqliteDbState> {
    context.app.state::<SqliteDbState>()
}

fn gateway_state(context: &ServerContext) -> tauri::State<'_, ProxyGatewayState> {
    context.app.state::<ProxyGatewayState>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings_with_credentials() -> AppSettings {
        let mut settings = AppSettings::default();
        settings.webdav.url = "https://dav-user:dav-pass@dav.example.test/remote".to_string();
        settings.webdav.password = "hunter2".to_string();
        settings.s3.access_key = "AKIAEXAMPLE".to_string();
        settings.s3.secret_key = "short-s3-secret".to_string();
        settings.s3.endpoint_url =
            "https://minio-user:minio-pass@minio.example.test".to_string();
        settings.proxy_url = "http://proxy-user:proxy-pass@proxy.test:8080".to_string();
        settings
    }

    #[test]
    fn app_settings_read_masks_credentials_and_url_userinfo() {
        let value = redacted_app_settings(settings_with_credentials()).unwrap();
        assert_eq!(value["webdav"]["password"], "***");
        assert_eq!(value["s3"]["access_key"], "***");
        assert_eq!(value["s3"]["secret_key"], "***");
        assert_eq!(value["webdav"]["url"], "https://***@dav.example.test/remote");
        assert_eq!(value["s3"]["endpoint_url"], "https://***@minio.example.test");
        assert_eq!(value["proxy_url"], "http://***@proxy.test:8080");
        let text = value.to_string();
        for secret in [
            "hunter2",
            "AKIAEXAMPLE",
            "short-s3-secret",
            "dav-pass",
            "minio-pass",
            "proxy-pass",
        ] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }
        // Non-secret fields stay readable.
        assert_eq!(value["theme"], "system");
        assert_eq!(value["webdav"]["username"], "");
    }

    #[test]
    fn app_settings_patch_preserves_masked_secrets() {
        let current = settings_with_credentials();
        let merged = merge_settings_patch(
            &current,
            &json!({
                "theme": "dark",
                "webdav": {"password": "***"},
                "s3": {"secret_key": null}
            }),
            "settings",
        )
        .unwrap();
        assert_eq!(merged.theme, "dark");
        assert_eq!(merged.webdav.password, "hunter2");
        assert_eq!(merged.s3.secret_key, "short-s3-secret");
        // Nested merge keeps fields the patch did not name.
        assert_eq!(
            merged.webdav.url,
            "https://dav-user:dav-pass@dav.example.test/remote"
        );
        assert_eq!(merged.s3.access_key, "AKIAEXAMPLE");
    }

    /// The dialog can stay open for `approvalTimeoutSecs`; a write landing in
    /// that window must survive the approval-triggered save.
    #[tokio::test]
    async fn approval_merge_applies_the_patch_to_the_latest_settings() {
        let mut latest = settings_with_credentials();
        latest.theme = "light".to_string();
        latest.language = "zh-CN".to_string(); // written while the dialog was open

        let merged = merge_settings_patch_after_approval(
            async { Ok::<AppSettings, ApiError>(latest) },
            &json!({"theme": "dark"}),
            "settings",
        )
        .await
        .unwrap();

        assert_eq!(merged.theme, "dark");
        assert_eq!(merged.language, "zh-CN", "concurrent write was rolled back");
        assert_eq!(merged.webdav.password, "hunter2");
    }

    #[test]
    fn app_settings_patch_can_clear_a_secret_with_an_empty_string() {
        let current = settings_with_credentials();
        let merged = merge_settings_patch(
            &current,
            &json!({"webdav": {"password": ""}}),
            "settings",
        )
        .unwrap();
        assert_eq!(merged.webdav.password, "");
    }

    #[test]
    fn app_settings_patch_rejects_unknown_fields() {
        let current = AppSettings::default();
        let error =
            merge_settings_patch(&current, &json!({"unknown": true}), "settings").unwrap_err();
        assert_eq!(error.status, 400);
        assert!(error.message.contains("Unknown settings field"));
    }

    #[test]
    fn privacy_update_accepts_partial_fields_and_rejects_unknown_ones() {
        let update =
            parse_privacy_update(&json!({"enabled": true, "words": ["secret-word"]})).unwrap();
        assert_eq!(update.enabled, Some(true));
        assert_eq!(update.words, Some(vec!["secret-word".to_string()]));

        let error = parse_privacy_update(&json!({"bogus": 1})).unwrap_err();
        assert_eq!(error.status, 400);
        assert!(error.message.contains("Unknown privacy settings field"));

        assert_eq!(parse_privacy_update(&json!({})).unwrap_err().status, 400);
        assert_eq!(parse_privacy_update(&json!([])).unwrap_err().status, 400);
        assert_eq!(
            parse_privacy_update(&json!({"enabled": "yes"}))
                .unwrap_err()
                .status,
            400
        );
    }

    #[test]
    fn privacy_validation_codes_map_to_bad_request() {
        let error = privacy_update_error("privacy_regex_invalid: rule-1".to_string());
        assert_eq!(error.status, 400);
        assert_eq!(error.code, "bad_request");
        let error = privacy_update_error("database is locked".to_string());
        assert_eq!(error.status, 500);
    }
}
