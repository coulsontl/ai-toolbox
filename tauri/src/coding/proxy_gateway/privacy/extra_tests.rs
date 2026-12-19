use super::*;
use serde_json::json;

fn runtime() -> PrivacyRuntime {
    let runtime = PrivacyRuntime::new(None, None);
    let mut settings = PrivacySettings::default();
    settings.enabled = true;
    settings.rules.builtins.push("email".into());
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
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

fn enabled_runtime() -> PrivacyRuntime {
    let runtime = PrivacyRuntime::new(None, None);
    let settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
    runtime
}

fn runtime_with(settings: PrivacySettings) -> PrivacyRuntime {
    let runtime = PrivacyRuntime::new(None, None);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
    runtime
}

fn email_settings() -> PrivacySettings {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.rules.builtins.push("email".into());
    settings
}

#[test]
fn actions_default_to_mask_while_warn_records_without_replacing() {
    let settings = email_settings();
    let runtime = runtime_with(settings.clone());
    let mask_request = request(&runtime, "default-mask");
    let redacted = mask_request.redact_text("user@example.com", false).unwrap();
    assert!(redacted.starts_with(TOKEN_PREFIX));
    assert_eq!(mask_request.detail().matched_values, 1);
    assert_eq!(mask_request.detail().hits[0].action, "mask");

    let mut warned = settings;
    warned.actions.insert("EMAIL".into(), PrivacyAction::Warn);
    let runtime = runtime_with(warned);
    let warn_request = request(&runtime, "warn-action");
    let text = "contact user@example.com now";
    let redacted = warn_request.redact_text(text, false).unwrap();
    assert_eq!(redacted, text, "warn must leave the value for upstream");
    let detail = warn_request.detail();
    assert_eq!(detail.matched_values, 0);
    assert_eq!(detail.warned_values, 1);
    assert_eq!(detail.rules.get("email"), Some(&1));
    assert_eq!(detail.hits.len(), 1);
    let hit = &detail.hits[0];
    assert_eq!(hit.action, "warn");
    assert_eq!(hit.placeholder, "");
    assert_eq!(hit.kind, "EMAIL");
    assert_eq!(hit.rule_id, "email");
    assert_eq!(hit.by, "rule");
    assert_eq!(hit.preview, "u…");
    assert_eq!(hit.original_len, "user@example.com".chars().count());
}

#[test]
fn block_rejects_the_request_without_leaking_the_value() {
    let mut settings = email_settings();
    settings
        .actions
        .insert("EMAIL".into(), PrivacyAction::Block);
    let runtime = runtime_with(settings);
    let error = runtime
        .begin("codex", &[], br#"{"input":"user@example.com"}"#, None)
        .err()
        .unwrap();
    assert!(error.starts_with("privacy_request_blocked"), "{error}");
    assert!(error.contains("kind=EMAIL"), "{error}");
    assert!(error.contains("rule=email"), "{error}");
    assert!(!error.contains("user@example.com"), "{error}");

    // A request without a blocked hit still starts normally.
    let request = runtime
        .begin("codex", &[], br#"{"input":"hello"}"#, None)
        .unwrap()
        .unwrap();
    // If a later rewrite introduces a blocked value, redaction fails closed
    // instead of sending it.
    let error = request
        .prepare(br#"{"input":"user@example.com"}"#, "p")
        .unwrap_err();
    assert!(error.starts_with("privacy_request_blocked"), "{error}");
    assert!(!error.contains("user@example.com"), "{error}");
}

#[test]
fn mask_and_warn_actions_coexist_in_one_request() {
    let mut settings = email_settings();
    settings.rules.builtins.push("ip".into());
    settings.actions.insert("EMAIL".into(), PrivacyAction::Warn);
    settings.actions.insert("IP".into(), PrivacyAction::Mask);
    let runtime = runtime_with(settings);
    let request = request(&runtime, "mixed-actions");
    let text = "user@example.com 192.168.1.20";
    let redacted = request.redact_text(text, false).unwrap();
    assert!(redacted.contains("user@example.com"), "{redacted}");
    assert!(!redacted.contains("192.168.1.20"), "{redacted}");
    let detail = request.detail();
    assert_eq!(detail.matched_values, 1);
    assert_eq!(detail.warned_values, 1);
    assert_eq!(detail.rules.get("email"), Some(&1));
    assert_eq!(detail.rules.get("ip"), Some(&1));
    assert_eq!(detail.hits.len(), 2);
    assert_eq!(detail.hits[0].kind, "EMAIL");
    assert_eq!(detail.hits[0].action, "warn");
    assert_eq!(detail.hits[1].kind, "IP");
    assert_eq!(detail.hits[1].action, "mask");
    assert!(detail.hits[1].placeholder.starts_with(TOKEN_PREFIX));
}

#[test]
fn words_honor_case_and_whole_word_options() {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.rules.builtins.clear();
    settings.words.push("ProjectX".into());

    let runtime = runtime_with(settings.clone());
    let case_request = request(&runtime, "words-case");
    let redacted = case_request
        .redact_text("projectx ProjectX ProjectXYZ", false)
        .unwrap();
    assert!(redacted.starts_with("projectx "), "{redacted}");
    assert_eq!(
        redacted.matches(TOKEN_PREFIX).count(),
        2,
        "case-sensitive literal matches both ProjectX occurrences: {redacted}"
    );
    let hit = &case_request.detail().hits[0];
    assert_eq!(hit.kind, "TERM");
    assert_eq!(hit.rule_id, "words");
    assert_eq!(hit.by, "word");

    let mut any_case = settings.clone();
    any_case.words_any_case = true;
    let runtime = runtime_with(any_case);
    let any_case_request = request(&runtime, "words-any-case");
    let redacted = any_case_request
        .redact_text("projectx ProjectX ProjectXYZ", false)
        .unwrap();
    assert_eq!(redacted.matches(TOKEN_PREFIX).count(), 3, "{redacted}");

    let mut whole = settings;
    whole.words_whole = true;
    let runtime = runtime_with(whole.clone());
    let whole_request = request(&runtime, "words-whole");
    let redacted = whole_request
        .redact_text("projectx ProjectX ProjectXYZ", false)
        .unwrap();
    assert_eq!(redacted.matches(TOKEN_PREFIX).count(), 1, "{redacted}");
    assert!(redacted.contains("ProjectXYZ"), "{redacted}");

    // Unicode word characters on either side also fail the whole-word check.
    // A fresh runtime keeps the earlier turn's known value out of this check.
    let runtime = runtime_with(whole);
    let cjk_request = request(&runtime, "words-whole-cjk");
    let redacted = cjk_request
        .redact_text("前缀ProjectX后缀 ProjectX", false)
        .unwrap();
    assert_eq!(redacted.matches(TOKEN_PREFIX).count(), 1, "{redacted}");
}

fn prefix_rule(value_kind: &str) -> PrivacyCustomRule {
    PrivacyCustomRule {
        id: "prefix-key".into(),
        name: "Prefix key".into(),
        enabled: true,
        kind: PrivacyRuleKind::Prefix,
        pattern: "sk-abc".into(),
        priority: 200,
        value_kind: value_kind.into(),
    }
}

#[test]
fn prefix_rules_mask_the_whole_key_anywhere_and_normalize_value_kind() {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.rules.builtins.clear();
    settings.rules.custom.push(prefix_rule(" my kind.v2-x "));
    // The sanitized kind is the action key.
    settings
        .actions
        .insert("MY_KIND_V2_X".into(), PrivacyAction::Warn);
    let runtime = runtime_with(settings);
    let warned_request = request(&runtime, "prefix-rule");
    // The rule is not anchored: the prefix plus at least eight key characters
    // matches at the start and in the middle of the text, while three
    // trailing characters are not enough.
    let text = "sk-abc12345678 and prefix sk-abc87654321 then sk-abc123";
    let redacted = warned_request.redact_text(text, false).unwrap();
    assert_eq!(
        redacted, text,
        "the warn action must leave the values alone"
    );
    let detail = warned_request.detail();
    assert_eq!(detail.warned_values, 2);
    let hits = detail
        .hits
        .iter()
        .map(|hit| {
            (
                hit.kind.as_str(),
                hit.rule_id.as_str(),
                hit.by.as_str(),
                hit.action.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        hits,
        vec![
            ("MY_KIND_V2_X", "prefix-key", "rule", "warn"),
            ("MY_KIND_V2_X", "prefix-key", "rule", "warn"),
        ]
    );

    // Without the warn action both whole tokens are replaced, and the
    // three-character tail stays untouched.
    let mut masked = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    masked.rules.builtins.clear();
    masked.rules.custom.push(prefix_rule(""));
    let runtime = runtime_with(masked);
    let masked_request = request(&runtime, "prefix-mask");
    let redacted = masked_request.redact_text(text, false).unwrap();
    assert!(redacted.starts_with(TOKEN_PREFIX), "{redacted}");
    assert!(redacted.ends_with("sk-abc123"), "{redacted}");
    assert_eq!(
        redacted.matches(TOKEN_PREFIX).count(),
        2,
        "both the leading and the mid-text key are masked: {redacted}"
    );
    assert!(!redacted.contains("sk-abc12345678"), "{redacted}");
    assert!(!redacted.contains("sk-abc87654321"), "{redacted}");
    let detail = masked_request.detail();
    assert_eq!(detail.matched_values, 2);
    assert!(detail.hits.iter().all(|hit| hit.kind == "CUSTOM"));

    // Magpie's 3–64 character bound is enforced with an explicit error.
    for pattern in ["a".to_string(), "ab".to_string(), "x".repeat(65)] {
        let mut invalid = PrivacySettings {
            enabled: true,
            ..PrivacySettings::default()
        };
        invalid.rules.builtins.clear();
        let mut rule = prefix_rule("");
        rule.pattern = pattern.clone();
        invalid.rules.custom.push(rule);
        let error = CompiledPolicy::compile(&invalid).err().unwrap();
        assert!(
            error.starts_with("privacy_rule_prefix_invalid: prefix-key"),
            "{pattern}: {error}"
        );
    }
    // Boundary lengths pass, and the prefix is trimmed before compiling.
    for pattern in ["abc".to_string(), "  abc  ".to_string(), "a".repeat(64)] {
        let mut boundary = PrivacySettings {
            enabled: true,
            ..PrivacySettings::default()
        };
        boundary.rules.builtins.clear();
        let mut rule = prefix_rule("");
        rule.pattern = pattern.clone();
        boundary.rules.custom.push(rule);
        assert!(
            CompiledPolicy::compile(&boundary).is_ok(),
            "{pattern:?} must compile"
        );
    }
}

#[test]
fn credentials_split_api_key_and_token_kinds_and_apply_actions() {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings
        .actions
        .insert("API_KEY".into(), PrivacyAction::Warn);
    settings.actions.insert("TOKEN".into(), PrivacyAction::Mask);
    let runtime = runtime_with(settings);
    let request = request(&runtime, "credentials-kinds");
    let api_key = "sk-proj-AbCdEfGhIjKlMnOpQrStUvWx";
    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signature123456";
    let text = format!("key {api_key} jwt {jwt}");
    let redacted = request.redact_text(&text, false).unwrap();
    assert!(redacted.contains(api_key), "{redacted}");
    assert!(!redacted.contains(jwt), "{redacted}");
    let detail = request.detail();
    assert_eq!(detail.warned_values, 1);
    assert_eq!(detail.matched_values, 1);
    let kinds = detail
        .hits
        .iter()
        .map(|hit| (hit.kind.as_str(), hit.action.as_str()))
        .collect::<Vec<_>>();
    assert!(kinds.contains(&("API_KEY", "warn")), "{kinds:?}");
    assert!(kinds.contains(&("TOKEN", "mask")), "{kinds:?}");
}

/// Characters of `original` that still appear in a preview; only the kept
/// head may legitimately match.
fn leaked_characters(preview: &str, original: &str) -> usize {
    preview
        .chars()
        .filter(|character| original.contains(*character))
        .count()
}

#[test]
fn hits_are_capped_and_previews_never_reveal_the_whole_value() {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.rules.builtins.clear();
    settings.rules.custom.push(PrivacyCustomRule {
        id: "ids".into(),
        name: "IDs".into(),
        enabled: true,
        kind: PrivacyRuleKind::Regex,
        pattern: r"ID[0-9]{3}".into(),
        priority: 200,
        value_kind: "CUSTOM".into(),
    });
    let runtime = runtime_with(settings);
    let request = request(&runtime, "hit-cap");
    let text = (0..250)
        .map(|index| format!("ID{index:03}"))
        .collect::<Vec<_>>()
        .join(" ");
    request.redact_text(&text, false).unwrap();
    let detail = request.detail();
    assert_eq!(detail.matched_values, 250);
    assert_eq!(detail.hits.len(), MAX_HITS);
    // A short non-personal value is fully masked by character count.
    assert_eq!(detail.hits[0].preview, "*****");
    assert_eq!(detail.hits[0].original_len, 5);

    // Personal kinds keep at most the first character and never the tail.
    let preview = preview_settings(email_settings(), "user@example.com".into()).unwrap();
    let hit = &preview.detail.hits[0];
    assert_eq!(hit.preview, "u…");
    assert_eq!(hit.original_len, 16);
    assert_eq!(leaked_characters(&hit.preview, "user@example.com"), 1);
    assert!(!hit.preview.contains("om"), "the tail must never be kept");

    // Secret kinds below 16 characters expose nothing at all.
    for password in ["abc1234", "abc12345", "abc123456"] {
        let preview =
            preview_settings(PrivacySettings::default(), format!("password={password}")).unwrap();
        let hit = &preview.detail.hits[0];
        assert_eq!(hit.kind, "PASSWORD", "{password}");
        assert_eq!(
            hit.preview,
            "*".repeat(password.chars().count()),
            "{password}"
        );
        assert_eq!(leaked_characters(&hit.preview, password), 0, "{password}");
        assert!(
            !hit.preview.contains(&password[password.len() - 2..]),
            "{password}: the tail must never be kept"
        );
    }

    // A long API key keeps only the non-random head that names its kind.
    let api_key = "sk-proj-AbCdEfGhIjKlMnOpQrStUvWx";
    let preview = preview_settings(PrivacySettings::default(), api_key.into()).unwrap();
    let hit = &preview.detail.hits[0];
    assert_eq!(hit.kind, "API_KEY");
    assert_eq!(hit.preview, "sk-…");
    assert!(!hit.preview.contains("Wx"), "the tail must never be kept");
    assert!(!hit.preview.contains("AbCdEfGh"));

    let underscore_key = "hf_abcdefghijklmnopqrstuvwx";
    let preview = preview_settings(PrivacySettings::default(), underscore_key.into()).unwrap();
    assert_eq!(preview.detail.hits[0].preview, "hf_…");

    // Multibyte values are measured and masked by character, not byte.
    let multibyte_settings = |value_kind: &str| {
        let mut settings = PrivacySettings {
            enabled: true,
            ..PrivacySettings::default()
        };
        settings.rules.builtins.clear();
        settings.rules.custom.push(PrivacyCustomRule {
            id: "secret".into(),
            name: "Secret".into(),
            enabled: true,
            kind: PrivacyRuleKind::Literal,
            pattern: "绝密口令".into(),
            priority: 200,
            value_kind: value_kind.into(),
        });
        settings
    };
    let preview = preview_settings(multibyte_settings("CUSTOM"), "绝密口令".into()).unwrap();
    let hit = &preview.detail.hits[0];
    assert_eq!(hit.preview, "****");
    assert_eq!(hit.original_len, 4);

    let preview = preview_settings(multibyte_settings("TERM"), "绝密口令".into()).unwrap();
    let hit = &preview.detail.hits[0];
    assert_eq!(hit.preview, "绝…");
    assert_eq!(hit.original_len, 4);
    assert!(
        !hit.preview.contains("口令"),
        "the multibyte tail stays hidden"
    );
}

#[test]
fn preview_reports_warn_and_block_actions_without_sending_anything() {
    let mut block = email_settings();
    block.actions.insert("EMAIL".into(), PrivacyAction::Block);
    let preview = preview_settings(block, "user@example.com".into()).unwrap();
    assert!(preview.detail.blocked);
    assert_eq!(preview.redacted, "user@example.com");
    assert_eq!(preview.detail.hits[0].action, "block");
    assert_eq!(preview.detail.hits[0].placeholder, "");

    let mut warn = email_settings();
    warn.actions.insert("EMAIL".into(), PrivacyAction::Warn);
    let preview = preview_settings(warn, "user@example.com".into()).unwrap();
    assert!(!preview.detail.blocked);
    assert_eq!(preview.detail.warned_values, 1);
    assert_eq!(preview.redacted, "user@example.com");
    assert_eq!(preview.detail.hits[0].action, "warn");
}

#[test]
fn allowlist_wins_over_warn_and_block_actions() {
    let mut settings = email_settings();
    settings.rules.allowlist.push("allowed@example.com".into());
    settings
        .actions
        .insert("EMAIL".into(), PrivacyAction::Block);
    let runtime = runtime_with(settings);
    let allowed_request = runtime
        .begin("codex", &[], br#"{"input":"allowed@example.com"}"#, None)
        .unwrap()
        .unwrap();
    let redacted = allowed_request
        .prepare(br#"{"input":"allowed@example.com"}"#, "p")
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&redacted).unwrap()["input"],
        "allowed@example.com"
    );
    let detail = allowed_request.detail();
    assert!(detail.hits.is_empty());
    assert_eq!(detail.warned_values, 0);
    assert!(!detail.blocked);

    // A non-allowlisted value in the same request still blocks.
    let error = runtime
        .begin(
            "codex",
            &[],
            br#"{"input":"allowed@example.com hidden@example.com"}"#,
            None,
        )
        .err()
        .unwrap();
    assert!(error.contains("kind=EMAIL"), "{error}");
    assert!(!error.contains("hidden@example.com"), "{error}");

    // Warn is equally suppressed for the allowlisted value.
    let mut warn = email_settings();
    warn.rules.allowlist.push("allowed@example.com".into());
    warn.actions.insert("EMAIL".into(), PrivacyAction::Warn);
    let runtime = runtime_with(warn);
    let warn_request = request(&runtime, "allowlist-warn");
    assert_eq!(
        warn_request
            .redact_text("allowed@example.com", false)
            .unwrap(),
        "allowed@example.com"
    );
    assert_eq!(warn_request.detail().warned_values, 0);
    assert!(warn_request.detail().hits.is_empty());
}

#[test]
fn legacy_settings_json_defaults_policy_fields_and_rule_value_kind() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let legacy = json!({
        "enabled": true,
        "rules": {
            "builtins": ["email"],
            "custom": [{
                "id": "old",
                "name": "Old",
                "enabled": true,
                "kind": "literal",
                "pattern": "legacy-secret",
                "priority": 0
            }],
            "allowlist": []
        }
    });
    db.with_conn(|connection| {
        crate::db::helpers::db_put(
            connection,
            crate::db::schema::DbTable::ProxyGatewaySettings,
            super::config::SETTINGS_ID,
            &legacy,
        )
    })
    .unwrap();
    let settings = load_settings(&db).unwrap();
    assert!(settings.actions.is_empty());
    assert!(settings.words.is_empty());
    assert!(!settings.words_any_case);
    assert!(!settings.words_whole);
    assert!(!settings.notify_masked);
    assert_eq!(settings.rules.custom[0].value_kind, "CUSTOM");
    // The legacy record must still compile and redact.
    let policy = CompiledPolicy::compile(&settings).unwrap();
    assert!(policy.action_for("EMAIL") == PrivacyAction::Mask);
}

#[test]
fn policy_updates_persist_actions_words_and_flags() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let mut actions = BTreeMap::new();
    actions.insert("EMAIL".to_string(), PrivacyAction::Warn);
    let (saved, policy) = update_settings(
        &db,
        PrivacySettingsUpdate {
            enabled: Some(true),
            rules: Some(PrivacyRules::default()),
            actions: Some(actions.clone()),
            words: Some(vec!["ProjectX".to_string()]),
            words_any_case: Some(true),
            words_whole: Some(true),
            keep_key_shape: Some(true),
            notify_masked: Some(true),
            route_to: None,
            model: None,
            model_scores: None,
            plugin_rule_categories: None,
        },
    )
    .unwrap();
    assert_eq!(saved.actions, actions);
    assert_eq!(saved.words, vec!["ProjectX".to_string()]);
    assert!(saved.words_any_case);
    assert!(saved.words_whole);
    assert!(saved.keep_key_shape);
    assert!(saved.notify_masked);
    assert!(policy.keep_key_shape);
    assert!(policy.enabled);
    let loaded = load_settings(&db).unwrap();
    assert_eq!(loaded, saved);
}

#[test]
fn invalid_words_and_value_kinds_return_explicit_errors() {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    for (words, expected) in [
        (vec!["  ".to_string()], "privacy_words_invalid"),
        (
            vec!["x".repeat(MAX_WORD_BYTES + 1)],
            "privacy_words_invalid",
        ),
        (
            vec!["word".to_string(); MAX_WORDS + 1],
            "privacy_words_limit",
        ),
    ] {
        settings.words = words;
        let error = CompiledPolicy::compile(&settings).err().unwrap();
        assert!(error.starts_with(expected), "{error}");
    }
    settings.words.clear();
    settings.rules.custom.push(PrivacyCustomRule {
        id: "too-long-kind".into(),
        name: "Too long kind".into(),
        enabled: true,
        kind: PrivacyRuleKind::Literal,
        pattern: "value".into(),
        priority: 0,
        value_kind: "K".repeat(MAX_VALUE_KIND_BYTES + 1),
    });
    let error = CompiledPolicy::compile(&settings).err().unwrap();
    assert!(
        error.starts_with("privacy_rule_value_kind_invalid"),
        "{error}"
    );
}

#[test]
fn privacy_key_file_is_persisted_and_tokens_stay_stable_across_runtimes() {
    let directory = tempfile::tempdir().unwrap();
    let paths = crate::coding::proxy_gateway::paths::ProxyGatewayPaths::new(directory.path());
    let body = br#"{"input":"user@example.com"}"#;
    let first = PrivacyRuntime::new(None, Some(&paths));
    let mut privacy_settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    privacy_settings.rules.builtins.push("email".into());
    first.publish(CompiledPolicy::compile(&privacy_settings).unwrap());
    let first_request = first.begin("codex", &[], b"{}", None).unwrap().unwrap();
    let token = first_request.prepare(body, "p").unwrap();
    assert_ne!(token, body, "the fixture must actually be redacted");
    assert!(!String::from_utf8_lossy(&token).contains("user@example.com"));
    let key = std::fs::read(paths.privacy_key_path()).unwrap();
    assert_eq!(key.len(), PRIVACY_KEY_BYTES);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(paths.privacy_key_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let second = PrivacyRuntime::new(None, Some(&paths));
    second.publish(CompiledPolicy::compile(&privacy_settings).unwrap());
    let second_request = second.begin("codex", &[], b"{}", None).unwrap().unwrap();
    assert_eq!(second_request.prepare(body, "p").unwrap(), token);
}

#[test]
fn known_values_are_remapped_in_later_turns_without_the_original_rule() {
    let runtime = runtime();
    let first = request(&runtime, "known-values");
    let body = json!({"input":"password=hunter2"}).to_string();
    let masked: Value =
        serde_json::from_slice(&first.prepare(body.as_bytes(), "p").unwrap()).unwrap();
    let masked_input = masked["input"].as_str().unwrap();
    let token = masked_input
        .strip_prefix("password=")
        .expect("assignment prefix is kept")
        .to_string();
    assert!(!token.contains("hunter2"));

    // Next turn: no assignment syntax, so only the known-value pass can catch it.
    let second = request(&runtime, "known-values");
    let follow_up = json!({"input":"the vault code is hunter2, keep it"});
    let masked: Value = serde_json::from_slice(
        &second
            .prepare(follow_up.to_string().as_bytes(), "p")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        masked["input"].as_str().unwrap(),
        format!("the vault code is {token}, keep it")
    );

    // Short known values never rewrite a substring of an ordinary word.
    let third = request(&runtime, "known-values");
    let body = json!({"input":"hunter2s and hunter20"}).to_string();
    let masked: Value =
        serde_json::from_slice(&third.prepare(body.as_bytes(), "p").unwrap()).unwrap();
    assert_eq!(masked["input"], "hunter2s and hunter20");
}

#[test]
fn literal_placeholder_prefixes_pass_through_and_tolerant_forms_restore() {
    let request = request(&runtime(), "literal-prefix");
    let masked: Value = serde_json::from_slice(
        &request
            .prepare(br#"{"input":"user@example.com"}"#, "p")
            .unwrap(),
    )
    .unwrap();
    let token = masked["input"].as_str().unwrap().to_string();
    let literal = json!({"input":"__AITB_PRIV_fake_secret and __AITB_PRIV_"}).to_string();
    assert_eq!(
        request.restore(literal.as_bytes()).unwrap(),
        literal.as_bytes()
    );
    let upper = token.to_ascii_uppercase();
    assert_eq!(
        request
            .restore_text(&format!("prefix {upper} suffix"), false)
            .unwrap()
            .0,
        "prefix user@example.com suffix"
    );
    let escaped = token.replace('_', "\\_");
    assert_eq!(
        request
            .restore_text(&format!("prefix {escaped} suffix"), false)
            .unwrap()
            .0,
        "prefix user@example.com suffix"
    );
    assert!(request
        .restore_text("__AITB_PRIV_0000000000000000__", false)
        .unwrap_err()
        .starts_with("privacy_token_unknown"));
}

#[test]
fn nested_json_keeps_formatting_scans_keys_and_never_parses_a_credential_first() {
    let request = request(&runtime(), "nested-format");
    let arguments = "{\n  \"password\": \"[1,2,3]\",\n  \"user@example.com\": \"account\"\n}";
    let body = json!({"input":[{"type":"function_call","name":"write","call_id":"c","arguments":arguments}]})
        .to_string();
    let masked_bytes = request.prepare(body.as_bytes(), "p").unwrap();
    let masked: Value = serde_json::from_slice(&masked_bytes).unwrap();
    let masked_arguments = masked["input"][0]["arguments"].as_str().unwrap();
    assert!(!masked_arguments.contains("[1,2,3]"));
    assert!(!masked_arguments.contains("user@example.com"));
    assert!(masked_arguments.contains("\n  "), "indentation preserved");
    let restored: Value = serde_json::from_slice(&request.restore(&masked_bytes).unwrap()).unwrap();
    assert_eq!(restored, serde_json::from_str::<Value>(&body).unwrap());
}

#[test]
fn every_supported_cli_route_key_maps_to_its_own_cli() {
    let runtime = enabled_runtime();
    for cli in GatewayCliKey::supported_mvp() {
        let request = runtime
            .begin(cli.as_str(), &[], b"{}", None)
            .unwrap()
            .unwrap();
        assert_eq!(request.cli_key, cli, "{}", cli.as_str());
    }
}

#[test]
fn credential_patterns_cover_known_key_shapes_and_ignore_slugs() {
    let request = request(&runtime(), "credentials");
    let secrets = [
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signature123456",
        // Placeholder key shapes are split with `concat!` so GitHub secret scanning
        // does not flag the raw literals; the runtime value is unchanged.
        concat!("AIzaSyA1234567890", "abcdefghijklmnopqrstuv"),
        concat!("ASIA", "IOSFODNN7EXAMPLE"),
        "sk_live_51H8xY2abcdefghijklmnop",
        "rk_live_51H8xY2abcdefghijklmnop",
        "glpat-abcdefghijklmnopqrst",
        "hf_abcdefghijklmnopqrstuvwx",
        "gsk_abcdefghijklmnopqrstuvwx",
        "xai-abcdefghijklmnopqrstuvwx",
        "npm_abcdefghijklmnopqrstuvwx",
        "pypi-abcdefghijklmnopqrstuvwx",
        "cfut_abcdefghijklmnopqrstuvwx",
        "cfat_abcdefghijklmnopqrstuvwx",
        "cfk_abcdefghijklmnopqrstuvwx",
        "cfoat_abcdefghijklmnopqrstuvwx",
        "SG.abcdefghijklmnop.qrstuvwxyz012345",
        "ark-abcdefghijklmnopqrstuvwx",
        "sk-proj-AbCdEfGhIjKlMnOpQrStUvWx",
        "ghp_abcdefghijklmnopqrstuvwx",
        "github_pat_abcdefghijklmnopqrstuvwx",
        "AKIAIOSFODNN7EXAMPLE",
        "xoxb-123456789012-abcdefghijkl",
        "Authorization: Bearer abcdefghijklmnop",
        "Cookie: session=abcdefghijklmnop",
    ];
    for secret in secrets {
        let redacted = request.redact_text(secret, false).unwrap();
        assert_ne!(redacted, secret, "{secret}");
        assert!(redacted.contains(TOKEN_PREFIX), "{secret}");
    }
    for slug in [
        "sk-hynix-third-quarter-profit",
        "sk-hynix-Q3-profit-report",
        "SK-hynix-third-quarter-profit",
        "SK-hynix-Q3-profit-report",
    ] {
        assert_eq!(request.redact_text(slug, false).unwrap(), slug);
    }
}

#[test]
fn password_patterns_reject_templates_types_and_paths_but_keep_code_syntax() {
    let request = request(&runtime(), "passwords");
    for (text, expected) in [
        ("connect(password=abc123)", "connect(password="),
        ("DB_PASSWORD=MySecret99", "DB_PASSWORD="),
        ("OPENAI_API_KEY=sk-AbCdEfGhIjKlMnOp", "OPENAI_API_KEY="),
        ("密码是MySecret99", "密码是"),
        ("密钥：MySecret99", "密钥："),
    ] {
        let redacted = request.redact_text(text, false).unwrap();
        assert!(redacted.starts_with(expected), "{text} -> {redacted}");
        assert!(!redacted.contains("MySecret99") && !redacted.contains("abc123"));
    }
    for text in [
        "password: string",
        "password: undefined",
        "password: ${DB_PASSWORD}",
        "password: <your-password>",
        "password: ****",
        "api_key: process.env.OPENAI_API_KEY",
        "pwd: /Users/alice/projects",
        "pwd: C:\\Users\\alice",
        // Lowercase `*_key` identifiers are code, not credentials.
        "cache_key = \"user_list_v1\"",
        "sort_key = \"created_at\"",
        "public_key = \"ssh-ed25519 AAAA\"",
        "primary_key = \"id_1234\"",
        "foreign_key = \"org_1234\"",
        "prompt_cache_key = \"abc12345\"",
        // Uppercase env names still need the identifier exclusions.
        "CACHE_KEY=user_list_v1",
        "SORT_KEY=created_at",
        "PUBLIC_KEY=ssh-ed25519AAAA",
        "PROMPT_CACHE_KEY=abc12345",
        "PRIMARY_KEY=id_1234",
        "FOREIGN_KEY=org_1234",
    ] {
        assert_eq!(request.redact_text(text, false).unwrap(), text, "{text}");
    }
    // Real uppercase secret variables still match.
    for text in ["API_KEY=abcdef1234", "DB_PASSWORD=MySecret99"] {
        assert_ne!(request.redact_text(text, false).unwrap(), text, "{text}");
    }
}

#[test]
fn connection_strings_redact_only_the_password_and_skip_test_credentials() {
    let request = request(&runtime(), "connection-strings");
    for (text, expected) in [
        (
            "postgres://alice:MySecret99@db.example:5432/app",
            "postgres://alice:",
        ),
        ("redis://:MySecret99@cache:6379/0", "redis://:"),
        ("https://bob:MySecret99@host.example/path", "https://bob:"),
        (
            "clickhouse://bob:MySecret99@host.example/db",
            "clickhouse://bob:",
        ),
    ] {
        let redacted = request.redact_text(text, false).unwrap();
        assert!(redacted.starts_with(expected), "{text} -> {redacted}");
        assert!(redacted.contains('@'));
        assert!(!redacted.contains("MySecret99"));
    }
    for text in [
        "postgres://postgres:postgres@db.example/app",
        "mysql://root:root@db.example/app",
        "redis://${USER}:${PASS}@cache:6379",
    ] {
        assert_eq!(request.redact_text(text, false).unwrap(), text, "{text}");
    }
}

#[test]
fn email_and_ip_rules_avoid_false_positives() {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.rules.builtins.push("email".into());
    settings.rules.builtins.push("ip".into());
    let runtime = PrivacyRuntime::new(None, None);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
    let request = runtime.begin("codex", &[], b"{}", None).unwrap().unwrap();
    for text in [
        "git@github.com:owner/repo.git",
        "assets/icon@2x.png",
        "read @AGENTS.md",
        "admin@localhost",
        "https://user:pass@host.example/path",
        "Chrome/120.0.6099.109",
        "v1.2.3.4",
        "version 1.2.3.4",
    ] {
        assert_eq!(request.redact_text(text, false).unwrap(), text, "{text}");
    }
    for text in ["real.user@corp.dev", "server 192.168.1.20 ready"] {
        assert_ne!(request.redact_text(text, false).unwrap(), text, "{text}");
    }
}

#[test]
fn allowlist_is_case_insensitive_trimmed_and_protects_substrings() {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.rules.builtins.push("email".into());
    settings
        .rules
        .allowlist
        .push("  Allowed@Example.ORG  ".into());
    let runtime = PrivacyRuntime::new(None, None);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
    let request = runtime.begin("codex", &[], b"{}", None).unwrap().unwrap();
    let text = "allowed@example.org and hidden@example.org";
    let redacted = request.redact_text(text, false).unwrap();
    assert!(redacted.starts_with("allowed@example.org "));
    assert!(!redacted.contains("hidden@example.org"));
}

#[test]
fn non_json_container_prefixed_strings_are_plain_text_not_a_hard_error() {
    // A tool argument that merely starts with `{`/`[` is not nested JSON. The
    // payload walker must scan it as text instead of rejecting the request.
    let request = request(&runtime(), "non-json-containers");
    for (index, content) in [
        "[dependencies]\nserde = \"1.0\"\nuser@example.com",
        "[INFO] ok user@example.com",
        "[ -f file ] && cat user@example.com",
        "{ let key = 1; } user@example.com",
    ]
    .into_iter()
    .enumerate()
    {
        let body = json!({"input":[{
            "type": "function_call",
            "name": "run",
            "call_id": format!("call-{index}"),
            "arguments": json!({"content": content}).to_string(),
        }]});
        let masked = request
            .prepare(&serde_json::to_vec(&body).unwrap(), "p")
            .unwrap();
        let masked_text = String::from_utf8_lossy(&masked);
        assert!(
            masked_text.contains(TOKEN_PREFIX),
            "{content} must still be redacted"
        );
        assert!(
            !masked_text.contains("user@example.com"),
            "{content} leaked the email"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&request.restore(&masked).unwrap()).unwrap(),
            body,
            "{content} must round-trip"
        );
    }
}

#[test]
fn nested_json_restores_private_keys_with_inner_escaping() {
    let request = request(&runtime(), "nested-private-key");
    let private_key = "-----BEGIN RSA PRIVATE KEY-----\nMIIBVwIBADANBgkqhkiG9w0BAQEFAASC\n-----END RSA PRIVATE KEY-----";
    // Two levels of string encoding: the outer `arguments` string contains a
    // JSON document whose `content` value contains another JSON document.
    let inner_document = json!({"value": private_key}).to_string();
    let arguments = json!({"content": inner_document}).to_string();
    let body = json!({"input":[{
        "type": "function_call",
        "name": "write",
        "call_id": "call-pem",
        "arguments": arguments,
    }]});
    let masked = request
        .prepare(&serde_json::to_vec(&body).unwrap(), "p")
        .unwrap();
    assert!(!String::from_utf8_lossy(&masked).contains("MIIBVw"));

    // Restoring changes the innermost string, not the document boundaries:
    // both JSON levels must still parse after the round-trip.
    let restored: Value = serde_json::from_slice(&request.restore(&masked).unwrap()).unwrap();
    assert_eq!(restored, body);
    let restored_arguments: Value = serde_json::from_str(
        restored["input"][0]["arguments"]
            .as_str()
            .expect("arguments string"),
    )
    .unwrap();
    let restored_inner: Value =
        serde_json::from_str(restored_arguments["content"].as_str().unwrap()).unwrap();
    assert_eq!(restored_inner["value"], private_key);
}

#[test]
fn allowlist_also_blocks_values_already_known_from_an_earlier_turn() {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.rules.builtins.push("email".into());
    let runtime = PrivacyRuntime::new(None, None);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());

    let first = request(&runtime, "allow-known");
    let masked = first
        .prepare(br#"{"input":"hidden@example.com"}"#, "p")
        .unwrap();
    assert!(!String::from_utf8_lossy(&masked).contains("hidden@example.com"));

    // The same address is allowed afterwards. Its earlier token must not let
    // the known-values pass resurrect it in this turn.
    settings.rules.allowlist.push("hidden@example.com".into());
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
    let second = request(&runtime, "allow-known");
    let text = "hidden@example.com and other@corp.dev";
    let redacted = second.redact_text(text, false).unwrap();
    assert!(redacted.starts_with("hidden@example.com "), "{redacted}");
    assert!(!redacted.contains("other@corp.dev"), "{redacted}");
}

#[test]
fn log_redaction_never_writes_the_production_known_value_map() {
    let runtime = runtime();
    let request = request(&runtime, "log-isolation");
    request
        .prepare(br#"{"input":"user@example.com"}"#, "p")
        .unwrap();
    let before = runtime.mappings.lock().unwrap().by_original.len();

    let body = br#"{"input":"other@corp.dev"}"#;
    let log = request.log_body(body, body.len() as u64);
    assert!(!log.contains("other@corp.dev"), "{log}");
    let text = request.log_text("other@corp.dev");
    assert!(!text.contains("other@corp.dev"), "{text}");
    let runtime_log = runtime.redact_log_text("other@corp.dev");
    assert!(!runtime_log.contains("other@corp.dev"), "{runtime_log}");

    assert_eq!(
        runtime.mappings.lock().unwrap().by_original.len(),
        before,
        "a value first seen in a log must stay out of the production LRU"
    );
}

fn keep_key_shape_settings(keep_key_shape: bool) -> PrivacySettings {
    PrivacySettings {
        enabled: true,
        keep_key_shape,
        ..PrivacySettings::default()
    }
}

fn shaped_marker<'a>(token: &'a str, head: &str) -> &'a str {
    token
        .strip_prefix(head)
        .unwrap_or_else(|| panic!("expected the {head} head in {token}"))
}

#[test]
fn keep_key_shape_defaults_off_and_keeps_the_existing_placeholder() {
    let settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    assert!(!settings.keep_key_shape);
    let runtime = runtime_with(settings);
    let api_key = "sk-proj-AbCdEfGhIjKlMnOpQrStUvWx";
    let request = request(&runtime, "shape-default-off");
    let redacted = request.redact_text(api_key, false).unwrap();
    assert_eq!(
        redacted.len(),
        TOKEN_PREFIX.len() + TOKEN_HEX_LEN + 2,
        "{redacted}"
    );
    assert!(redacted.starts_with(TOKEN_PREFIX), "{redacted}");
    assert!(redacted.ends_with("__"), "{redacted}");
    assert!(
        !redacted.contains("sk-proj-"),
        "the default must not keep any head: {redacted}"
    );
    assert_eq!(request.restore_text(&redacted, false).unwrap().0, api_key);
}

#[test]
fn keep_key_shape_keeps_the_api_key_head_and_round_trips() {
    let runtime = runtime_with(keep_key_shape_settings(true));
    let api_key = "sk-proj-AbCdEfGhIjKlMnOpQrStUvWx";
    let request = request(&runtime, "shape-round-trip");
    let body = json!({ "input": api_key }).to_string();
    let prepared = request.prepare(body.as_bytes(), "p").unwrap();
    let masked: Value = serde_json::from_slice(&prepared).unwrap();
    let token = masked["input"].as_str().unwrap().to_string();
    let marker = shaped_marker(&token, "sk-proj-");
    assert!(token.starts_with("sk-proj-"), "{token}");
    assert_eq!(
        marker.len(),
        TOKEN_PREFIX.len() + TOKEN_HEX_LEN + 2,
        "{token}"
    );
    assert!(marker.starts_with(TOKEN_PREFIX), "{token}");
    assert!(marker.ends_with("__"), "{token}");
    let hex = &marker[TOKEN_PREFIX.len()..TOKEN_PREFIX.len() + TOKEN_HEX_LEN];
    assert!(
        hex.chars()
            .all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character)),
        "{token}"
    );

    // Restoring only replaces the marker, so the kept head stays in place.
    assert_eq!(request.restore_text(&token, false).unwrap().0, api_key);
    let restored: Value = serde_json::from_slice(&request.restore(&prepared).unwrap()).unwrap();
    assert_eq!(restored, serde_json::from_str::<Value>(&body).unwrap());
    assert_eq!(
        restored["input"]
            .as_str()
            .unwrap()
            .matches("sk-proj-")
            .count(),
        1,
        "the head must appear exactly once after a round trip"
    );
}

#[test]
fn shaped_tokens_are_stable_and_a_policy_toggle_never_rewrites_them() {
    let runtime = runtime_with(keep_key_shape_settings(true));
    let api_key = "sk-proj-AbCdEfGhIjKlMnOpQrStUvWx";
    let first = request(&runtime, "shape-stable");
    let shaped = first.redact_text(api_key, false).unwrap();
    let marker = shaped_marker(&shaped, "sk-proj-");
    assert_eq!(marker.len(), TOKEN_PREFIX.len() + TOKEN_HEX_LEN + 2);

    let second = request(&runtime, "shape-stable");
    assert_eq!(second.redact_text(api_key, false).unwrap(), shaped);

    // Turning the setting off leaves an already emitted token untouched.
    runtime.publish(CompiledPolicy::compile(&keep_key_shape_settings(false)).unwrap());
    let third = request(&runtime, "shape-stable");
    assert_eq!(third.redact_text(api_key, false).unwrap(), shaped);

    // A value first seen while off keeps the plain placeholder after enabling.
    let other = "sk-proj-ZzYyXxWwVvUuTtSsRrQqPpOo";
    let fourth = request(&runtime, "shape-stable");
    let plain = fourth.redact_text(other, false).unwrap();
    assert!(plain.starts_with(TOKEN_PREFIX), "{plain}");
    runtime.publish(CompiledPolicy::compile(&keep_key_shape_settings(true)).unwrap());
    let fifth = request(&runtime, "shape-stable");
    assert_eq!(fifth.redact_text(other, false).unwrap(), plain);
}

#[test]
fn shaped_and_plain_tokens_for_the_same_value_never_collide() {
    let directory = tempfile::tempdir().unwrap();
    let paths = crate::coding::proxy_gateway::paths::ProxyGatewayPaths::new(directory.path());
    let plain_runtime = PrivacyRuntime::new(None, Some(&paths));
    plain_runtime.publish(CompiledPolicy::compile(&keep_key_shape_settings(false)).unwrap());
    let shaped_runtime = PrivacyRuntime::new(None, Some(&paths));
    shaped_runtime.publish(CompiledPolicy::compile(&keep_key_shape_settings(true)).unwrap());
    let api_key = "sk-proj-AbCdEfGhIjKlMnOpQrStUvWx";
    let plain = request(&plain_runtime, "shape-collision")
        .redact_text(api_key, false)
        .unwrap();
    let shaped = request(&shaped_runtime, "shape-collision")
        .redact_text(api_key, false)
        .unwrap();
    let shaped_marker_text = shaped_marker(&shaped, "sk-proj-");
    assert_ne!(
        plain, shaped_marker_text,
        "the HMAC domains must stay separate"
    );

    // The generator itself is deterministic and domain-separated.
    let key = [7u8; PRIVACY_KEY_BYTES];
    assert_eq!(
        placeholder_token(&key, api_key, 0, true),
        placeholder_token(&key, api_key, 0, true)
    );
    assert_ne!(
        placeholder_token(&key, api_key, 0, true),
        placeholder_token(&key, api_key, 0, false)
    );
}

#[test]
fn values_without_a_recognized_head_keep_the_plain_placeholder() {
    let mut settings = keep_key_shape_settings(true);
    settings.rules.builtins.clear();
    settings.rules.custom.push(PrivacyCustomRule {
        id: "hex-api-key".into(),
        name: "Hex API key".into(),
        enabled: true,
        kind: PrivacyRuleKind::Regex,
        pattern: "[0-9a-f]{32}".into(),
        priority: 200,
        value_kind: "API_KEY".into(),
    });
    let runtime = runtime_with(settings);
    let hex = "0123456789abcdef0123456789abcdef";
    let request = request(&runtime, "shape-no-head");
    let redacted = request.redact_text(hex, false).unwrap();
    assert_eq!(
        redacted.len(),
        TOKEN_PREFIX.len() + TOKEN_HEX_LEN + 2,
        "{redacted}"
    );
    assert!(redacted.starts_with(TOKEN_PREFIX), "{redacted}");
    assert_eq!(request.restore_text(&redacted, false).unwrap().0, hex);

    assert_eq!(key_head(hex), None);
    assert_eq!(key_head("abc123"), None);
    assert_eq!(key_head("abc-"), None, "a head needs content after it");
    assert_eq!(key_head("sk-proj-AbCdEf"), Some("sk-proj-"));
    assert_eq!(key_head("hf_abcdef"), Some("hf_"));
    assert_eq!(key_head("gsk_abcdef"), Some("gsk_"));
    assert_eq!(key_head("npmx-abcdef"), Some("npmx-"));
    assert_eq!(key_head("ab_abcdef"), Some("ab_"));
    assert_eq!(
        key_head("abcdef-ghij"),
        None,
        "the fallback head is at most four letters"
    );
}

#[test]
fn shaped_tokens_in_credential_fields_are_not_redacted_again() {
    let runtime = runtime_with(keep_key_shape_settings(true));
    let api_key = "sk-proj-AbCdEfGhIjKlMnOpQrStUvWx";
    let first = request(&runtime, "shape-credential");
    let shaped = first.redact_text(api_key, false).unwrap();
    assert!(shaped.starts_with("sk-proj-__AITB_PRIV_"), "{shaped}");

    let body = json!({ "password": shaped, "api_key": shaped }).to_string();
    let second = request(&runtime, "shape-credential");
    let prepared_bytes = second.prepare(body.as_bytes(), "p").unwrap();
    let prepared: Value = serde_json::from_slice(&prepared_bytes).unwrap();
    assert_eq!(prepared["password"], shaped);
    assert_eq!(prepared["api_key"], shaped);
    assert!(
        second.detail().hits.is_empty(),
        "an exact shaped placeholder is already redacted"
    );
    assert_eq!(second.redact_text(&shaped, true).unwrap(), shaped);

    // Restoring the credential fields still yields the full original.
    let restored: Value =
        serde_json::from_slice(&second.restore(&prepared_bytes).unwrap()).unwrap();
    assert_eq!(restored["password"], api_key);
    assert_eq!(restored["api_key"], api_key);

    // The ordinary exact placeholder keeps its previous treatment.
    let plain = format!("{TOKEN_PREFIX}0123456789abcdef__");
    assert_eq!(second.redact_text(&plain, true).unwrap(), plain);
}

#[test]
fn logs_never_contain_shaped_originals_and_force_the_plain_mask() {
    let runtime = runtime_with(keep_key_shape_settings(true));
    let api_key = "sk-proj-AbCdEfGhIjKlMnOpQrStUvWx";
    let request = request(&runtime, "shape-log");
    let body = json!({ "input": api_key }).to_string();
    let prepared: Value =
        serde_json::from_slice(&request.prepare(body.as_bytes(), "p").unwrap()).unwrap();
    let shaped = prepared["input"].as_str().unwrap().to_string();
    let marker = shaped_marker(&shaped, "sk-proj-").to_string();

    let log = request.log_body(body.as_bytes(), body.len() as u64);
    assert!(!log.contains(api_key), "{log}");
    assert_eq!(
        log.matches(TOKEN_PREFIX).count(),
        1,
        "the log copy keeps exactly the marker: {log}"
    );
    assert!(log.contains(&marker), "{log}");
    assert!(
        !log.contains("sk-proj-"),
        "the log copy must drop the kept head: {log}"
    );

    let text = request.log_text(&format!("use {api_key} now"));
    assert!(!text.contains(api_key), "{text}");
    assert_eq!(text, format!("use {marker} now"));
    assert!(!text.contains("sk-proj-"), "{text}");

    // A value first seen in a log copy uses the plain placeholder: Log mode
    // never keeps the head.
    let fresh = request.log_text("sk-proj-ZzYyXxWwVvUuTtSsRrQqPpOo");
    assert!(fresh.starts_with(TOKEN_PREFIX), "{fresh}");
    assert!(!fresh.starts_with("sk-proj-"), "{fresh}");

    // The generic `sk-` head is recognized as well as the longer forms.
    let bare_key = "sk-AbCdEfGhIjKlMnOpQrStUvWx";
    let bare_body = json!({ "input": bare_key }).to_string();
    let bare_prepared: Value =
        serde_json::from_slice(&request.prepare(bare_body.as_bytes(), "p").unwrap()).unwrap();
    let bare_shaped = bare_prepared["input"].as_str().unwrap().to_string();
    assert!(bare_shaped.starts_with("sk-__AITB_PRIV_"), "{bare_shaped}");
    let bare_marker = shaped_marker(&bare_shaped, "sk-").to_string();
    let bare_log = request.log_body(bare_body.as_bytes(), bare_body.len() as u64);
    assert!(!bare_log.contains(bare_key), "{bare_log}");
    assert!(!bare_log.contains("sk-"), "{bare_log}");
    assert!(bare_log.contains(&bare_marker), "{bare_log}");
    let bare_text = request.log_text(&format!("key {bare_key}"));
    assert_eq!(bare_text, format!("key {bare_marker}"));
    assert!(!bare_text.contains("sk-"), "{bare_text}");
}

#[test]
fn keep_key_shape_defaults_false_for_legacy_json_and_partial_updates_publish_it() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let legacy = json!({
        "enabled": true,
        "rules": { "builtins": ["credentials"], "custom": [], "allowlist": [] }
    });
    db.with_conn(|connection| {
        crate::db::helpers::db_put(
            connection,
            crate::db::schema::DbTable::ProxyGatewaySettings,
            super::config::SETTINGS_ID,
            &legacy,
        )
    })
    .unwrap();
    let settings = load_settings(&db).unwrap();
    assert!(!settings.keep_key_shape);

    let (saved, policy) = update_settings(
        &db,
        PrivacySettingsUpdate {
            enabled: None,
            rules: None,
            actions: None,
            words: None,
            words_any_case: None,
            words_whole: None,
            keep_key_shape: Some(true),
            notify_masked: None,
            route_to: None,
            model: None,
            model_scores: None,
            plugin_rule_categories: None,
        },
    )
    .unwrap();
    assert!(saved.keep_key_shape);
    assert!(policy.keep_key_shape);
    assert!(policy.enabled);
    assert!(load_settings(&db).unwrap().keep_key_shape);
    assert_eq!(saved, load_settings(&db).unwrap());
}

#[test]
fn known_values_scan_multibyte_text_without_panicking() {
    let runtime = runtime();
    request(&runtime, "multibyte-known")
        .prepare(br#"{"input":"user@example.com password=MySecret99"}"#, "p")
        .unwrap();
    let follow_up = request(&runtime, "multibyte-known");
    // CJK scripts do not use spaces between words, so known secrets adjacent to
    // Chinese characters or emoji must still be redacted without panicking.
    let adjacent = "前缀🎉user@example.com后缀😀，把MySecret99填进去";
    let redacted_adjacent = follow_up.redact_text(adjacent, false).unwrap();
    assert!(
        redacted_adjacent.starts_with("前缀🎉"),
        "{redacted_adjacent}"
    );
    assert!(redacted_adjacent.ends_with("填进去"), "{redacted_adjacent}");
    assert!(!redacted_adjacent.contains("user@example.com"));
    assert!(!redacted_adjacent.contains("MySecret99"));
    assert_eq!(
        follow_up.restore_text(&redacted_adjacent, false).unwrap().0,
        adjacent
    );

    let text = "前缀🎉 user@example.com 后缀😀";
    let redacted = follow_up.redact_text(text, false).unwrap();
    assert!(redacted.starts_with("前缀🎉 "), "{redacted}");
    assert!(redacted.ends_with(" 后缀😀"), "{redacted}");
    assert!(redacted.contains(TOKEN_PREFIX), "{redacted}");
    assert!(!redacted.contains("user@example.com"), "{redacted}");
}
