//! M4b-2: the request chain reaches the plugin detector manager through
//! `PrivacyRuntime`, including the catalog's live availability bit.

use super::plugin_models::{load_catalog, test_support};
use super::*;
use crate::plugins::paths::PluginPaths;
use crate::plugins::store;
use crate::plugins::types::{
    InstalledPluginRecord, PluginContributions, PluginKind, PluginPrivacyModelsLauncher,
};
use serde_json::json;
use std::time::Duration;

fn plugin_settings() -> PrivacySettings {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.model.enabled = true;
    settings.model.name = Some("plugin:demo:v1".into());
    settings.model_scores.insert("plugin:demo:v1".into(), 0.8);
    settings
}

fn with_email_rule(mut settings: PrivacySettings) -> PrivacySettings {
    settings.rules.builtins.push("email".into());
    settings
}

fn body_with_content(content: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"messages":[{"role":"user","content": content}]})).unwrap()
}

fn request(runtime: &PrivacyRuntime, session: &str) -> PrivacyRequest {
    runtime
        .begin(
            "codex",
            &[("session_id".into(), session.into())],
            b"{}",
            None,
        )
        .unwrap()
        .unwrap()
}

/// Build a temporary app-data directory, database, and one local plugin record
/// whose launcher is the real `pf-serve` stub.
fn plugin_fixture(
    mode: &str,
    weights_present: bool,
    plugin_enabled: bool,
) -> (tempfile::TempDir, SqliteDbState, ProxyGatewayPaths, String) {
    plugin_fixture_with_min_score(mode, weights_present, plugin_enabled, None)
}

fn plugin_fixture_with_min_score(
    mode: &str,
    weights_present: bool,
    plugin_enabled: bool,
    min_score: Option<f64>,
) -> (tempfile::TempDir, SqliteDbState, ProxyGatewayPaths, String) {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let paths = ProxyGatewayPaths::new(root.path());
    let plugin_dir = root.path().join("plugin-demo");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let weights = root.path().join("demo-v1.gguf");
    if weights_present {
        std::fs::write(&weights, b"weights").unwrap();
    }

    let mut model = json!({
        "id": "v1",
        "name": "Demo Model",
        "path": weights.to_string_lossy(),
    });
    if let Some(score) = min_score {
        model["minScore"] = json!(score);
    }

    let record = InstalledPluginRecord {
        id: "demo".to_string(),
        spec: "local:demo".to_string(),
        package_name: "demo".to_string(),
        display_name: "Demo Plugin".to_string(),
        version: "1.0.0".to_string(),
        kind: PluginKind::Provider,
        enabled: plugin_enabled,
        source_type: "local".to_string(),
        local_path: plugin_dir.to_string_lossy().to_string(),
        contributions: PluginContributions {
            has_privacy_models: true,
            privacy_models: Some(PluginPrivacyModelsLauncher {
                command: test_support::stub_executable()
                    .to_string_lossy()
                    .to_string(),
                args: vec![mode.to_string()],
            }),
            ..PluginContributions::default()
        },
        options: json!({ "models": [model] }),
        ..InstalledPluginRecord::default()
    };
    store::upsert_installed_plugin(&db, &record).unwrap();
    (root, db, paths, "plugin:demo:v1".to_string())
}

fn builtin_status() -> models::PrivacyModelStatus {
    models::PrivacyModelStatus {
        model: models::MODEL_NAME.to_string(),
        revision: models::MODEL_REVISION.to_string(),
        state: models::PrivacyModelState::Absent,
        downloaded_bytes: 0,
        total_bytes: 0,
        error: None,
        runtime_available: true,
    }
}

