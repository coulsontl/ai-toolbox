use super::*;
use chrono::{Datelike, Local};

fn preview_with(builtins: &[&str], text: &str) -> PrivacyPreview {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.rules.builtins = builtins.iter().map(|id| id.to_string()).collect();
    preview_settings(settings, text.to_string()).unwrap()
}

fn assert_redacted(builtins: &[&str], text: &str, kind: &str, rule_id: &str) -> PrivacyPreview {
    let preview = preview_with(builtins, text);
    assert_ne!(preview.redacted, text, "{text}");
    assert!(
        preview.redacted.contains(TOKEN_PREFIX),
        "{text} -> {}",
        preview.redacted
    );
    assert!(
        preview
            .detail
            .hits
            .iter()
            .any(|hit| hit.kind == kind && hit.rule_id == rule_id),
        "{text}: {:?}",
        preview.detail.hits
    );
    preview
}

fn assert_clean(builtins: &[&str], text: &str) {
    let preview = preview_with(builtins, text);
    assert_eq!(preview.redacted, text, "{text}");
    assert!(
        preview.detail.hits.is_empty(),
        "{text}: {:?}",
        preview.detail.hits
    );
}

#[test]
fn phone_matches_plain_grouped_and_prefixed_numbers() {
    for (text, secret) in [
        ("联系我 13800138000 谢谢", "13800138000"),
        ("phone: 138 0013 8000", "138 0013 8000"),
        ("phone_number 13800138000", "13800138000"),
        ("+86 13912345678", "+86 13912345678"),
        ("phone: 8613800138000", "8613800138000"),
        ("8613800138000", "8613800138000"),
    ] {
        let preview = assert_redacted(&["phone"], text, "PHONE", "phone");
        assert!(
            !preview.redacted.contains(secret),
            "{text} -> {}",
            preview.redacted
        );
    }
}

#[test]
fn phone_rejects_identifiers_counts_and_path_segments() {
    for text in [
        "order_id: 13912345678",
        "#13912345678",
        "# 13912345678",
        "13800138000 bytes",
        "13800138000  bytes",
        "/api/users/15012345678",
        "id 13912345678",
        "order_id 13912345678",
        "orderId 13912345678",
        "订单号 13912345678",
        "order_id: 8613912345678",
        "9f13800138000abc",
    ] {
        assert_clean(&["phone"], text);
    }
}

#[test]
fn id_card_checks_date_and_gb11643_checksum() {
    let preview = assert_redacted(
        &["id_card"],
        "身份证号 11010519491231002X",
        "ID_CARD",
        "id_card",
    );
    assert!(!preview.redacted.contains("11010519491231002X"));
    assert_redacted(
        &["id_card"],
        "身份证号 11010519491231002x",
        "ID_CARD",
        "id_card",
    );
    assert_clean(&["id_card"], "身份证号 110105194912310021");
    assert_clean(&["id_card"], "身份证号 11010519490230002X");
    assert_clean(&["id_card"], "a11010519491231002Xb");
}

#[test]
fn bank_card_uses_luhn_and_loses_overlaps_to_id_card() {
    assert_redacted(
        &["bank_card"],
        "card 4111 1111 1111 1111",
        "BANK_CARD",
        "bank_card",
    );
    assert_redacted(
        &["bank_card"],
        "card 4111111111111111",
        "BANK_CARD",
        "bank_card",
    );
    assert_clean(&["bank_card"], "card 4111111111111112");
    assert_clean(&["bank_card"], "card 2222 2222 2222 2222");
    assert_clean(&["bank_card"], "a4111111111111111b");

    let preview = assert_redacted(
        &["id_card", "bank_card"],
        "11010519491231002X",
        "ID_CARD",
        "id_card",
    );
    assert!(
        preview
            .detail
            .hits
            .iter()
            .all(|hit| hit.kind != "BANK_CARD"),
        "{:?}",
        preview.detail.hits
    );
}

#[test]
fn ssn_validates_area_group_serial_and_examples() {
    assert_redacted(&["ssn"], "SSN: 457-55-5462", "SSN", "ssn");
    assert_redacted(
        &["ssn"],
        "social security number is 321 54 9876",
        "SSN",
        "ssn",
    );
    for text in [
        "000-12-3456",
        "666-12-3456",
        "912-12-3456",
        "321-00-9876",
        "321-54-0000",
        "SSN 078051120",
        "111-11-1111",
        "abc457-55-5462def",
        "457-55-5462-01",
    ] {
        assert_clean(&["ssn"], text);
    }
}

