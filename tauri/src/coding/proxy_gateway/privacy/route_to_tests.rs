//! M4d: `route_to` policy compilation and the request pre-scan.

use super::*;
use serde_json::json;

type ScanResult = Result<models::ModelScan, models::PrivacyModelError>;

struct FakeDetector {
    calls: Mutex<usize>,
}

impl FakeDetector {
    fn new() -> Self {
        Self {
            calls: Mutex::new(0),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

impl ModelDetector for FakeDetector {
    fn scan(&self, text: &str, _min_score: f32, _budget: Duration) -> ScanResult {
        *self.calls.lock().unwrap() += 1;
        let mut spans = Vec::new();
        if let Some(start) = text.find("private") {
            spans.push(models::ModelSpan {
                start,
                end: start + "private".len(),
                kind: "EMAIL",
                score: 0.9,
            });
        }
        Ok(models::ModelScan {
            spans,
            timed_out: false,
            truncated: false,
        })
    }
}

fn base_settings() -> PrivacySettings {
    PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    }
}

fn settings_with_literal(pattern: &str) -> PrivacySettings {
    let mut settings = base_settings();
    settings.rules.custom.push(PrivacyCustomRule {
        id: "route".into(),
        name: "Route".into(),
        enabled: true,
        kind: PrivacyRuleKind::Literal,
        pattern: pattern.into(),
        priority: 200,
        value_kind: "CUSTOM".into(),
    });
    settings
}

fn runtime_with(settings: PrivacySettings) -> PrivacyRuntime {
    let runtime = PrivacyRuntime::new(None, None);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
    runtime
}

fn begin_request(runtime: &PrivacyRuntime, session: &str) -> PrivacyRequest {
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

fn empty_update(route_to: Option<Option<String>>) -> PrivacySettingsUpdate {
    PrivacySettingsUpdate {
        enabled: None,
        rules: None,
        actions: None,
        words: None,
        words_any_case: None,
        words_whole: None,
        keep_key_shape: None,
        notify_masked: None,
        route_to,
        model: None,
        model_scores: None,
    }
}

#[test]
fn compile_normalizes_and_validates_route_to() {
    let mut settings = base_settings();
    settings.route_to = Some("  target-model  ".into());
    let policy = CompiledPolicy::compile(&settings).unwrap();
    assert_eq!(policy.route_to.as_deref(), Some("target-model"));

    let mut empty = base_settings();
    empty.route_to = Some("   ".into());
    assert_eq!(CompiledPolicy::compile(&empty).unwrap().route_to, None);

    let mut control = base_settings();
    control.route_to = Some("target\u{7}model".into());
    assert_eq!(
        CompiledPolicy::compile(&control).err().unwrap(),
        "privacy_route_to_invalid"
    );

    let mut newline = base_settings();
    newline.route_to = Some("target\nmodel".into());
    assert_eq!(
        CompiledPolicy::compile(&newline).err().unwrap(),
        "privacy_route_to_invalid"
    );

    let mut long = base_settings();
    long.route_to = Some("a".repeat(513));
    assert_eq!(
        CompiledPolicy::compile(&long).err().unwrap(),
        "privacy_route_to_invalid"
    );

    let mut exact = base_settings();
    let exact_value = "a".repeat(512);
    exact.route_to = Some(exact_value.clone());
    assert_eq!(
        CompiledPolicy::compile(&exact).unwrap().route_to.as_deref(),
        Some(exact_value.as_str())
    );

    assert!(CompiledPolicy::disabled().route_to.is_none());

    let legacy: PrivacySettings = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
    assert_eq!(legacy.route_to, None);
}

#[test]
fn update_settings_trims_route_to_and_rejects_invalid_values() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let (saved, policy) = update_settings(
        &db,
        PrivacySettingsUpdate {
            enabled: Some(true),
            ..empty_update(Some(Some("  target-model  ".into())))
        },
    )
    .unwrap();
    assert_eq!(saved.route_to.as_deref(), Some("target-model"));
    assert_eq!(policy.route_to.as_deref(), Some("target-model"));
    assert_eq!(
        load_settings(&db).unwrap().route_to.as_deref(),
        Some("target-model")
    );

    let (saved, policy) = update_settings(&db, empty_update(Some(Some("   ".into())))).unwrap();
    assert_eq!(saved.route_to, None);
    assert!(policy.route_to.is_none());

    let error = update_settings(&db, empty_update(Some(Some("bad\u{0007}model".into()))))
        .err()
        .expect("a control character must be rejected");
    assert_eq!(error, "privacy_route_to_invalid");
    // A rejected save keeps the previous record.
    assert_eq!(load_settings(&db).unwrap().route_to, None);

    update_settings(&db, empty_update(Some(Some("kept-model".into())))).unwrap();
    let (saved, _) = update_settings(&db, empty_update(Some(None))).unwrap();
    assert_eq!(saved.route_to, None);
}

#[test]
fn request_route_to_reads_the_policy_snapshot() {
    let runtime = PrivacyRuntime::new(None, None);
    let mut first = base_settings();
    first.route_to = Some("first-model".into());
    runtime.publish(CompiledPolicy::compile(&first).unwrap());
    let request = begin_request(&runtime, "one");
    assert_eq!(request.route_to(), Some("first-model"));

    let mut second = base_settings();
    second.route_to = Some("second-model".into());
    runtime.publish(CompiledPolicy::compile(&second).unwrap());
    // The in-flight request keeps its snapshot; a later request sees the new one.
    assert_eq!(request.route_to(), Some("first-model"));
    assert_eq!(
        begin_request(&runtime, "two").route_to(),
        Some("second-model")
    );
}

#[test]
fn route_scan_detects_mask_hits_without_recording_detail() {
    let runtime = runtime_with(settings_with_literal("secret-value"));
    let request = begin_request(&runtime, "one");
    assert!(request
        .route_to_would_mask(br#"{"input":"secret-value"}"#)
        .unwrap());
    let detail = request.detail();
    assert_eq!(detail.matched_values, 0);
    assert!(detail.hits.is_empty());
    assert!(detail.rules.is_empty());
    assert!(!detail.failed);
    assert!(runtime.mappings.lock().unwrap().by_token.is_empty());
}

#[test]
fn route_scan_returns_hit_summaries_without_placeholders_or_originals() {
    let runtime = runtime_with(settings_with_literal("secret-value"));
    let request = begin_request(&runtime, "one");
    let hits = request
        .scan_route_to_hits(br#"{"input":"secret-value"}"#)
        .unwrap()
        .expect("the pre-scan must report why it would mask");

    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, "CUSTOM");
    assert_eq!(hits[0].rule_id, "route");
    assert_eq!(hits[0].by, "rule");
    assert_eq!(hits[0].placeholder, "");
    assert!(!hits[0].preview.contains("secret-value"));
    assert!(request.detail().hits.is_empty());

    let blocked = runtime_with({
        let mut settings = settings_with_literal("secret-value");
        settings
            .actions
            .insert("CUSTOM".into(), PrivacyAction::Block);
        settings
    });
    assert!(begin_request(&blocked, "one")
        .scan_route_to_hits(br#"{"input":"secret-value"}"#)
        .unwrap()
        .is_none());
}

#[test]
fn route_scan_ignores_warn_only_and_blocked_values_and_invalid_bodies() {
    let runtime = runtime_with(settings_with_literal("secret-value"));
    let request = begin_request(&runtime, "one");
    assert!(!request.route_to_would_mask(b"[]").unwrap());
    assert!(!request.route_to_would_mask(b"not json").unwrap());

    let mut warn = settings_with_literal("secret-value");
    warn.actions.insert("CUSTOM".into(), PrivacyAction::Warn);
    let request = begin_request(&runtime_with(warn), "one");
    assert!(!request
        .route_to_would_mask(br#"{"input":"secret-value"}"#)
        .unwrap());

    let mut block = settings_with_literal("secret-value");
    block.actions.insert("CUSTOM".into(), PrivacyAction::Block);
    let request = begin_request(&runtime_with(block), "one");
    assert!(!request
        .route_to_would_mask(br#"{"input":"secret-value"}"#)
        .unwrap());
}

#[test]
fn route_scan_respects_the_allowlist() {
    let mut settings = settings_with_literal("secret-value");
    settings.rules.allowlist.push("secret-value".into());
    let request = begin_request(&runtime_with(settings), "one");
    assert!(!request
        .route_to_would_mask(br#"{"input":"before secret-value after"}"#)
        .unwrap());
}

#[test]
fn route_scan_detects_known_values_in_plain_and_signed_text() {
    let runtime = runtime_with(settings_with_literal("user@example.com"));
    let first = begin_request(&runtime, "one");
    first
        .prepare(br#"{"input":"user@example.com"}"#, "p")
        .unwrap();

    let second = begin_request(&runtime, "one");
    assert!(second
        .route_to_would_mask(br#"{"input":"user@example.com again"}"#)
        .unwrap());

    let signed = json!({"contents":[{"role":"model","parts":[{"text":"user@example.com","thoughtSignature":"opaque"}]}]});
    assert!(second
        .route_to_would_mask(&serde_json::to_vec(&signed).unwrap())
        .unwrap());
    let detail = second.detail();
    assert_eq!(detail.matched_values, 0);
    assert!(detail.hits.is_empty());
}

#[test]
fn route_scan_shares_the_model_cache_with_the_real_redaction() {
    let mut settings = base_settings();
    settings.model.enabled = true;
    let mut runtime = runtime_with(settings);
    let fake = Arc::new(FakeDetector::new());
    let detector: Arc<dyn ModelDetector> = fake.clone();
    runtime.model = Some(detector);
    let request = begin_request(&runtime, "one");
    let body = serde_json::to_vec(&json!({"input": "the private value"})).unwrap();

    assert!(request.route_to_would_mask(&body).unwrap());
    let calls_after_scan = fake.calls();
    assert!(calls_after_scan > 0, "the model must have been scanned");

    let prepared = request.prepare(&body, "p").unwrap();
    assert_eq!(
        fake.calls(),
        calls_after_scan,
        "the real redaction must reuse the scan cache"
    );
    assert_eq!(
        request.detail().model_used.as_deref(),
        Some(models::MODEL_NAME)
    );
    let prepared: Value = serde_json::from_slice(&prepared).unwrap();
    assert!(prepared["input"].as_str().unwrap().contains("__AITB_PRIV_"));
}
