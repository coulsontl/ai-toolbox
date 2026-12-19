use super::*;
use serde_json::json;

type ScanResult = Result<models::ModelScan, models::PrivacyModelError>;

struct FakeDetector {
    calls: Mutex<usize>,
    scan: Box<dyn Fn(&str) -> ScanResult + Send + Sync>,
}

impl FakeDetector {
    fn new(result: ScanResult) -> Self {
        Self::with_scan(move |_| result.clone())
    }

    fn after(delay: Duration, result: ScanResult) -> Self {
        Self::with_scan(move |_| {
            std::thread::sleep(delay);
            result.clone()
        })
    }

    fn with_scan(scan: impl Fn(&str) -> ScanResult + Send + Sync + 'static) -> Self {
        Self {
            calls: Mutex::new(0),
            scan: Box::new(scan),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

impl ModelDetector for FakeDetector {
    fn scan(
        &self,
        text: &str,
        _min_score: f32,
        _budget: Duration,
    ) -> Result<models::ModelScan, models::PrivacyModelError> {
        *self.calls.lock().unwrap() += 1;
        (self.scan)(text)
    }
}

/// Detector that only supports the batch protocol. Request preparation must
/// call `scan_batch` exactly once; the per-text `scan` path is a test failure.
struct BatchDetector {
    batches: Mutex<Vec<Vec<String>>>,
}

impl ModelDetector for BatchDetector {
    fn scan(
        &self,
        _text: &str,
        _min_score: f32,
        _budget: Duration,
    ) -> Result<models::ModelScan, models::PrivacyModelError> {
        panic!("request preparation must scan through the batch API");
    }

    fn scan_batch(
        &self,
        texts: &[&str],
        _min_score: f32,
        _budget: Duration,
    ) -> Result<Vec<models::ModelScan>, models::PrivacyModelError> {
        self.batches
            .lock()
            .unwrap()
            .push(texts.iter().map(|text| (*text).to_string()).collect());
        Ok(texts
            .iter()
            .map(|text| scan(vec![span("EMAIL", 0, text.len())]))
            .collect())
    }
}

fn span(kind: &'static str, start: usize, end: usize) -> models::ModelSpan {
    models::ModelSpan {
        start,
        end,
        kind: kind.to_string(),
        score: 0.9,
    }
}

fn scan(spans: Vec<models::ModelSpan>) -> models::ModelScan {
    models::ModelScan {
        spans,
        timed_out: false,
        truncated: false,
    }
}

fn model_settings() -> PrivacySettings {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.model.enabled = true;
    settings
}

fn runtime_with_model(
    settings: PrivacySettings,
    detector: Arc<dyn ModelDetector>,
) -> PrivacyRuntime {
    let mut runtime = PrivacyRuntime::new(None, None);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
    runtime.model = Some(detector);
    runtime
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

fn body_with_content(content: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"messages":[{"role":"user","content": content}]})).unwrap()
}

fn prepared_content(request: &PrivacyRequest, content: &str) -> (String, PrivacyDetail) {
    let redacted = request.prepare(&body_with_content(content), "p").unwrap();
    let value: Value = serde_json::from_slice(&redacted).unwrap();
    (
        value["messages"][0]["content"]
            .as_str()
            .unwrap()
            .to_string(),
        request.detail(),
    )
}

#[test]
fn model_settings_round_trip_and_legacy_json_defaults() {
    let mut settings = PrivacySettings::default();
    settings.model.enabled = true;
    settings.model.name = Some(models::MODEL_NAME.to_string());
    settings
        .model_scores
        .insert(models::MODEL_NAME.to_string(), 0.9);

    let value = serde_json::to_value(&settings).unwrap();
    assert_eq!(value["model"]["enabled"], true);
    assert_eq!(value["model"]["name"], models::MODEL_NAME);
    assert_eq!(value["model_scores"][models::MODEL_NAME], 0.9);
    let parsed: PrivacySettings = serde_json::from_value(value).unwrap();
    assert_eq!(parsed, settings);

    let legacy: PrivacySettings = serde_json::from_str(r#"{"enabled": true}"#).unwrap();
    assert!(!legacy.model.enabled);
    assert_eq!(legacy.model.name, None);
    assert!(legacy.model_scores.is_empty());
    assert_eq!(legacy.route_to, None);

    let update: PrivacySettingsUpdate = serde_json::from_str(
        r#"{"model": {"enabled": true}, "model_scores": {"astrlink-guard": 0.75}}"#,
    )
    .unwrap();
    let model = update.model.unwrap();
    assert!(model.enabled);
    assert_eq!(model.name, None);
    assert_eq!(
        update.model_scores.unwrap().get(models::MODEL_NAME),
        Some(&0.75)
    );
}

#[test]
fn compile_validates_model_name_and_score_bounds() {
    let base = |enabled: bool| {
        let mut settings = PrivacySettings {
            enabled: true,
            ..PrivacySettings::default()
        };
        settings.model.enabled = enabled;
        settings
    };
    let compile_error = |settings: &PrivacySettings| {
        CompiledPolicy::compile(settings)
            .err()
            .expect("settings must be rejected")
    };

    let mut unknown = base(true);
    unknown.model.name = Some("other-model".into());
    assert_eq!(compile_error(&unknown), "privacy_model_unknown");

    let mut unknown_score = base(false);
    unknown_score.model_scores.insert("other-model".into(), 0.8);
    assert_eq!(compile_error(&unknown_score), "privacy_model_unknown");

    let mut low = base(true);
    low.model_scores.insert(models::MODEL_NAME.into(), 0.49);
    assert_eq!(compile_error(&low), "privacy_model_score_invalid");

    let mut high = base(true);
    high.model_scores.insert(models::MODEL_NAME.into(), 1.01);
    assert_eq!(compile_error(&high), "privacy_model_score_invalid");

    let mut nan = base(true);
    nan.model_scores.insert(models::MODEL_NAME.into(), f64::NAN);
    assert_eq!(compile_error(&nan), "privacy_model_score_invalid");

    // Invalid values are rejected even while the model is disabled.
    let mut disabled_low = base(false);
    disabled_low
        .model_scores
        .insert(models::MODEL_NAME.into(), 0.2);
    assert_eq!(compile_error(&disabled_low), "privacy_model_score_invalid");

    let defaulted = CompiledPolicy::compile(&base(true)).unwrap();
    assert_eq!(
        defaulted.model.as_ref().expect("enabled model").min_score,
        models::DEFAULT_MIN_SCORE
    );
    assert!(CompiledPolicy::compile(&base(false))
        .unwrap()
        .model
        .is_none());

    let mut configured = base(true);
    configured
        .model_scores
        .insert(models::MODEL_NAME.into(), 0.7);
    assert_eq!(
        CompiledPolicy::compile(&configured)
            .unwrap()
            .model
            .as_ref()
            .expect("enabled model")
            .min_score,
        0.7
    );
}

#[test]
fn plugin_model_ids_compile_and_keep_their_selected_name() {
    let mut settings = model_settings();
    settings.model.name = Some("plugin:demo:v1".into());
    settings.model_scores.insert("plugin:demo:v1".into(), 0.75);
    // A score left behind by an uninstalled plugin stays savable; the catalog
    // and the request path decide availability.
    settings.model_scores.insert("plugin:gone:old".into(), 0.9);

    let policy = CompiledPolicy::compile(&settings).unwrap();
    let model = policy.model.as_ref().expect("enabled model");
    assert_eq!(model.name, "plugin:demo:v1");
    assert_eq!(model.min_score, 0.75);

    for name in ["plugin:", "plugin: bad", "other-model", "plugin:a\nb"] {
        let mut invalid = model_settings();
        invalid.model.name = Some(name.into());
        assert_eq!(
            CompiledPolicy::compile(&invalid).err().as_deref(),
            Some("privacy_model_unknown"),
            "{name}"
        );
    }

    let mut invalid_score = model_settings();
    invalid_score.model_scores.insert("not-a-model".into(), 0.8);
    assert_eq!(
        CompiledPolicy::compile(&invalid_score).err().as_deref(),
        Some("privacy_model_unknown")
    );
}

#[test]
fn plugin_model_settings_save_and_survive_unrelated_updates() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let scores = std::collections::BTreeMap::from([
        ("plugin:demo:v1".to_string(), 0.7),
        ("plugin:gone:old".to_string(), 0.9),
    ]);
    let (saved, policy) = update_settings(
        &db,
        PrivacySettingsUpdate {
            enabled: Some(true),
            rules: None,
            actions: None,
            words: None,
            words_any_case: None,
            words_whole: None,
            keep_key_shape: None,
            notify_masked: None,
            route_to: None,
            model: Some(PrivacyModelSettings {
                enabled: true,
                name: Some("plugin:demo:v1".into()),
            }),
            model_scores: Some(scores.clone()),
            plugin_rule_categories: None,
        },
    )
    .unwrap();
    assert_eq!(saved.model.name.as_deref(), Some("plugin:demo:v1"));
    assert_eq!(saved.model_scores, scores);
    let compiled = policy.model.as_ref().expect("enabled plugin model");
    assert_eq!(compiled.name, "plugin:demo:v1");
    assert_eq!(compiled.min_score, 0.7);

    // The plugin may be uninstalled later; unrelated updates still save and
    // keep the stale selection/score untouched.
    let (saved, policy) = update_settings(
        &db,
        PrivacySettingsUpdate {
            enabled: None,
            rules: None,
            actions: None,
            words: Some(vec!["ProjectX".to_string()]),
            words_any_case: None,
            words_whole: None,
            keep_key_shape: None,
            notify_masked: None,
            route_to: None,
            model: None,
            model_scores: None,
            plugin_rule_categories: None,
        },
    )
    .unwrap();
    assert_eq!(saved.model.name.as_deref(), Some("plugin:demo:v1"));
    assert_eq!(saved.model_scores, scores);
    assert!(policy.model.is_some());
    assert_eq!(load_settings(&db).unwrap(), saved);
}

#[test]
fn plugin_model_selection_without_a_manager_fails_closed() {
    let mut settings = model_settings();
    settings.model.name = Some("plugin:demo:v1".into());
    settings.rules.builtins.push("email".into());
    let fake = Arc::new(FakeDetector::new(Ok(scan(Vec::new()))));
    let runtime = runtime_with_model(settings, fake.clone());
    let request = request(&runtime, "plugin-unavailable");

    let error = request
        .prepare(&body_with_content("mail alice@example.com"), "p")
        .err()
        .expect("a missing plugin manager must block the request");
    assert_eq!(error, "privacy_model_failed: unavailable");
    assert!(!error.contains("alice@example.com"), "{error}");
    let detail = request.detail();
    assert_eq!(detail.model_used, None);
    assert_eq!(detail.model_failed.as_deref(), Some("unavailable"));
    // A plugin-selected model is never scanned through the built-in detector.
    assert_eq!(fake.calls(), 0);
}

#[test]
fn plugin_model_spans_use_the_selected_name_in_rule_ids() {
    let mut settings = model_settings();
    settings.model.name = Some("plugin:demo:v1".into());
    let runtime = runtime_with_model(settings, Arc::new(FakeDetector::new(Ok(scan(Vec::new())))));
    let request = request(&runtime, "plugin-rule-id");

    let selected = request
        .select_matches(
            "hello",
            false,
            &GlobalMappings::default(),
            &[RequestSpan {
                start: 0,
                end: 5,
                kind: "EMAIL".to_string(),
                score: 0.9,
                rule_id: "model:plugin:demo:v1".to_string(),
            }],
        )
        .unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].rule_id, "model:plugin:demo:v1");
    assert_eq!(selected[0].by, "model");
}

