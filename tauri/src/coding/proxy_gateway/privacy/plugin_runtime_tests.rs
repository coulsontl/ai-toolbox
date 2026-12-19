//! M4b-2: the request chain reaches the plugin detector manager through
//! `PrivacyRuntime`, including the catalog's live availability bit.

use super::plugin_models::{load_catalog, test_support};
use super::*;
use crate::plugins::paths::PluginPaths;
use crate::plugins::store;
use crate::plugins::types::{
    InstalledPluginRecord, PluginContributions, PluginKind, PluginLocalizedText,
    PluginPrivacyModelsLauncher, PluginPrivacyRuleCategory, PluginPrivacyRulesManifest,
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
        runtime_download_supported: true,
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
fn load_error_blocks_the_request_before_it_is_sent() {
    let (_root, db, paths, _model_id) = plugin_fixture("loaderror", true, true);
    let runtime = PrivacyRuntime::new(Some(&db), Some(&paths));
    runtime.publish(CompiledPolicy::compile(&with_email_rule(plugin_settings())).unwrap());

    let body = body_with_content("mail alice@example.com");
    let request = runtime.begin("codex", &[], &body, None).unwrap().unwrap();
    let error = request
        .prepare(&body, "openai_responses")
        .err()
        .expect("a plugin load failure must block the request");
    assert_eq!(error, "privacy_model_failed: load");
    assert!(!error.contains("alice@example.com"), "{error}");

    let detail = request.detail();
    assert_eq!(detail.model_used, None);
    assert_eq!(detail.model_failed.as_deref(), Some("load"));
    assert!(detail.hits.is_empty(), "{:?}", detail.hits);
}

#[test]
fn missing_weights_and_disabled_plugins_fail_closed_as_unavailable() {
    for (weights_present, plugin_enabled, label) in [
        (false, true, "missing weights"),
        (true, false, "disabled plugin"),
    ] {
        let (_root, db, paths, _model_id) = plugin_fixture("ok", weights_present, plugin_enabled);
        let runtime = PrivacyRuntime::new(Some(&db), Some(&paths));
        runtime.publish(CompiledPolicy::compile(&with_email_rule(plugin_settings())).unwrap());

        let request = request(&runtime, label);
        let error = request
            .redact_text("mail alice@example.com", false)
            .err()
            .expect("an unavailable plugin model must block the request");
        assert_eq!(error, "privacy_model_failed: unavailable", "{label}");
        assert!(!error.contains("alice@example.com"), "{label}: {error}");

        let detail = request.detail();
        assert_eq!(detail.model_used, None, "{label}");
        assert_eq!(
            detail.model_failed.as_deref(),
            Some("unavailable"),
            "{label}"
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


// ---------------------------------------------------------------------------
// P1-6: privacyRules rule packs

struct RulePackFixture {
    _root: tempfile::TempDir,
    db: SqliteDbState,
    paths: ProxyGatewayPaths,
    category_id: String,
    detector_id: String,
}

fn rule_pack_settings() -> PrivacySettings {
    PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    }
}

fn rule_pack_fixture(
    mode: &str,
    plugin_enabled: bool,
    copy_launcher: bool,
    category_default_on: bool,
) -> RulePackFixture {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let paths = ProxyGatewayPaths::new(root.path());
    let plugin_dir = root.path().join("plugin-rules");
    let bin_dir = plugin_dir.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let executable_name = format!("detect{}", std::env::consts::EXE_SUFFIX);
    if copy_launcher {
        std::fs::copy(test_support::stub_executable(), bin_dir.join(&executable_name)).unwrap();
    }
    let manifest = PluginPrivacyRulesManifest {
        command: format!("bin/{executable_name}"),
        args: vec![mode.to_string()],
        name: PluginLocalizedText::from_text("Person Rules"),
        summary: PluginLocalizedText::from_text("Detects names"),
        categories: vec![PluginPrivacyRuleCategory {
            id: "person".to_string(),
            name: PluginLocalizedText::from_text("Person names"),
            summary: PluginLocalizedText::from_text("Masks names"),
            label: "PRIVATE_PERSON".to_string(),
            on: category_default_on,
        }],
    };
    let record = InstalledPluginRecord {
        id: "rules".to_string(),
        spec: "local:rules".to_string(),
        package_name: "privacy-rules-demo".to_string(),
        display_name: "Rules Plugin".to_string(),
        version: "1.0.0".to_string(),
        kind: PluginKind::Extension,
        enabled: plugin_enabled,
        source_type: "local".to_string(),
        local_path: plugin_dir.to_string_lossy().to_string(),
        contributions: PluginContributions {
            has_privacy_rules: true,
            ..PluginContributions::default()
        },
        privacy_rules: Some(manifest),
        ..InstalledPluginRecord::default()
    };
    store::upsert_installed_plugin(&db, &record).unwrap();
    RulePackFixture {
        _root: root,
        db,
        paths,
        category_id: "plugin:privacy-rules-demo:person".to_string(),
        detector_id: "rules:plugin:privacy-rules-demo".to_string(),
    }
}

#[test]
fn rule_pack_redacts_matching_labels_through_the_runtime_manager() {
    let fixture = rule_pack_fixture("ok", true, true, true);
    let runtime = PrivacyRuntime::new(Some(&fixture.db), Some(&fixture.paths));
    runtime.publish(CompiledPolicy::compile(&rule_pack_settings()).unwrap());
    let manager = runtime.plugin_models().expect("runtime owns a manager");

    let request = request(&runtime, "rule-pack-text");
    let redacted = request.redact_text("Hello Alice", false).unwrap();
    assert!(redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert!(!redacted.contains("Alice"), "{redacted}");
    let detail = request.detail();
    assert_eq!(detail.model_used, None);
    assert_eq!(detail.model_failed, None);
    assert_eq!(detail.matched_values, 1);
    let hit = detail
        .hits
        .iter()
        .find(|hit| hit.by == "model")
        .expect("rule pack hit");
    assert_eq!(hit.rule_id, fixture.category_id);
    assert_eq!(hit.kind, "PRIVATE_PERSON");
    assert_eq!(hit.action, "mask");
    assert!(manager.is_ready(&fixture.detector_id));

    // The body prefetch path tags and caches the same rule pack spans.
    let body = body_with_content("contact Alice today");
    let request = runtime
        .begin("codex", &[], &body, None)
        .unwrap()
        .expect("live request");
    let prepared = request.prepare(&body, "openai_responses").unwrap();
    let value: serde_json::Value = serde_json::from_slice(&prepared).unwrap();
    let content = value["messages"][0]["content"].as_str().unwrap();
    assert!(content.contains(TOKEN_PREFIX), "{content}");
    assert!(!content.contains("Alice"), "{content}");
    assert_eq!(request.detail().model_failed, None);
    assert!(request
        .detail()
        .hits
        .iter()
        .any(|hit| hit.rule_id == fixture.category_id && hit.kind == "PRIVATE_PERSON"));
}

#[test]
fn rule_pack_category_switches_control_detection_and_launch() {
    let fixture = rule_pack_fixture("ok", true, true, true);
    let runtime = PrivacyRuntime::new(Some(&fixture.db), Some(&fixture.paths));
    let manager = runtime.plugin_models().expect("runtime owns a manager");
    let mut settings = rule_pack_settings();
    settings
        .plugin_rule_categories
        .insert(fixture.category_id.clone(), false);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());

    let off_request = request(&runtime, "rule-pack-off");
    let redacted = off_request.redact_text("Hello Alice", false).unwrap();
    assert!(redacted.contains("Alice"), "{redacted}");
    assert!(!redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert_eq!(off_request.detail().model_failed, None);
    assert!(off_request.detail().hits.is_empty());
    assert!(
        !manager.is_ready(&fixture.detector_id),
        "an all-off pack must not launch"
    );

    // A category whose manifest default is off stays off until switched on.
    let default_off = rule_pack_fixture("ok", true, true, false);
    let runtime = PrivacyRuntime::new(Some(&default_off.db), Some(&default_off.paths));
    let manager = runtime.plugin_models().expect("runtime owns a manager");
    runtime.publish(CompiledPolicy::compile(&rule_pack_settings()).unwrap());
    let default_off_request = request(&runtime, "rule-pack-default-off");
    let redacted = default_off_request.redact_text("Hello Alice", false).unwrap();
    assert!(redacted.contains("Alice"), "{redacted}");
    assert!(!manager.is_ready(&default_off.detector_id));

    let mut settings = rule_pack_settings();
    settings
        .plugin_rule_categories
        .insert(default_off.category_id.clone(), true);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
    let switched_on_request = request(&runtime, "rule-pack-switched-on");
    let redacted = switched_on_request
        .redact_text("Hello Alice", false)
        .unwrap();
    assert!(redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert!(!redacted.contains("Alice"), "{redacted}");
    assert!(manager.is_ready(&default_off.detector_id));
}

#[test]
fn disabled_rule_pack_plugins_never_launch_or_fail_requests() {
    let fixture = rule_pack_fixture("ok", false, true, true);
    let runtime = PrivacyRuntime::new(Some(&fixture.db), Some(&fixture.paths));
    runtime.publish(CompiledPolicy::compile(&rule_pack_settings()).unwrap());
    let manager = runtime.plugin_models().expect("runtime owns a manager");

    let request = request(&runtime, "rule-pack-disabled-plugin");
    let redacted = request.redact_text("Hello Alice", false).unwrap();
    assert!(redacted.contains("Alice"), "{redacted}");
    assert!(!redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert_eq!(request.detail().model_failed, None);
    assert!(request.detail().hits.is_empty());
    assert!(!manager.is_ready(&fixture.detector_id));
}

#[test]
fn rule_pack_launcher_failures_fail_closed() {
    for (copy_launcher, mode, expected_code, label) in [
        (false, "ok", "unavailable", "missing launcher"),
        (true, "loaderror", "load", "launcher load error"),
    ] {
        let fixture = rule_pack_fixture(mode, true, copy_launcher, true);
        let runtime = PrivacyRuntime::new(Some(&fixture.db), Some(&fixture.paths));
        runtime.publish(CompiledPolicy::compile(&rule_pack_settings()).unwrap());

        let request = request(&runtime, label);
        let error = request
            .redact_text("Hello Alice", false)
            .err()
            .unwrap_or_else(|| panic!("{label}: a broken rule pack must fail closed"));
        assert_eq!(error, format!("privacy_model_failed: {expected_code}"), "{label}");
        assert!(!error.contains("Alice"), "{label}: {error}");
        assert_eq!(
            request.detail().model_failed.as_deref(),
            Some(expected_code),
            "{label}"
        );
        assert!(request.detail().hits.is_empty(), "{label}");
    }
}

#[test]
fn preview_never_starts_a_rule_pack_process() {
    let fixture = rule_pack_fixture("ok", true, true, true);
    let runtime = PrivacyRuntime::new(Some(&fixture.db), Some(&fixture.paths));
    runtime.publish(CompiledPolicy::compile(&rule_pack_settings()).unwrap());
    let manager = runtime.plugin_models().expect("runtime owns a manager");

    let request = runtime
        .begin("preview", &[], b"{}", None)
        .unwrap()
        .expect("preview request");
    let redacted = request.preview_redact_text("Hello Alice", false).unwrap();
    assert!(redacted.contains("Alice"), "{redacted}");
    assert!(!redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert_eq!(request.detail().model_failed, None);
    assert!(request.detail().hits.is_empty());
    assert!(!manager.is_ready(&fixture.detector_id));

    let preview = preview_settings(rule_pack_settings(), "Hello Alice".into()).unwrap();
    assert!(preview.redacted.contains("Alice"));
    assert_eq!(preview.detail.model_failed, None);
    assert!(preview.detail.hits.is_empty());
}
