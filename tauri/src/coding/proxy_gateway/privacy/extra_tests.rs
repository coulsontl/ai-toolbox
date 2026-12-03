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
    assert!(redacted_adjacent.starts_with("前缀🎉"), "{redacted_adjacent}");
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