#[test]
fn preview_with_a_plugin_model_stays_rule_only() {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.rules.builtins.push("email".into());
    settings.model.enabled = true;
    settings.model.name = Some("plugin:demo:v1".into());

    let preview = preview_settings(settings, "mail alice@example.com".into()).unwrap();
    assert!(preview.redacted.contains(TOKEN_PREFIX));
    assert!(!preview.redacted.contains("alice@example.com"));
    assert_eq!(preview.detail.model_failed, None);
}

#[test]
fn route_to_round_trips_and_updates_distinguish_null_from_missing() {
    let missing: PrivacySettingsUpdate = serde_json::from_str("{}").unwrap();
    assert_eq!(missing.route_to, None);
    let cleared: PrivacySettingsUpdate = serde_json::from_str(r#"{"route_to": null}"#).unwrap();
    assert_eq!(cleared.route_to, Some(None));
    let selected: PrivacySettingsUpdate =
        serde_json::from_str(r#"{"route_to": "plugin:demo:v1"}"#).unwrap();
    assert_eq!(selected.route_to, Some(Some("plugin:demo:v1".into())));

    let mut settings = PrivacySettings::default();
    settings.route_to = Some("plugin:demo:v1".into());
    let value = serde_json::to_value(&settings).unwrap();
    assert_eq!(value["route_to"], "plugin:demo:v1");

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let (saved, _) = update_settings(
        &db,
        PrivacySettingsUpdate {
            enabled: None,
            rules: None,
            actions: None,
            words: None,
            words_any_case: None,
            words_whole: None,
            keep_key_shape: None,
            notify_masked: None,
            route_to: Some(Some("plugin:demo:v1".into())),
            model: None,
            model_scores: None,
            plugin_rule_categories: None,
        },
    )
    .unwrap();
    assert_eq!(saved.route_to.as_deref(), Some("plugin:demo:v1"));
    assert_eq!(
        load_settings(&db).unwrap().route_to.as_deref(),
        Some("plugin:demo:v1")
    );

    let (cleared, _) = update_settings(
        &db,
        PrivacySettingsUpdate {
            enabled: None,
            rules: None,
            actions: None,
            words: None,
            words_any_case: None,
            words_whole: None,
            keep_key_shape: None,
            notify_masked: None,
            route_to: Some(None),
            model: None,
            model_scores: None,
            plugin_rule_categories: None,
        },
    )
    .unwrap();
    assert_eq!(cleared.route_to, None);
    assert_eq!(load_settings(&db).unwrap().route_to, None);
}

#[test]
fn model_spans_mask_text_and_record_model_metadata() {
    let content = "我的邮箱 alice@example.com";
    let start = content.find("alice@example.com").unwrap();
    let fake = Arc::new(FakeDetector::new(Ok(scan(vec![span(
        "EMAIL",
        start,
        start + "alice@example.com".len(),
    )]))));
    let runtime = runtime_with_model(model_settings(), fake.clone());
    let request = request(&runtime, "model-mask");

    let (redacted, detail) = prepared_content(&request, content);
    assert!(redacted.contains(TOKEN_PREFIX));
    assert!(!redacted.contains("alice@example.com"));
    assert_eq!(detail.model_used.as_deref(), Some(models::MODEL_NAME));
    assert_eq!(detail.model_failed, None);
    assert_eq!(detail.matched_values, 1);
    let hit = detail
        .hits
        .iter()
        .find(|hit| hit.by == "model")
        .expect("model hit");
    assert_eq!(hit.kind, "EMAIL");
    assert_eq!(hit.rule_id, format!("model:{}", models::MODEL_NAME));
    assert_eq!(hit.action, "mask");
    assert_eq!(fake.calls(), 1);
}

#[test]
fn rules_win_over_overlapping_model_spans() {
    let content = "password=MySecret99";
    let start = content.find("MySecret99").unwrap();
    let fake = Arc::new(FakeDetector::new(Ok(scan(vec![span(
        "PASSWORD",
        start,
        content.len(),
    )]))));
    let runtime = runtime_with_model(model_settings(), fake);
    let request = request(&runtime, "rule-first");

    let (redacted, detail) = prepared_content(&request, content);
    assert_eq!(redacted.matches(TOKEN_PREFIX).count(), 1);
    assert!(!redacted.contains("MySecret99"));
    assert_eq!(detail.hits.len(), 1);
    assert_eq!(detail.hits[0].by, "rule");
    assert_eq!(detail.hits[0].kind, "PASSWORD");
    assert_eq!(detail.hits[0].rule_id, "passwords");
}

#[test]
fn model_kinds_use_the_shared_actions_table() {
    let content = "contact alice@example.com";
    let start = content.find("alice@example.com").unwrap();
    let end = start + "alice@example.com".len();

    let mut warned = model_settings();
    warned.actions.insert("EMAIL".into(), PrivacyAction::Warn);
    let fake = Arc::new(FakeDetector::new(Ok(scan(vec![span("EMAIL", start, end)]))));
    let runtime = runtime_with_model(warned, fake);
    let request = request(&runtime, "model-warn");
    let (redacted, detail) = prepared_content(&request, content);
    assert_eq!(redacted, content);
    assert_eq!(detail.matched_values, 0);
    assert_eq!(detail.warned_values, 1);
    assert_eq!(detail.hits[0].by, "model");
    assert_eq!(detail.hits[0].action, "warn");

    let mut blocked = model_settings();
    blocked.actions.insert("EMAIL".into(), PrivacyAction::Block);
    let fake = Arc::new(FakeDetector::new(Ok(scan(vec![span("EMAIL", start, end)]))));
    let runtime = runtime_with_model(blocked, fake);
    let body = body_with_content(content);
    let error = runtime
        .begin("codex", &[], &body, None)
        .err()
        .expect("a model block kind must reject the request");
    assert!(error.contains("privacy_request_blocked"), "{error}");
    assert!(!error.contains("alice@example.com"), "{error}");
}

#[test]
fn allowlist_and_existing_placeholders_are_not_overridden_by_model_spans() {
    let allowed = "邮箱 alice@example.com";
    let start = allowed.find("alice@example.com").unwrap();
    let mut settings = model_settings();
    settings
        .rules
        .allowlist
        .push("alice@example.com".to_string());
    let fake = Arc::new(FakeDetector::new(Ok(scan(vec![span(
        "EMAIL",
        start,
        start + "alice@example.com".len(),
    )]))));
    let runtime = runtime_with_model(settings, fake);
    let allowlisted_request = request(&runtime, "allowlisted-model");
    let (redacted, detail) = prepared_content(&allowlisted_request, allowed);
    assert_eq!(redacted, allowed);
    assert!(detail.hits.is_empty());

    let placeholder = "__AITB_PRIV_0123456789abcdef__";
    let with_placeholder = format!("token {placeholder} end");
    let start = with_placeholder.find(placeholder).unwrap();
    let fake = Arc::new(FakeDetector::new(Ok(scan(vec![span(
        "EMAIL",
        start,
        start + placeholder.len(),
    )]))));
    let runtime = runtime_with_model(model_settings(), fake);
    let placeholder_request = request(&runtime, "placeholder-model");
    let (redacted, detail) = prepared_content(&placeholder_request, &with_placeholder);
    assert_eq!(redacted, with_placeholder);
    assert!(detail.hits.is_empty());
}

#[test]
fn model_failures_block_the_request_before_sending() {
    for (error, expected) in [
        (models::PrivacyModelError::NotDownloaded, "unavailable"),
        (models::PrivacyModelError::Load("boom".into()), "load"),
        (
            models::PrivacyModelError::Inference("boom".into()),
            "inference",
        ),
        (
            models::PrivacyModelError::RuntimeUnavailable("no runtime".into()),
            "unavailable",
        ),
    ] {
        let mut settings = model_settings();
        settings.rules.builtins.push("email".into());
        let fake = Arc::new(FakeDetector::new(Err(error)));
        let runtime = runtime_with_model(settings, fake.clone());
        let request = request(&runtime, "strict-model");
        let error = request
            .prepare(&body_with_content("mail alice@example.com"), "p")
            .err()
            .expect("model failure must block the request");
        assert_eq!(error, format!("privacy_model_failed: {expected}"));
        assert!(!error.contains("alice@example.com"), "{error}");
        let detail = request.detail();
        assert_eq!(detail.model_used, None);
        assert_eq!(detail.model_failed.as_deref(), Some(expected));
        assert_eq!(fake.calls(), 1);
    }
}

#[test]
fn disabled_model_settings_never_call_the_detector() {
    let mut settings = model_settings();
    settings.model.enabled = false;
    settings.rules.builtins.push("email".into());
    let fake = Arc::new(FakeDetector::new(Ok(scan(Vec::new()))));
    let runtime = runtime_with_model(settings, fake.clone());
    let request = request(&runtime, "model-disabled");

    let (redacted, detail) = prepared_content(&request, "mail alice@example.com");
    assert!(redacted.contains(TOKEN_PREFIX));
    assert_eq!(detail.model_used, None);
    assert_eq!(detail.model_failed, None);
    assert_eq!(fake.calls(), 0);
}

#[test]
fn logs_and_credential_fields_never_scan_with_the_model() {
    let content = "contact alice@example.com";
    let start = content.find("alice@example.com").unwrap();
    let fake = Arc::new(FakeDetector::new(Ok(scan(vec![span(
        "EMAIL",
        start,
        content.len(),
    )]))));
    let runtime = runtime_with_model(model_settings(), fake.clone());
    let request = request(&runtime, "log-credential");
    request.prepare(&body_with_content(content), "p").unwrap();
    assert_eq!(fake.calls(), 1);

    let log = request.log_text(content);
    assert!(log.contains(TOKEN_PREFIX));
    assert!(!log.contains("alice@example.com"));
    assert_eq!(fake.calls(), 1);

    let credential = request.redact_text("password=MySecret99", true).unwrap();
    assert!(credential.starts_with(TOKEN_PREFIX));
    assert_eq!(fake.calls(), 1);
}

#[test]
fn identical_texts_are_scanned_once_per_request() {
    let content = "我的电话 13812345678";
    let start = content.find("13812345678").unwrap();
    let fake = Arc::new(FakeDetector::new(Ok(scan(vec![span(
        "PHONE",
        start,
        content.len(),
    )]))));
    let mut settings = model_settings();
    settings
        .actions
        .insert("EMAIL".into(), PrivacyAction::Block);
    let runtime = runtime_with_model(settings, fake.clone());
    let body = serde_json::to_vec(&json!({"messages":[
        {"role":"user","content": content},
        {"role":"user","content": content},
    ]}))
    .unwrap();
    let request = runtime
        .begin(
            "codex",
            &[("session_id".into(), "cache".into())],
            &body,
            None,
        )
        .unwrap()
        .unwrap();
    let redacted = request.prepare(&body, "p").unwrap();
    assert_eq!(fake.calls(), 1);
    let value: Value = serde_json::from_slice(&redacted).unwrap();
    assert!(value["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains(TOKEN_PREFIX));
    assert!(value["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains(TOKEN_PREFIX));
}

#[test]
fn one_batch_prefetches_every_business_text() {
    let first = "first alice@example.com";
    let second = "second bob@example.com";
    let body = serde_json::to_vec(&json!({"messages":[
        {"role":"user","content": first},
        {"role":"user","content": second},
    ]}))
    .unwrap();
    let detector = Arc::new(BatchDetector {
        batches: Mutex::new(Vec::new()),
    });
    let runtime = runtime_with_model(model_settings(), detector.clone());
    let request = runtime
        .begin(
            "codex",
            &[("session_id".into(), "batch".into())],
            &body,
            None,
        )
        .unwrap()
        .unwrap();

    let redacted = request.prepare(&body, "p").unwrap();
    let value: Value = serde_json::from_slice(&redacted).unwrap();
    for index in 0..2 {
        assert!(value["messages"][index]["content"]
            .as_str()
            .unwrap()
            .contains(TOKEN_PREFIX));
    }
    let batches = detector.batches.lock().unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(*batches[0], vec![first.to_string(), second.to_string()]);
}

#[test]
fn model_budget_disables_further_scans() {
    let result = Ok(scan(vec![span("EMAIL", 0, 5)]));
    let fake = Arc::new(FakeDetector::after(Duration::from_millis(20), result));
    let cache = Mutex::new(ModelRequestCache::new(Duration::from_millis(10)));

    let dispatcher = PrivacyModelDispatcher::Builtin {
        detector: Arc::clone(&fake) as Arc<dyn ModelDetector>,
        name: models::MODEL_NAME.to_string(),
        min_score: 0.8,
    };
    let source = ScanSource::Model(dispatcher);
    let first = scan_text_with_cache(&cache, &source, "first");
    assert_eq!(first.len(), 1);
    let second = scan_text_with_cache(&cache, &source, "second");
    assert!(second.is_empty());
    assert_eq!(fake.calls(), 1);
    assert_eq!(
        cache.lock().unwrap().summary().1.as_deref(),
        Some("timeout")
    );
}

#[test]
fn truncated_model_scan_keeps_its_spans_and_does_not_block() {
    let content = "contact alice@example.com";
    let start = content.find("alice@example.com").unwrap();
    let fake = Arc::new(FakeDetector::new(Ok(models::ModelScan {
        spans: vec![span("EMAIL", start, content.len())],
        timed_out: false,
        truncated: true,
    })));
    let runtime = runtime_with_model(model_settings(), fake);
    let request = request(&runtime, "truncated-model");

    // Truncation is a partial (busy) outcome: the spans collected from the
    // prefix stay usable, the rules cover the rest, and the request proceeds.
    let (redacted, detail) = prepared_content(&request, content);
    assert!(!redacted.contains("alice@example.com"), "{redacted}");
    assert!(redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert_eq!(detail.model_used.as_deref(), Some(models::MODEL_NAME));
    assert_eq!(detail.model_failed.as_deref(), Some("truncated"));
}

/// A batch that only reports truncation stays enabled, so texts outside the
/// prefetched batch are scanned one by one later. A broken result there must
/// still fail the request closed even though `truncated` was recorded first.
struct TruncatedThenBrokenDetector;

impl ModelDetector for TruncatedThenBrokenDetector {
    fn scan(
        &self,
        _text: &str,
        _min_score: f32,
        _budget: Duration,
    ) -> Result<models::ModelScan, models::PrivacyModelError> {
        Err(models::PrivacyModelError::Inference("boom".into()))
    }

    fn scan_batch(
        &self,
        texts: &[&str],
        _min_score: f32,
        _budget: Duration,
    ) -> Result<Vec<models::ModelScan>, models::PrivacyModelError> {
        Ok(texts
            .iter()
            .map(|_| models::ModelScan {
                spans: Vec::new(),
                timed_out: false,
                truncated: true,
            })
            .collect())
    }
}

#[test]
fn broken_model_scan_after_truncation_fails_closed_with_the_real_code() {
    let detector: Arc<dyn ModelDetector> = Arc::new(TruncatedThenBrokenDetector);
    let runtime = runtime_with_model(model_settings(), detector);
    let request = request(&runtime, "truncated-then-broken");
    // One text more than the prefetch batch cap forces a per-text scan after
    // the batch has recorded `truncated`.
    let messages: Vec<Value> = (0..=MAX_MODEL_CACHE_TEXTS)
        .map(|index| {
            json!({
                "role": "user",
                "content": format!("message {index} alice@example.com"),
            })
        })
        .collect();
    let body = serde_json::to_vec(&json!({ "messages": messages })).unwrap();

    let error = request
        .prepare(&body, "p")
        .expect_err("a broken scan must fail closed even after truncation");
    assert_eq!(error, "privacy_model_failed: inference");
    assert_eq!(request.detail().model_failed.as_deref(), Some("inference"));
}

#[test]
fn model_timeout_keeps_rule_matches_and_does_not_block() {
    let mut settings = model_settings();
    settings.rules.builtins.push("email".into());
    let fake = Arc::new(FakeDetector::new(Err(models::PrivacyModelError::Timeout)));
    let runtime = runtime_with_model(settings, fake.clone());
    let request = request(&runtime, "timeout-model");

    let (redacted, detail) = prepared_content(&request, "mail alice@example.com");
    assert!(!redacted.contains("alice@example.com"), "{redacted}");
    assert!(redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert_eq!(detail.model_failed.as_deref(), Some("timeout"));
    // One batch attempt runs out of budget; the rule pass needs no rescan.
    assert_eq!(fake.calls(), 1);
}

#[test]
fn missing_detector_with_an_enabled_model_fails_closed() {
    let runtime = PrivacyRuntime::new(None, None);
    runtime.publish(CompiledPolicy::compile(&model_settings()).unwrap());
    let request = request(&runtime, "missing-detector");

    let error = request
        .prepare(&body_with_content("hello alice@example.com"), "p")
        .err()
        .expect("an enabled model without a detector must block the request");
    assert_eq!(error, "privacy_model_failed: unavailable");
    assert_eq!(
        request.detail().model_failed.as_deref(),
        Some("unavailable")
    );
}

#[test]
fn begin_with_block_actions_fails_closed_on_a_model_error() {
    let mut settings = model_settings();
    settings
        .actions
        .insert("EMAIL".into(), PrivacyAction::Block);
    let fake = Arc::new(FakeDetector::new(Err(models::PrivacyModelError::Load(
        "boom".into(),
    ))));
    let runtime = runtime_with_model(settings, fake);

    let error = runtime
        .begin(
            "codex",
            &[],
            &body_with_content("mail alice@example.com"),
            None,
        )
        .err()
        .expect("begin pre-scans block actions, so the model failure must win");
    assert_eq!(error, "privacy_model_failed: load");
    assert!(!error.contains("alice@example.com"), "{error}");
}

#[test]
fn begin_without_block_actions_defers_the_model_failure_to_prepare() {
    let mut settings = model_settings();
    settings.rules.builtins.push("email".into());
    let fake = Arc::new(FakeDetector::new(Err(
        models::PrivacyModelError::Inference("boom".into()),
    )));
    let runtime = runtime_with_model(settings, fake);
    let body = body_with_content("mail alice@example.com");

    let request = runtime
        .begin("codex", &[], &body, None)
        .unwrap()
        .expect("no block action means begin does not need the model");
    let error = request
        .prepare(&body, "p")
        .err()
        .expect("prepare must scan and block the request");
    assert_eq!(error, "privacy_model_failed: inference");
    assert_eq!(request.detail().model_failed.as_deref(), Some("inference"));
}

#[test]
fn disabled_privacy_never_builds_a_request_or_calls_the_model() {
    let mut settings = model_settings();
    settings.enabled = false;
    let fake = Arc::new(FakeDetector::new(Err(models::PrivacyModelError::Load(
        "boom".into(),
    ))));
    let runtime = runtime_with_model(settings, fake.clone());
    let body = body_with_content("mail alice@example.com");

    assert!(runtime.begin("codex", &[], &body, None).unwrap().is_none());
    assert_eq!(fake.calls(), 0);
}

#[test]
fn preview_and_log_copies_never_scan_a_failing_model() {
    let mut settings = model_settings();
    settings.rules.builtins.push("email".into());
    let fake = Arc::new(FakeDetector::new(Err(models::PrivacyModelError::Load(
        "boom".into(),
    ))));
    let runtime = runtime_with_model(settings, fake.clone());
    let request = request(&runtime, "preview-log-strict");

    let preview = request
        .preview_redact_text("mail alice@example.com", false)
        .unwrap();
    assert!(preview.contains(TOKEN_PREFIX));
    assert!(!preview.contains("alice@example.com"));
    let log = request.log_text("mail alice@example.com");
    assert!(log.contains(TOKEN_PREFIX));
    assert!(!log.contains("alice@example.com"));
    assert_eq!(fake.calls(), 0);
    assert_eq!(request.detail().model_failed, None);
}

#[test]
fn route_to_prescan_failure_never_routes_away_from_strict_redaction() {
    let mut settings = model_settings();
    settings.route_to = Some("plugin:demo:v1".into());
    settings.rules.builtins.push("email".into());
    let fake = Arc::new(FakeDetector::new(Err(
        models::PrivacyModelError::Inference("boom".into()),
    )));
    let runtime = runtime_with_model(settings, fake);
    let request = request(&runtime, "route-to-strict");
    let body = body_with_content("mail alice@example.com");

    // The pre-scan folds the model error into "would not mask", so no route
    // is chosen; prepare must still reject the original request.
    assert!(!request.route_to_would_mask(&body).unwrap());
    let error = request.prepare(&body, "p").unwrap_err();
    assert_eq!(error, "privacy_model_failed: inference");
}

#[test]
#[ignore = "needs the 37 MB AstrLink Guard model and an ONNX Runtime download"]
fn real_model_supplements_the_request_rule_pass() {
    let app_data = std::env::temp_dir().join("aitb-astrlink-guard-e2e-app");
    let paths = ProxyGatewayPaths::new(&app_data);
    let store_root = paths.privacy_models_dir();
    let model_dir = store_root.join(models::MODEL_NAME);
    std::fs::create_dir_all(&model_dir).unwrap();
    // Reuse the stage-1 inference cache when present so the test does not
    // download 37 MB on every run; a fresh machine downloads normally.
    let staged = std::env::temp_dir().join("aitb-astrlink-guard-test");
    for name in ["model_int8.onnx", "model_int8.onnx_data", "tokenizer.json"] {
        let source = staged.join(name);
        let destination = model_dir.join(name);
        if source.is_file() && !destination.is_file() {
            std::fs::copy(source, destination).unwrap();
        }
    }
    let downloader = models::PrivacyModelStore::new(&store_root);
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(downloader.download())
        .unwrap();
    drop(downloader);

    let runtime = PrivacyRuntime::new(None, Some(&paths));
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.model.enabled = true;
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());

    let content = "请联系张伟，电话 13812345678，邮箱 zhangwei@example.com。";
    let body = body_with_content(content);
    let request = runtime.begin("codex", &[], &body, None).unwrap().unwrap();
    let (redacted, detail) = prepared_content(&request, content);
    assert!(!redacted.contains("13812345678"), "{redacted}");
    assert!(!redacted.contains("zhangwei@example.com"), "{redacted}");
    assert_eq!(detail.model_used.as_deref(), Some(models::MODEL_NAME));
    assert!(detail.hits.iter().any(|hit| hit.by == "model"));
    println!("{detail:?}");
}

#[test]
fn preview_runs_rules_only_without_a_detector() {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.rules.builtins.push("email".into());
    settings.model.enabled = true;

    let preview = preview_settings(settings, "mail alice@example.com".into()).unwrap();
    assert!(preview.redacted.contains(TOKEN_PREFIX));
    assert!(!preview.redacted.contains("alice@example.com"));
    assert_eq!(preview.detail.model_used, None);
    assert_eq!(preview.detail.model_failed, None);
    assert!(preview.detail.hits.iter().any(|hit| hit.by == "rule"));
}


#[test]
fn plugin_rule_categories_default_for_legacy_settings_and_round_trip() {
    let legacy: PrivacySettings =
        serde_json::from_value(json!({"enabled": true})).unwrap();
    assert!(legacy.plugin_rule_categories.is_empty());
    let policy = CompiledPolicy::compile(&legacy).unwrap();
    assert!(policy.rule_category_enabled("plugin:pkg:cat", true));
    assert!(!policy.rule_category_enabled("plugin:pkg:cat", false));

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let update: PrivacySettingsUpdate = serde_json::from_value(json!({
        "plugin_rule_categories": {
            " plugin:pkg:cat ": false,
            "plugin:pkg:other": true
        }
    }))
    .unwrap();
    let (saved, policy) = update_settings(&db, update).unwrap();
    assert_eq!(
        saved.plugin_rule_categories.get("plugin:pkg:cat"),
        Some(&false)
    );
    assert_eq!(
        saved.plugin_rule_categories.get("plugin:pkg:other"),
        Some(&true)
    );
    assert!(!policy.rule_category_enabled("plugin:pkg:cat", true));
    assert!(policy.rule_category_enabled("plugin:pkg:other", false));
    assert_eq!(load_settings(&db).unwrap(), saved);
    let value = serde_json::to_value(&saved).unwrap();
    assert_eq!(value["plugin_rule_categories"]["plugin:pkg:cat"], false);
    assert_eq!(value["plugin_rule_categories"]["plugin:pkg:other"], true);

    // A partial update that omits the map keeps the saved switches.
    let keep_update: PrivacySettingsUpdate =
        serde_json::from_value(json!({"enabled": true})).unwrap();
    let (kept, _) = update_settings(&db, keep_update).unwrap();
    assert_eq!(kept.plugin_rule_categories, saved.plugin_rule_categories);
}

#[test]
fn invalid_plugin_rule_category_keys_are_rejected_and_never_saved() {
    let long_key = format!("plugin:{}", "a".repeat(600));
    for invalid in ["", "plugin:", "not-prefixed", "plugin:a b", "plugin:a\nb", long_key.as_str()] {
        let mut settings = PrivacySettings {
            enabled: true,
            ..PrivacySettings::default()
        };
        settings
            .plugin_rule_categories
            .insert(invalid.to_string(), true);
        assert_eq!(
            CompiledPolicy::compile(&settings).err().as_deref(),
            Some("privacy_rule_category_invalid"),
            "{invalid:?}"
        );
    }

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let update: PrivacySettingsUpdate = serde_json::from_value(json!({
        "enabled": true,
        "plugin_rule_categories": {"not-prefixed": false}
    }))
    .unwrap();
    assert!(update_settings(&db, update).is_err());
    assert!(load_settings(&db).unwrap().plugin_rule_categories.is_empty());
}