#[test]
fn plugin_model_redacts_through_the_runtime_manager() {
    let (_root, db, paths, model_id) = plugin_fixture("ok", true, true);
    let runtime = PrivacyRuntime::new(Some(&db), Some(&paths));
    runtime.publish(CompiledPolicy::compile(&plugin_settings()).unwrap());
    let manager = runtime.plugin_models().expect("runtime owns a manager");

    let request = request(&runtime, "plugin-happy");
    let redacted = request.redact_text("Hello Alice", false).unwrap();
    assert!(redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert!(!redacted.contains("Alice"), "{redacted}");

    let detail = request.detail();
    assert_eq!(detail.model_used.as_deref(), Some(model_id.as_str()));
    assert_eq!(detail.model_failed, None);
    assert_eq!(detail.matched_values, 1);
    let hit = detail
        .hits
        .iter()
        .find(|hit| hit.by == "model")
        .expect("model hit");
    assert_eq!(hit.rule_id, format!("model:{model_id}"));
    assert_eq!(hit.kind, "PRIVATE_PERSON");
    assert_eq!(hit.action, "mask");
    assert!(manager.is_ready(&model_id));
}

#[test]
fn plugin_declared_min_score_applies_without_a_saved_score() {
    let (_root, db, paths, model_id) = plugin_fixture_with_min_score("ok", true, true, Some(0.99));
    let runtime = PrivacyRuntime::new(Some(&db), Some(&paths));
    let mut settings = plugin_settings();
    settings.model_scores.remove(&model_id);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());

    // The stub scores Alice 0.98; the package's 0.99 default must filter it.
    let declared_score_request = request(&runtime, "plugin-declared-score");
    let redacted = declared_score_request
        .redact_text("Hello Alice", false)
        .unwrap();
    assert!(!redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert!(redacted.contains("Alice"), "{redacted}");
    assert!(declared_score_request
        .detail()
        .hits
        .iter()
        .all(|hit| hit.by != "model"));

    // A user-saved score still wins over the package default.
    settings.model_scores.insert(model_id.clone(), 0.8);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
    let saved_score_request = request(&runtime, "plugin-saved-score");
    let redacted = saved_score_request
        .redact_text("Hello Alice", false)
        .unwrap();
    assert!(redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert!(!redacted.contains("Alice"), "{redacted}");
}

#[test]
fn load_error_degrades_to_rules_without_blocking_the_request() {
    let (_root, db, paths, _model_id) = plugin_fixture("loaderror", true, true);
    let runtime = PrivacyRuntime::new(Some(&db), Some(&paths));
    runtime.publish(CompiledPolicy::compile(&with_email_rule(plugin_settings())).unwrap());

    let body = body_with_content("mail alice@example.com");
    let request = runtime.begin("codex", &[], &body, None).unwrap().unwrap();
    let prepared = request.prepare(&body, "openai_responses").unwrap();
    let value: Value = serde_json::from_slice(&prepared).unwrap();
    let redacted = value["messages"][0]["content"].as_str().unwrap();
    assert!(redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert!(!redacted.contains("alice@example.com"), "{redacted}");

    let detail = request.detail();
    assert_eq!(detail.model_used, None);
    assert_eq!(detail.model_failed.as_deref(), Some("load"));
    let hit = detail
        .hits
        .iter()
        .find(|hit| hit.by == "rule")
        .expect("rule hit");
    assert_eq!(hit.kind, "EMAIL");
    assert_eq!(hit.action, "mask");
}

#[test]
fn missing_weights_and_disabled_plugins_record_unavailable() {
    for (weights_present, plugin_enabled, label) in [
        (false, true, "missing weights"),
        (true, false, "disabled plugin"),
    ] {
        let (_root, db, paths, _model_id) = plugin_fixture("ok", weights_present, plugin_enabled);
        let runtime = PrivacyRuntime::new(Some(&db), Some(&paths));
        runtime.publish(CompiledPolicy::compile(&with_email_rule(plugin_settings())).unwrap());

        let request = request(&runtime, label);
        let redacted = request
            .redact_text("mail alice@example.com", false)
            .unwrap();
        assert!(redacted.contains(TOKEN_PREFIX), "{label}: {redacted}");
        assert!(
            !redacted.contains("alice@example.com"),
            "{label}: {redacted}"
        );

        let detail = request.detail();
        assert_eq!(detail.model_used, None, "{label}");
        assert_eq!(
            detail.model_failed.as_deref(),
            Some("unavailable"),
            "{label}"
        );
        assert!(
            detail.hits.iter().any(|hit| hit.by == "rule"),
            "{label}: {:?}",
            detail.hits
        );
    }
}

#[test]
fn preview_never_starts_a_plugin_process() {
    // The stub exists and the plugin is enabled, but the weights are missing
    // and preview mode must not consult the manager at all.
    let (_root, db, paths, model_id) = plugin_fixture("ok", false, true);
    let runtime = PrivacyRuntime::new(Some(&db), Some(&paths));
    runtime.publish(CompiledPolicy::compile(&with_email_rule(plugin_settings())).unwrap());
    let manager = runtime.plugin_models().expect("runtime owns a manager");

    let request = runtime
        .begin("preview", &[], b"{}", None)
        .unwrap()
        .expect("preview request");
    let redacted = request
        .preview_redact_text("mail alice@example.com", false)
        .unwrap();
    assert!(redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert!(!redacted.contains("alice@example.com"), "{redacted}");

    let detail = request.detail();
    assert_eq!(detail.model_used, None);
    assert_eq!(detail.model_failed, None);
    assert!(detail.hits.iter().any(|hit| hit.by == "rule"));
    assert!(!manager.is_ready(&model_id));

    let preview = preview_settings(
        with_email_rule(plugin_settings()),
        "mail alice@example.com".into(),
    )
    .unwrap();
    assert_eq!(preview.detail.model_used, None);
    assert_eq!(preview.detail.model_failed, None);
    assert!(!preview.redacted.contains("alice@example.com"));
}

#[test]
fn catalog_reports_live_plugin_runtime_availability() {
    let (_root, db, paths, model_id) = plugin_fixture("ok", true, true);
    let runtime = PrivacyRuntime::new(Some(&db), Some(&paths));
    let manager = runtime.plugin_models().expect("runtime owns a manager");
    let plugin_paths = PluginPaths::new(paths.app_data_dir());

    let catalog = load_catalog(
        &db,
        &plugin_paths,
        Some(&model_id),
        &builtin_status(),
        Some(manager.as_ref()),
    )
    .unwrap();
    let entry = catalog
        .models
        .iter()
        .find(|entry| entry.id == model_id)
        .expect("plugin entry");
    assert!(!entry.runtime_available);

    manager
        .scan(&model_id, "Hello Alice", 0.5, Duration::from_secs(30))
        .unwrap();
    let catalog = load_catalog(
        &db,
        &plugin_paths,
        Some(&model_id),
        &builtin_status(),
        Some(manager.as_ref()),
    )
    .unwrap();
    let entry = catalog
        .models
        .iter()
        .find(|entry| entry.id == model_id)
        .expect("plugin entry");
    assert!(entry.runtime_available);

    manager.stop();
    let catalog = load_catalog(
        &db,
        &plugin_paths,
        Some(&model_id),
        &builtin_status(),
        Some(manager.as_ref()),
    )
    .unwrap();
    let entry = catalog
        .models
        .iter()
        .find(|entry| entry.id == model_id)
        .expect("plugin entry");
    assert!(!entry.runtime_available);
}