#[test]
fn passport_needs_a_label_and_at_least_five_digits() {
    assert_redacted(&["passport"], "passport: AB1234567", "PASSPORT", "passport");
    assert_redacted(&["passport"], "护照号：E12345678", "PASSPORT", "passport");
    assert_redacted(
        &["passport"],
        "パスポート番号: TR1234567",
        "PASSPORT",
        "passport",
    );
    for text in [
        "passport office",
        "passport number is required",
        "护照号：ABCDEFGH",
        "passport: AAAAAAAA",
    ] {
        assert_clean(&["passport"], text);
    }
}

#[test]
fn iban_checks_country_length_and_mod_97() {
    assert_redacted(&["iban"], "IBAN DE89370400440532013000", "IBAN", "iban");
    assert_redacted(
        &["iban"],
        "IBAN DE89 3704 0044 0532 0130 00",
        "IBAN",
        "iban",
    );
    assert_redacted(&["iban"], "GB82WEST12345698765432", "IBAN", "iban");
    assert_redacted(&["iban"], "账号DE89370400440532013000", "IBAN", "iban");
    assert_clean(&["iban"], "DE00370400440532013000");
    assert_clean(&["iban"], "ZZ89370400440532013000");
    assert_clean(&["iban"], "xDE89370400440532013000");
}

#[test]
fn birthday_needs_a_label_a_real_date_and_over_a_year_ago() {
    assert_redacted(
        &["birthday"],
        "birthday: 1990-05-20",
        "BIRTHDAY",
        "birthday",
    );
    assert_redacted(
        &["birthday"],
        "出生日期：1988年8月8日",
        "BIRTHDAY",
        "birthday",
    );
    assert_redacted(&["birthday"], "DOB 12/31/1980", "BIRTHDAY", "birthday");
    assert_redacted(&["birthday"], "born on 1991.03.04", "BIRTHDAY", "birthday");

    let today = Local::now().date_naive();
    assert_clean(
        &["birthday"],
        &format!("birthday: {}", today.format("%Y-%m-%d")),
    );
    assert_clean(&["birthday"], "birthday: 2099-01-01");
    assert_clean(&["birthday"], "birthday: 1990-02-30");
    if let Some(exactly_one_year_ago) = today.with_year(today.year() - 1) {
        assert_clean(
            &["birthday"],
            &format!("birthday: {}", exactly_one_year_ago.format("%Y-%m-%d")),
        );
    }
}

#[test]
fn mac_rejects_documentation_and_decimal_lookalikes() {
    assert_redacted(&["mac"], "mac de:ad:be:ef:12:34", "MAC", "mac");
    assert_redacted(&["mac"], "mac 00-1A-2B-3C-4D-5E", "MAC", "mac");
    for text in [
        "00:00:00:00:00:00",
        "ff:ff:ff:ff:ff:ff",
        "00:11:22:33:44:55",
        "aa:bb:cc:dd:ee:ff",
        "01:23:45:67:89:ab",
        "12:34:56:78:90:12",
        "aa:aa:aa:aa:aa:aa",
    ] {
        assert_clean(&["mac"], text);
    }
}

#[test]
fn serial_needs_a_label_separator_and_a_digit() {
    assert_redacted(&["serial"], "Serial No.: AB123456", "SERIAL", "serial");
    assert_redacted(&["serial"], "S/N: X7Y8Z9", "SERIAL", "serial");
    assert_redacted(&["serial"], "序列号：SN-99887766", "SERIAL", "serial");
    for text in [
        "serial port",
        "Serial.println(\"x\")",
        "SN: ABCDEF",
        "SN: AAAAAA",
        "SN: ABC12",
    ] {
        assert_clean(&["serial"], text);
    }
}

#[test]
fn username_paths_and_lines_exclude_placeholders_and_service_users() {
    let preview = assert_redacted(&["username"], "/home/alice", "USERNAME", "username");
    assert!(!preview.redacted.contains("alice"));
    let preview = assert_redacted(
        &["username"],
        r"C:\Users\jane.doe\Documents",
        "USERNAME",
        "username",
    );
    assert!(!preview.redacted.contains("jane.doe"));
    assert_redacted(
        &["username"],
        "username: alice_wonder",
        "USERNAME",
        "username",
    );
    for text in [
        "/home/node",
        "/Users/shared",
        "user: root",
        "username: request.user",
        "user: ${USER}",
        "user: me",
    ] {
        assert_clean(&["username"], text);
    }
}

#[test]
fn hostname_lines_exclude_public_names_addresses_and_code() {
    assert_redacted(
        &["hostname"],
        "hostname: build-server-01",
        "HOSTNAME",
        "hostname",
    );
    assert_redacted(
        &["hostname"],
        "  HostName db.corp.lan",
        "HOSTNAME",
        "hostname",
    );
    for text in [
        "hostname: localhost",
        "hostname: example.com",
        "hostname: 192.168.1.5",
        "hostname: os.hostname",
    ] {
        assert_clean(&["hostname"], text);
    }
}

#[test]
fn bucket_schemes_and_hosts_exclude_examples() {
    assert_redacted(
        &["bucket"],
        "s3://acme-prod-data/key.json",
        "BUCKET",
        "bucket",
    );
    assert_redacted(
        &["bucket"],
        "https://acme-assets.s3.us-west-2.amazonaws.com/logo.png",
        "BUCKET",
        "bucket",
    );
    assert_redacted(
        &["bucket"],
        "gs://analytics-raw-2024/dump",
        "BUCKET",
        "bucket",
    );
    assert_redacted(
        &["bucket"],
        "s3.amazonaws.com/acme-prod-data/key.json",
        "BUCKET",
        "bucket",
    );
    assert_redacted(
        &["bucket"],
        "https://storage.googleapis.com/analytics-raw-2024/dump",
        "BUCKET",
        "bucket",
    );
    assert_redacted(
        &["bucket"],
        "存储s3://acme-prod-data/key.json",
        "BUCKET",
        "bucket",
    );
    for text in [
        "s3://my-bucket",
        "gs://bucket",
        "s3://www",
        "s3://12345",
        "oss://mycontainer",
    ] {
        assert_clean(&["bucket"], text);
    }
}

#[test]
fn personal_builtins_are_off_by_default() {
    let defaults = PrivacySettings::default();
    for id in [
        "phone",
        "id_card",
        "bank_card",
        "ssn",
        "passport",
        "iban",
        "birthday",
        "mac",
        "serial",
        "username",
        "hostname",
        "bucket",
    ] {
        assert!(
            !defaults.rules.builtins.iter().any(|builtin| builtin == id),
            "{id}"
        );
    }
    let text = "13800138000 11010519491231002X 4111111111111111";
    let preview = preview_settings(
        PrivacySettings {
            enabled: true,
            ..PrivacySettings::default()
        },
        text.to_string(),
    )
    .unwrap();
    assert_eq!(preview.redacted, text);
    assert!(preview.detail.hits.is_empty());
}

#[test]
fn phone_actions_use_the_existing_warn_and_block_pipeline() {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.rules.builtins.push("phone".into());
    settings.actions.insert("PHONE".into(), PrivacyAction::Warn);
    let runtime = PrivacyRuntime::new(None, None);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
    let request = runtime.begin("codex", &[], b"{}", None).unwrap().unwrap();
    let text = "call 13912345678 now";
    assert_eq!(request.redact_text(text, false).unwrap(), text);
    let detail = request.detail();
    assert_eq!(detail.warned_values, 1);
    assert_eq!(detail.hits.len(), 1);
    assert_eq!(detail.hits[0].kind, "PHONE");
    assert_eq!(detail.hits[0].action, "warn");
    assert_eq!(detail.hits[0].rule_id, "phone");

    settings
        .actions
        .insert("PHONE".into(), PrivacyAction::Block);
    let runtime = PrivacyRuntime::new(None, None);
    runtime.publish(CompiledPolicy::compile(&settings).unwrap());
    let error = runtime
        .begin("codex", &[], br#"{"input":"call 13912345678 now"}"#, None)
        .err()
        .unwrap();
    assert!(error.contains("kind=PHONE"), "{error}");
    assert!(error.contains("rule=phone"), "{error}");
    assert!(!error.contains("13912345678"), "{error}");
}
