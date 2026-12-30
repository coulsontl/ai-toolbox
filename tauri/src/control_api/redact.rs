//! Credential redaction for every control-plane response.
//!
//! Redaction is deliberately structural-first: provider payloads are JSON, so
//! walking the tree and masking secret-named keys catches `apiKey`,
//! `ANTHROPIC_AUTH_TOKEN`, nested `auth` objects and custom headers without a
//! per-CLI allowlist. TOML/YAML/`.env` payloads are carried as strings and get
//! a second, conservative text pass.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};
use serde_yaml::Value as YamlValue;
use toml_edit::{DocumentMut, Item as TomlItem, Table as TomlTable, Value as TomlValue};

pub const REDACTED: &str = "***";

/// Matches `key = value`, `key: value` and inline table entries for any key
/// that ends in a credential-shaped suffix (`*_api_key`, `*_token`,
/// `*_secret`, `*_password`). The key and separator are captured separately so
/// non-secret lookalikes (`hasApiKey`, `apiKeyEnv`) can be skipped.
static TOML_ENV_SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?im)(["']?)([A-Za-z0-9_.-]*(?:api[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|bearer[_-]?token|client[_-]?secret|password|secret|token))(["']?\s*[=:]\s*)(["']?)([^"'\r\n,}\]\s]+)(["']?)"#,
    )
    .expect("valid TOML/env secret regex")
});

static URL_QUERY_SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)([?&](?:key|api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|token)=)[^&#\s]+"#,
    )
    .expect("valid URL query secret regex")
});

static BEARER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(bearer\s+)([A-Za-z0-9._~+/=-]{8,})").expect("valid bearer regex")
});

/// Matches URL userinfo (`scheme://user:pass@host`) so app settings'
/// proxy/WebDAV/S3 endpoints never echo embedded credentials.
///
/// Userinfo ends at the first `/`, `?` or `#`; letting the match run past those
/// would mask a query value instead, e.g.
/// `https://dav.example.test?email=user@example.com` must stay untouched.
static URL_USERINFO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)([^/@?#\s]+)@").expect("valid URL userinfo regex")
});

/// Declarative plugin option ids use a short lowercase slug, which can exceed
/// the generic `*key` credential-length heuristic (20 characters) without being
/// a secret.
static DECLARATIVE_OPTION_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[a-z0-9][a-z0-9_-]{0,63}$").expect("valid declarative option key regex")
});

/// Whether an object is a plugin-declared option descriptor
/// (`{ key, label|labels, default|description|descriptions|confirm, ... }`).
///
/// Only this exact structural shape keeps its `key` readable; the slug guard
/// prevents opaque credential-looking ids from escaping redaction.
fn is_declarative_option_object(object: &Map<String, Value>) -> bool {
    let Some(key) = object.get("key").and_then(Value::as_str) else {
        return false;
    };
    if !DECLARATIVE_OPTION_KEY_RE.is_match(key) {
        return false;
    }
    let has_label = object
        .get("label")
        .is_some_and(|value| !value.is_null())
        || object
            .get("labels")
            .is_some_and(|value| !value.is_null());
    let has_metadata = ["default", "description", "descriptions", "confirm"]
        .iter()
        .any(|field| object.get(*field).is_some_and(|value| !value.is_null()));
    has_label && has_metadata
}

fn is_declarative_option_key_field(object: &Map<String, Value>, key: &str) -> bool {
    key == "key" && is_declarative_option_object(object)
}

/// Masks secret-looking values inside a JSON tree in place.
pub fn redact_value(value: &mut Value) {
    match value {
        Value::Object(object) => redact_object(object),
        Value::Array(items) => {
            for item in items {
                redact_value(item);
            }
        }
        Value::String(text) => {
            if text.len() <= 8 * 1024 * 1024 {
                *text = redact_text(text);
            }
        }
        _ => {}
    }
}

/// Whether a JSON key/value pair is the `savedSecrets` presence-flag map of a
/// `ScheduledTaskView` (`{ "cookie": true, "token": true }`).
///
/// The values are booleans that tell the UI which secret keys are stored, not
/// credentials themselves. A map holding anything other than booleans keeps
/// the normal redaction path so a leaked string can never hide behind a flag.
fn is_saved_secrets_flag_map(key: &str, value: &Value) -> bool {
    if key != "savedSecrets" {
        return false;
    }
    value
        .as_object()
        .is_some_and(|map| map.values().all(|entry| matches!(entry, Value::Bool(_))))
}

fn redact_object(object: &mut Map<String, Value>) {
    let declare_option_object = is_declarative_option_object(object);
    for (key, value) in object.iter_mut() {
        if declare_option_object && key == "key" {
            // `options[].key` is a declarative slug, not a credential.
            continue;
        }
        if is_saved_secrets_flag_map(key, value) {
            // Presence flags stay booleans; the secret values never live here.
            continue;
        }
        if is_secret_key(key, value) {
            if value
                .as_str()
                .is_some_and(crate::plugins::channel_usage::types::is_placeholder_template_value)
            {
                continue;
            }
            redact_secret_value(value);
            continue;
        }
        redact_value(value);
    }
}

/// Whether `value` is an array holding at least one string.
///
/// `keys` / `tokens` name credential lists when they hold strings; a number
/// such as `tokens: 42`, an empty array or an array of plain numbers stays
/// readable, while a mixed array is still masked so no secret slips through
/// on a type mismatch.
fn holds_string_secrets(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().any(Value::is_string))
}

/// Masks a secret-named value. A string array keeps its shape and length so
/// `options.channels.exa.keys` still reports how many keys are configured
/// while every element becomes `***`; any other value collapses to one `***`.
fn redact_secret_value(value: &mut Value) {
    if let Value::Array(items) = value {
        if items.iter().all(Value::is_string) {
            for item in items.iter_mut() {
                *item = Value::String(REDACTED.to_string());
            }
            return;
        }
    }
    *value = Value::String(REDACTED.to_string());
}

/// Normalizes a JSON key or header name for credential matching.
fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|ch| !matches!(ch, '_' | '-' | ' ' | '.'))
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Whether a JSON key/value pair must be fully masked.
fn is_secret_key(key: &str, value: &Value) -> bool {
    let normalized = normalize_key(key);

    // Masked previews, counts and strategy names are metadata the desktop UI
    // needs; `apiKeys` / `disabledApiKeys` themselves are the credentials.
    if normalized.is_empty()
        || normalized == "hasapikey"
        || normalized == "hasoverrideapikey"
        || normalized == "hasaccesstoken"
        || normalized == "requiresaccesstoken"
        // Task notification channel views reduce stored credentials to
        // boolean presence flags; they are metadata, not secrets.
        || normalized == "hassecret"
        || normalized == "hasbottoken"
        || normalized == "hasdevicekey"
        || normalized == "apikeyenv"
        || normalized.ends_with("apikeyenv")
        || normalized == "apikeypreview"
        || normalized == "apikeypreviews"
        || normalized == "disabledapikeypreviews"
        || normalized == "keycount"
        || normalized == "disabledkeycount"
        || normalized == "keystrategy"
        // Search source identifiers (`<pluginId>:<searchId>`) can exceed the
        // generic `*key` length heuristic; they are names, not credentials.
        || normalized == "sourcekey"
        // Model-router sticky-session views expose session/account identifiers
        // that the management UI uses to target rebind/delete actions; they
        // are display metadata, not credentials.
        || normalized == "sessionkey"
        || normalized == "accountkey"
    {
        return false;
    }

    // Usage counters and model metadata legitimately contain "token".
    if matches!(
        normalized.as_str(),
        "inputtokens"
            | "outputtokens"
            | "totaltokens"
            | "cachereadtokens"
            | "cachecreationtokens"
            | "cachedtokens"
            | "maxtokens"
            | "maxoutputtokens"
            | "maxinputtokens"
            | "tokenlimit"
            | "tokencount"
            | "tokengroup"
            | "service_tier"
    ) {
        return false;
    }

    // Credential collections stored as a list of keys/tokens. `keys` and
    // `tokens` are only secrets when they hold a non-empty string array
    // (plugins such as builtin:search-x store `channels.<id>.keys: [...]`),
    // while plain `tokens: 42` remains a usage counter.
    if matches!(
        normalized.as_str(),
        "keys" | "tokens" | "apikeys" | "disabledapikeys"
    ) && holds_string_secrets(value)
    {
        return true;
    }

    if matches!(
        normalized.as_str(),
        "apikey"
            | "apikeys"
            | "authtoken"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "bearertoken"
            | "experimentalbearertoken"
            | "clientsecret"
            | "password"
            | "secret"
            // App settings store S3/WebDAV credentials under these names; a
            // short access key would otherwise survive the `*key` length
            // heuristic below.
            | "accesskey"
            | "secretkey"
            // Bark notification device keys can be shorter than the generic
            // `*key` credential-length heuristic.
            | "devicekey"
            | "authorization"
            | "cookie"
            | "setcookie"
            | "credential"
            | "credentials"
            | "sessiontoken"
    ) {
        return true;
    }

    if normalized.ends_with("apikey")
        || normalized.ends_with("apikeys")
        || normalized.ends_with("secret")
    {
        return true;
    }

    if normalized.ends_with("token") {
        return true;
    }

    // A bare `key`/`longKey` is common in plugin/provider payloads. Provider
    // ids are short human slugs; real credentials are long opaque strings.
    if normalized.ends_with("key") {
        return value
            .as_str()
            .map(|text| text.len() >= 20 && !text.chars().any(char::is_whitespace))
            .unwrap_or(false);
    }

    false
}

/// Whether an HTTP header name carries a credential.
///
/// Used when returning custom-channel `headerOverrides`: a `set` row may embed
/// a token under any common auth spelling, not only `apiKey`-shaped keys.
pub(crate) fn is_secret_header_name(name: &str) -> bool {
    let normalized = normalize_key(name);
    if normalized.is_empty() {
        return false;
    }
    // Covers the regular credential suffixes plus headers `is_secret_key`
    // does not recognize (`proxy-authorization`, `x-key`).
    matches!(
        normalized.as_str(),
        "authorization"
            | "proxyauthorization"
            | "xapikey"
            | "apikey"
            | "xgoogapikey"
            | "xauthtoken"
            | "authtoken"
            | "cookie"
            | "setcookie"
    ) || (normalized.ends_with("key") && normalized != "idempotencykey")
        || is_secret_key(name, &Value::Null)
}

/// Masks credential-shaped header values inside serialized header-override
/// rows (`set` rows on secret-named headers become `***`; unused `value` text
/// on non-`set` rows is cleared).
pub(crate) fn mask_secret_header_overrides(value: &mut Value) {
    let Some(rows) = value.as_array_mut() else {
        return;
    };
    for row in rows {
        let Some(object) = row.as_object_mut() else {
            continue;
        };
        let is_set = object
            .get("op")
            .and_then(Value::as_str)
            .is_some_and(|op| op.trim().eq_ignore_ascii_case("set"));
        let secret_name = object
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(is_secret_header_name);
        if is_set && secret_name {
            object.insert("value".to_string(), Value::String(REDACTED.to_string()));
        } else if !is_set {
            // Non-`set` ops (`delete`/`rename`/`copy`) never use `value`; clear
            // any stale string so legacy records cannot echo unused text.
            if object.get("value").is_some() {
                object.insert("value".to_string(), Value::String(String::new()));
            }
        }
    }
}

/// Redacts obvious secret assignments inside a textual config blob.
///
/// JSON, TOML and YAML are handled structurally first so keys stored in an
/// inline table (`http_headers = { "x-api-key" = "..." }`), a bare YAML
/// `token:` or a nested object are covered even without a regex-friendly
/// spelling. Plain text falls back to the assignment/bearer/URL regexes.
pub fn redact_text(text: &str) -> String {
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(mut value) = serde_json::from_str::<Value>(text) {
            redact_value(&mut value);
            return serde_json::to_string(&value).unwrap_or_else(|_| text.to_string());
        }
    }
    if let Some(redacted) = redact_toml_text(text) {
        return mask_url_userinfo(&redacted);
    }
    // YAML parses almost any prose containing `key: value` as a one-line
    // mapping. Feeding an error message through it mangles the sentence and
    // can even hide a credential inside the quoted key. Only treat input as
    // YAML when every meaningful line starts with a config-shaped key.
    if looks_like_yaml_mapping(text) {
        if let Some(redacted) = redact_yaml_text(text) {
            return mask_url_userinfo(&redacted);
        }
    }

    let text = TOML_ENV_SECRET_RE.replace_all(text, |caps: &regex::Captures<'_>| {
        let key = caps[2]
            .chars()
            .filter(|ch| !matches!(ch, '_' | '-' | '.' | ' '))
            .collect::<String>()
            .to_ascii_lowercase();
        if key == "hasapikey" || key.ends_with("apikeyenv") {
            return caps[0].to_string();
        }
        let value = &caps[5];
        // Usage-query templates keep `{{apiKey}}` / `{{accessToken}}`
        // placeholders readable; the value group stops before the closing
        // braces, so inspect the remainder of the source text as well.
        let value_end = caps.get(5).map_or(0, |matched| matched.end());
        let placeholder = value.starts_with("{{")
            && text
                .get(value_end..)
                .is_some_and(|rest| rest.starts_with("}}"));
        if placeholder || value.chars().all(|ch| ch.is_ascii_digit()) {
            return caps[0].to_string();
        }
        format!(
            "{}{}{}{}{}{}",
            &caps[1], &caps[2], &caps[3], &caps[4], REDACTED, &caps[6]
        )
    });
    let text = BEARER_RE.replace_all(&text, |caps: &regex::Captures<'_>| {
        format!("{}{}", &caps[1], REDACTED)
    });
    let text = mask_url_userinfo(&text);
    URL_QUERY_SECRET_RE
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            let matched = &caps[0];
            let value = &matched[caps[1].len()..];
            // Usage-query templates keep `{{apiKey}}` / `{{accessToken}}`
            // placeholders readable; they are not credentials.
            if value.starts_with("{{") && value.ends_with("}}") {
                return matched.to_string();
            }
            format!("{}{}", &caps[1], REDACTED)
        })
        .into_owned()
}

/// Masks URL userinfo while keeping the scheme and host readable.
fn mask_url_userinfo(text: &str) -> String {
    URL_USERINFO_RE
        .replace_all(text, |caps: &regex::Captures<'_>| {
            format!("{}{}@", &caps[1], REDACTED)
        })
        .into_owned()
}

/// Structured TOML redaction. Returns `None` when the text is not TOML or
/// contains no credential-shaped value (so untouched configs keep their exact
/// formatting and comments).
fn redact_toml_text(text: &str) -> Option<String> {
    let mut document = text.parse::<DocumentMut>().ok()?;
    if !redact_toml_table(document.as_table_mut()) {
        return None;
    }
    Some(document.to_string())
}

fn redact_toml_table(table: &mut TomlTable) -> bool {
    let keys = table.iter().map(|(key, _)| key.to_string()).collect::<Vec<_>>();
    let mut changed = false;
    for key in keys {
        let Some(item) = table.get_mut(&key) else {
            continue;
        };
        changed |= redact_toml_item(&key, item);
    }
    changed
}

fn redact_toml_item(key: &str, item: &mut TomlItem) -> bool {
    if is_secret_key(key, &Value::Null) {
        *item = TomlItem::Value(TomlValue::from(REDACTED));
        return true;
    }
    match item {
        TomlItem::Table(table) => redact_toml_table(table),
        TomlItem::ArrayOfTables(tables) => {
            let mut changed = false;
            for table in tables.iter_mut() {
                changed |= redact_toml_table(table);
            }
            changed
        }
        TomlItem::Value(value) => redact_toml_value(key, value),
        TomlItem::None => false,
    }
}

fn redact_toml_value(key: &str, value: &mut TomlValue) -> bool {
    match value {
        TomlValue::String(text) => {
            if is_secret_key(key, &Value::String(text.value().to_string())) {
                *value = TomlValue::from(REDACTED);
                true
            } else {
                false
            }
        }
        TomlValue::InlineTable(table) => {
            let keys = table.iter().map(|(key, _)| key.to_string()).collect::<Vec<_>>();
            let mut changed = false;
            for key in keys {
                if let Some(value) = table.get_mut(&key) {
                    changed |= redact_toml_value(&key, value);
                }
            }
            changed
        }
        TomlValue::Array(array) => {
            let mut changed = false;
            for value in array.iter_mut() {
                changed |= redact_toml_value("", value);
            }
            changed
        }
        _ => false,
    }
}

/// Whether the text plausibly is a YAML mapping/sequence document rather than
/// prose that happens to contain a colon.
fn looks_like_yaml_mapping(text: &str) -> bool {
    let mut saw_key = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('-') {
            continue;
        }
        let Some((key, _)) = trimmed.split_once(':') else {
            return false;
        };
        let key = key.trim().trim_matches('"').trim_matches('\'');
        if key.is_empty()
            || !key
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/'))
        {
            return false;
        }
        saw_key = true;
    }
    saw_key
}

/// Structured YAML redaction; same no-change shortcut as TOML.
fn redact_yaml_text(text: &str) -> Option<String> {
    let mut value = serde_yaml::from_str::<YamlValue>(text).ok()?;
    if !matches!(value, YamlValue::Mapping(_) | YamlValue::Sequence(_)) {
        return None;
    }
    if !redact_yaml_value(&mut value) {
        return None;
    }
    serde_yaml::to_string(&value).ok()
}

fn redact_yaml_value(value: &mut YamlValue) -> bool {
    match value {
        YamlValue::Mapping(mapping) => {
            let keys = mapping.keys().cloned().collect::<Vec<_>>();
            let mut changed = false;
            for key in keys {
                let Some(current) = mapping.get_mut(&key) else {
                    continue;
                };
                let key_name = key.as_str().unwrap_or_default();
                let secret_value = matches!(current, YamlValue::String(_))
                    && is_secret_key(key_name, &yaml_scalar_as_json(current));
                if secret_value {
                    *current = YamlValue::String(REDACTED.to_string());
                    changed = true;
                } else {
                    changed |= redact_yaml_value(current);
                }
            }
            changed
        }
        YamlValue::Sequence(items) => {
            let mut changed = false;
            for item in items.iter_mut() {
                changed |= redact_yaml_value(item);
            }
            changed
        }
        _ => false,
    }
}

fn yaml_scalar_as_json(value: &YamlValue) -> Value {
    match value {
        YamlValue::String(text) => Value::String(text.clone()),
        YamlValue::Bool(flag) => Value::Bool(*flag),
        YamlValue::Number(number) => {
            serde_json::to_value(number).unwrap_or(Value::Null)
        }
        _ => Value::Null,
    }
}

/// True when any string inside the tree is a redaction placeholder.
pub fn contains_redacted(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains(REDACTED),
        Value::Array(items) => items.iter().any(contains_redacted),
        Value::Object(map) => map.values().any(contains_redacted),
        _ => false,
    }
}

/// Removes redaction placeholders from a patch tree.
///
/// A masked scalar means "keep the stored value", and an array made up only of
/// masks keeps it too (a GET -> PATCH round trip of a masked `keys` list). A
/// masked array element in a mixed list has no stored counterpart to point at,
/// so it is dropped instead of being written through. Objects are rebuilt
/// without their masked members so the remaining sibling fields still apply.
fn drop_redacted(value: Value) -> Option<Value> {
    match value {
        Value::String(text) if text.contains(REDACTED) => None,
        Value::Array(items) => {
            let had_masked = items.iter().any(contains_redacted);
            let kept: Vec<Value> = items.into_iter().filter_map(drop_redacted).collect();
            // A list made up only of masks (for example a masked `keys` /
            // `tokens` array echoed back) keeps the stored value; an
            // explicitly empty array still replaces it.
            if had_masked && kept.is_empty() {
                None
            } else {
                Some(Value::Array(kept))
            }
        }
        Value::Object(map) => Some(Value::Object(
            map.into_iter()
                .filter_map(|(key, value)| drop_redacted(value).map(|value| (key, value)))
                .collect(),
        )),
        other => Some(other),
    }
}

/// Parses a JSON string and redacts it, returning the tree. Non-JSON strings
/// stay strings and go through the text pass.
pub fn redact_json_string(raw: &str) -> Value {
    match serde_json::from_str::<Value>(raw) {
        Ok(mut value) => {
            redact_value(&mut value);
            value
        }
        Err(_) => Value::String(redact_text(raw)),
    }
}

/// True when the tree contains any non-empty credential-shaped value.
///
/// Call this *before* redaction; it powers `hasApiKey` in provider DTOs.
pub fn has_secret_value(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, value)| {
            let non_empty = match value {
                Value::Null => false,
                Value::String(text) => !text.trim().is_empty(),
                _ => true,
            };
            (!is_declarative_option_key_field(object, key) && is_secret_key(key, value) && non_empty)
                || (!matches!(value, Value::String(_)) && has_secret_value(value))
        }),
        Value::Array(items) => items
            .iter()
            .any(|item| !matches!(item, Value::String(_)) && has_secret_value(item)),
        _ => false,
    }
}

/// Whether a value is one of our redaction placeholders.
pub fn is_redacted_value(value: &Value) -> bool {
    value
        .as_str()
        .map(|text| text == REDACTED || text.contains("***"))
        .unwrap_or(false)
}

/// Deep-merges a PATCH into an existing JSON object, preserving secrets that
/// the caller did not (or could not) supply.
///
/// Arrays replace wholesale; objects merge recursively; missing keys keep the
/// stored value. A redaction placeholder in the patch means "keep the stored
/// secret", so a `GET` -> edit -> `PATCH` round trip cannot write `***` into a
/// live config.
pub fn merge_patch_preserving_secrets(existing: &mut Value, patch: Value) {
    match (existing, patch) {
        (Value::Object(existing_map), Value::Object(patch_map)) => {
            for (key, patch_value) in patch_map {
                // `null` on a secret key means "keep the stored credential";
                // `***` anywhere means the caller only echoed a masked read.
                // Neither may reach a real config, including brand-new keys.
                let keep_stored_secret = patch_value.is_null()
                    && existing_map
                        .get(&key)
                        .map(|value| is_secret_key(&key, value))
                        .unwrap_or(false);
                if keep_stored_secret {
                    continue;
                }
                let Some(patch_value) = drop_redacted(patch_value) else {
                    continue;
                };
                if patch_value.is_object() {
                    if let Some(existing_value) = existing_map.get_mut(&key) {
                        merge_patch_preserving_secrets(existing_value, patch_value);
                        continue;
                    }
                }
                existing_map.insert(key, patch_value);
            }
        }
        (existing_slot, patch_value) => {
            if let Some(patch_value) = drop_redacted(patch_value) {
                *existing_slot = patch_value;
            }
        }
    }
}

/// Redacts every secret-looking key in a provider object while recording
/// whether one existed.
pub fn redact_provider_payload(value: &mut Value) -> bool {
    let had_secret = has_secret_value(value);
    redact_value(value);
    had_secret
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn masks_common_credential_keys_and_keeps_usage_counters() {
        let mut value = json!({
            "name": "demo",
            "settingsConfig": {
                "env": {
                    "ANTHROPIC_AUTH_TOKEN": "sk-secret-value",
                    "ANTHROPIC_API_KEY": "sk-legacy",
                    "ANTHROPIC_BASE_URL": "https://example.test"
                }
            },
            "auth": {"OPENAI_API_KEY": "sk-codex", "auth_mode": "apikey"},
            "apiKey": "sk-direct",
            "apiKeyEnv": "MY_KEY_REF",
            "tokens": 42,
            "input_tokens": 10,
            "max_tokens": 2048,
            "totalTokens": 52,
            "key": "short-provider-key",
            "longKey": "abcdefghijklmnopqrstuvwxyz0123456789",
            "nested": [{"password": "hunter2"}, {"value": "visible"}]
        });
        redact_value(&mut value);
        assert_eq!(
            value["settingsConfig"]["env"]["ANTHROPIC_AUTH_TOKEN"],
            REDACTED
        );
        assert_eq!(
            value["settingsConfig"]["env"]["ANTHROPIC_API_KEY"],
            REDACTED
        );
        assert_eq!(
            value["settingsConfig"]["env"]["ANTHROPIC_BASE_URL"],
            "https://example.test"
        );
        assert_eq!(value["auth"]["OPENAI_API_KEY"], REDACTED);
        assert_eq!(value["auth"]["auth_mode"], "apikey");
        assert_eq!(value["apiKey"], REDACTED);
        assert_eq!(value["apiKeyEnv"], "MY_KEY_REF");
        assert_eq!(value["tokens"], 42);
        assert_eq!(value["input_tokens"], 10);
        assert_eq!(value["max_tokens"], 2048);
        assert_eq!(value["totalTokens"], 52);
        assert_eq!(value["key"], "short-provider-key");
        assert_eq!(value["longKey"], REDACTED);
        assert_eq!(value["nested"][0]["password"], REDACTED);
        assert_eq!(value["nested"][1]["value"], "visible");
    }

    #[test]
    fn redacts_text_configs_and_urls() {
        let text = "model = \"gpt\"\nexperimental_bearer_token = \"sk-abc\"\nAPI_KEY=sk-def\nhttps://x.test/v1?key=sk-ghi&model=a\nAuthorization: Bearer sk-jklmnop";
        let redacted = redact_text(text);
        assert!(!redacted.contains("sk-abc"));
        assert!(!redacted.contains("sk-def"));
        assert!(!redacted.contains("sk-ghi"));
        assert!(!redacted.contains("sk-jklmnop"));
        assert!(redacted.contains("model = \"gpt\""));
        assert!(redacted.contains("model=a"));
    }

    #[test]
    fn url_userinfo_is_masked_in_text_and_json() {
        assert_eq!(
            redact_text("proxy=http://alice:s3cret@proxy.test:8080"),
            "proxy=http://***@proxy.test:8080"
        );
        assert_eq!(
            redact_text("https://bob:hunter2@dav.example.test/remote"),
            "https://***@dav.example.test/remote"
        );
        // Plain hosts and bare email addresses keep their shape.
        assert_eq!(
            redact_text("https://example.test/v1"),
            "https://example.test/v1"
        );
        assert_eq!(redact_text("dev@example.test"), "dev@example.test");
        // `@` in a query value is not userinfo: only the first `/`, `?` or `#`
        // ends the authority, so these must not be masked.
        assert_eq!(
            redact_text("https://dav.e2e.test?email=user@example.com"),
            "https://dav.e2e.test?email=user@example.com"
        );
        assert_eq!(
            redact_text("https://dav.e2e.test/remote#note=user@example.com"),
            "https://dav.e2e.test/remote#note=user@example.com"
        );
        // Real userinfo before the path/query boundary is still masked, and the
        // query after it is left readable.
        assert_eq!(
            redact_text("https://dav-user:dav-pass@dav.example.test/remote?email=user@example.com"),
            "https://***@dav.example.test/remote?email=user@example.com"
        );

        let mut value = json!({
            "proxy_url": "http://alice:s3cret@proxy.test:8080",
            "webdav": {
                "url": "https://bob:hunter2@dav.example.test/remote",
                "host_label": "https://dav.e2e.test?email=user@example.com"
            },
            "s3": {
                "access_key": "AKIAEXAMPLE",
                "secret_key": "short-s3-secret",
                "endpoint_url": "https://minio-user:minio-pass@minio.example.test"
            }
        });
        redact_value(&mut value);
        assert_eq!(value["proxy_url"], "http://***@proxy.test:8080");
        assert_eq!(
            value["webdav"]["url"],
            "https://***@dav.example.test/remote"
        );
        // S3 credentials are masked by key name even when shorter than 20
        // characters, which the generic `*key` heuristic would keep visible.
        assert_eq!(value["s3"]["access_key"], REDACTED);
        assert_eq!(value["s3"]["secret_key"], REDACTED);
        assert_eq!(
            value["s3"]["endpoint_url"],
            "https://***@minio.example.test"
        );
        // An `@` inside a query value is data, not userinfo.
        assert_eq!(
            value["webdav"]["host_label"],
            "https://dav.e2e.test?email=user@example.com"
        );
        let text = value.to_string();
        for secret in ["s3cret", "hunter2", "AKIAEXAMPLE", "short-s3-secret", "minio-pass"] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }
    }

    #[test]
    fn patch_merge_preserves_redacted_secrets_but_applies_plain_fields() {
        let mut existing = json!({
            "name": "old",
            "apiKey": "sk-real",
            "settingsConfig": {"env": {"ANTHROPIC_AUTH_TOKEN": "sk-real", "ANTHROPIC_MODEL": "old"}}
        });
        merge_patch_preserving_secrets(
            &mut existing,
            json!({
                "name": "new",
                "apiKey": REDACTED,
                "settingsConfig": {"env": {"ANTHROPIC_AUTH_TOKEN": REDACTED, "ANTHROPIC_MODEL": "new"}}
            }),
        );
        assert_eq!(existing["name"], "new");
        assert_eq!(existing["apiKey"], "sk-real");
        assert_eq!(
            existing["settingsConfig"]["env"]["ANTHROPIC_AUTH_TOKEN"],
            "sk-real"
        );
        assert_eq!(existing["settingsConfig"]["env"]["ANTHROPIC_MODEL"], "new");
    }

    #[test]
    fn has_secret_value_ignores_plain_metadata() {
        assert!(!has_secret_value(&json!({"name": "x", "apiKeyEnv": "REF"})));
        assert!(has_secret_value(&json!({"apiKey": "sk-x"})));
        assert!(has_secret_value(&json!({"auth": {"API_KEY": "sk-x"}})));
    }

    #[test]
    fn json_string_redaction_keeps_the_tree_shape() {
        let value = redact_json_string(r#"{"env":{"GEMINI_API_KEY":"abc","MODEL":"flash"}}"#);
        assert_eq!(value["env"]["GEMINI_API_KEY"], REDACTED);
        assert_eq!(value["env"]["MODEL"], "flash");

        let raw_toml = redact_json_string("api_key = \"secret\"\nmodel = \"m\"");
        assert_eq!(raw_toml.as_str().unwrap().contains("secret"), false);
        assert!(raw_toml.as_str().unwrap().contains("model = \"m\""));
    }

    #[test]
    fn toml_redaction_is_structural_for_tables_inline_tables_and_arrays() {
        let text = concat!(
            "model = \"gpt-5\"\n",
            "api_key = \"sk-top\"\n",
            "[http_headers]\n",
            "\"x-api-key\" = \"sk-header\"\n",
            "authorization = \"Bearer sk-bearer\"\n",
            "[providers.acme]\n",
            "password = \"hunter2\"\n",
            "inline = { token = \"sk-inline\", model = \"keep-me\" }\n",
            "[[accounts]]\n",
            "client_secret = \"sk-array\"\n",
            "name = \"primary\"\n",
        );
        let redacted = redact_text(text);
        for secret in [
            "sk-top",
            "sk-header",
            "sk-bearer",
            "hunter2",
            "sk-inline",
            "sk-array",
        ] {
            assert!(
                !redacted.contains(secret),
                "'{secret}' leaked in:\n{redacted}"
            );
        }
        assert!(redacted.contains("model = \"gpt-5\""));
        assert!(redacted.contains("model = \"keep-me\""));
        assert!(redacted.contains("name = \"primary\""));
    }

    #[test]
    fn yaml_redaction_handles_bare_keys_and_nested_mappings() {
        let text = concat!(
            "model: gpt-5\n",
            "token: sk-bare\n",
            "providers:\n",
            "  acme:\n",
            "    api_key: sk-nested\n",
            "    headers:\n",
            "      X-Custom-Secret: sk-header\n",
            "    name: keep\n",
        );
        let redacted = redact_text(text);
        for secret in ["sk-bare", "sk-nested", "sk-header"] {
            assert!(
                !redacted.contains(secret),
                "'{secret}' leaked in:\n{redacted}"
            );
        }
        assert!(redacted.contains("model: gpt-5"));
        assert!(redacted.contains("name: keep"));
    }

    #[test]
    fn arbitrary_secret_suffixes_are_redacted_in_plain_text() {
        let text = "OPENROUTER_API_KEY=sk-or\nmy_service_token: tok-1\nDB_PASSWORD=pw\nbackup_secret=sec-987";
        let redacted = redact_text(text);
        for secret in ["sk-or", "tok-1", "pw", "sec-987"] {
            assert!(!redacted.contains(secret), "'{secret}' leaked: {redacted}");
        }
    }

    #[test]
    fn masked_values_are_detected_recursively() {
        assert!(contains_redacted(&json!({"a": {"b": "***"}})));
        assert!(contains_redacted(&json!([{"a": "***"}])));
        assert!(!contains_redacted(&json!({"a": "value"})));
    }

    #[test]
    fn config_patch_rejects_the_same_mask_marker() {
        assert_eq!(crate::coding::config_patch::MASK, REDACTED);
    }

    #[test]
    fn api_key_arrays_are_masked_but_previews_and_counts_survive() {
        let mut value = json!({
            "id": "custom-1",
            "apiKeys": ["sk-first-0001", "sk-second-0002"],
            "disabledApiKeys": ["sk-second-0002"],
            "apiKeyPreview": "sk-f...0001",
            "apiKeyPreviews": ["sk-f...0001", "sk-s...0002"],
            "disabledApiKeyPreviews": ["sk-s...0002"],
            "keyCount": 2,
            "disabledKeyCount": 1,
            "keyStrategy": "round_robin",
            "hasApiKey": true,
            "apiKeyEnv": "DEMO_KEY_REF",
        });

        redact_value(&mut value);

        assert_eq!(value["apiKeys"], json!(["***", "***"]));
        assert_eq!(value["disabledApiKeys"], json!(["***"]));
        assert_eq!(value["apiKeyPreview"], "sk-f...0001");
        assert_eq!(
            value["apiKeyPreviews"],
            json!(["sk-f...0001", "sk-s...0002"])
        );
        assert_eq!(value["disabledApiKeyPreviews"], json!(["sk-s...0002"]));
        assert_eq!(value["keyCount"], 2);
        assert_eq!(value["disabledKeyCount"], 1);
        assert_eq!(value["keyStrategy"], "round_robin");
        assert_eq!(value["hasApiKey"], true);
        assert_eq!(value["apiKeyEnv"], "DEMO_KEY_REF");
    }

    #[test]
    fn usage_query_metadata_survives_redaction_and_placeholders_stay_readable() {
        let mut value = json!({
            "usageQuery": {
                "hasOverrideApiKey": true,
                "hasAccessToken": true,
                "overrideApiKeyPreview": "sk-u...9999",
                "accessTokenPreview": "tok-...8888",
                "baseUrl": "https://relay-user:relay-pass@relay.example.com",
                "pathConfig": {
                    "url": "{{baseUrl}}/usage?key={{apiKey}}&token={{accessToken}}&api_key=real-secret",
                    "headers": {
                        "Authorization": "Bearer sk-header-secret-1234",
                        "X-Trace": "visible"
                    }
                }
            },
            "requiresAccessToken": true,
        });

        redact_value(&mut value);

        let usage_query = &value["usageQuery"];
        assert_eq!(usage_query["hasOverrideApiKey"], true);
        assert_eq!(usage_query["hasAccessToken"], true);
        assert_eq!(usage_query["overrideApiKeyPreview"], "sk-u...9999");
        assert_eq!(usage_query["accessTokenPreview"], "tok-...8888");
        assert_eq!(usage_query["baseUrl"], "https://***@relay.example.com");
        assert_eq!(
            usage_query["pathConfig"]["url"],
            "{{baseUrl}}/usage?key={{apiKey}}&token={{accessToken}}&api_key=***"
        );
        assert_eq!(usage_query["pathConfig"]["headers"]["Authorization"], REDACTED);
        assert_eq!(usage_query["pathConfig"]["headers"]["X-Trace"], "visible");
        assert_eq!(value["requiresAccessToken"], true);
        let text = value.to_string();
        for secret in [
            "relay-user",
            "relay-pass",
            "sk-header-secret-1234",
            "real-secret",
        ] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }
    }

    #[test]
    fn api_key_view_metadata_survives_redaction_while_the_secret_is_masked() {
        let mut value = json!({
            "id": "key-1",
            "apiKeyId": "key-1",
            "authEnabled": true,
            "keyPrefix": "sk-atb-",
            "keyLast4": "abcd",
            "keyPreview": "sk-atb-••••••••abcd",
            "secretKey": "sk-atb-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcd",
            "allowedChannelIds": ["channel-a"],
        });

        redact_value(&mut value);

        // Metadata the desktop and CLI render must stay readable.
        assert_eq!(value["id"], "key-1");
        assert_eq!(value["apiKeyId"], "key-1");
        assert_eq!(value["authEnabled"], true);
        assert_eq!(value["keyPrefix"], "sk-atb-");
        assert_eq!(value["keyLast4"], "abcd");
        assert_eq!(value["keyPreview"], "sk-atb-••••••••abcd");
        assert_eq!(value["allowedChannelIds"][0], "channel-a");
        // The plaintext secret is still a credential and gets masked.
        assert_eq!(value["secretKey"], REDACTED);
        assert!(!value
            .to_string()
            .contains("AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"));
    }

    #[test]
    fn declarative_option_keys_survive_redaction_while_real_keys_stay_masked() {
        let mut value = json!({
            "options": [
                {
                    "key": "site-pat-today-spend",
                    "label": "Today spend",
                    "default": false
                },
                {
                    "key": "another-long-option-key-identifier",
                    "labels": { "zh": "另一个选项" },
                    "description": "details"
                },
                {
                    "key": "third-long-option-key-value",
                    "label": "Third",
                    "confirm": "Are you sure?"
                },
                // Not a declarative option (missing label/description/default):
                // the long `key` stays a credential candidate.
                {
                    "key": "third-long-option-key-value-credential",
                    "value": "x"
                },
                // Uppercase slug fails the option-key guard and stays masked.
                {
                    "key": "UPPERCASE_SECRET_KEY_12345",
                    "label": "Looks like an option",
                    "default": true
                }
            ],
            "longKey": "abcdefghijklmnopqrstuvwxyz0123456789",
            "apiKey": "sk-secret",
            "secret": "top-secret"
        });

        redact_value(&mut value);

        assert_eq!(value["options"][0]["key"], "site-pat-today-spend");
        assert_eq!(value["options"][0]["label"], "Today spend");
        assert_eq!(value["options"][0]["default"], false);
        assert_eq!(value["options"][1]["key"], "another-long-option-key-identifier");
        assert_eq!(value["options"][2]["key"], "third-long-option-key-value");
        assert_eq!(
            value["options"][3]["key"],
            REDACTED,
            "non-option long keys must still be masked"
        );
        assert_eq!(value["options"][4]["key"], REDACTED);
        assert_eq!(value["longKey"], REDACTED);
        assert_eq!(value["apiKey"], REDACTED);
        assert_eq!(value["secret"], REDACTED);
        let text = value.to_string();
        for secret in [
            "abcdefghijklmnopqrstuvwxyz0123456789",
            "sk-secret",
            "top-secret",
            "UPPERCASE_SECRET_KEY_12345",
        ] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }
    }

    #[test]
    fn declarative_option_objects_do_not_report_a_secret() {
        let options = json!({
            "options": [
                { "key": "site-pat-today-spend", "label": "Today spend", "default": false }
            ]
        });
        assert!(!has_secret_value(&options));
        let with_secret = json!({
            "options": [
                { "key": "site-pat-today-spend", "label": "Today spend", "default": false }
            ],
            "apiKey": "sk-real"
        });
        assert!(has_secret_value(&with_secret));
    }

    #[test]
    fn source_key_identifiers_survive_redaction_while_other_long_keys_stay_masked() {
        let source_key = "builtin:search-x:firecrawl";
        let mut value = json!({
            "searchConfig": {
                "sources": [
                    { "sourceKey": source_key, "enabled": true }
                ]
            },
            "sourceKey": source_key,
            "secretKey": "sk-atb-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcd",
            "customKey": "custom-abcdefghijklmnopqrstuvwxyz0123456789",
            "longKey": "abcdefghijklmnopqrstuvwxyz0123456789",
        });

        redact_value(&mut value);

        assert_eq!(value["sourceKey"], source_key);
        assert_eq!(
            value["searchConfig"]["sources"][0]["sourceKey"],
            source_key,
            "nested search config source identifiers must stay readable"
        );
        assert_eq!(value["secretKey"], REDACTED);
        assert_eq!(value["customKey"], REDACTED);
        assert_eq!(value["longKey"], REDACTED);
        let text = value.to_string();
        for secret in [
            "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789",
            "custom-abcdefghijklmnopqrstuvwxyz0123456789",
            "abcdefghijklmnopqrstuvwxyz0123456789",
        ] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }
        // HTTP headers keep their generic `*key` credential rule.
        assert!(is_secret_header_name("X-Source-Key"));
        assert!(is_secret_header_name("source-key"));
    }

    #[test]
    fn search_x_options_mask_key_arrays_and_tokens_element_wise() {
        let mut value = json!({
            "channels": {
                "exa": {
                    "enabled": true,
                    "baseUrl": "https://api.exa.ai",
                    "keys": ["exa-secret-1", "exa-secret-2"],
                    "strategy": "round_robin"
                },
                "tavily": {
                    "enabled": true,
                    "baseUrl": "https://api.tavily.com",
                    "keys": ["tvly-secret"],
                    "strategy": "random",
                    "includeRawContent": false
                },
                "firecrawl": {
                    "enabled": false,
                    "baseUrl": "https://api.firecrawl.dev",
                    "keys": ["fc-secret"],
                    "strategy": "failover",
                    "scrapeContent": true
                },
                "tinyfish": {
                    "enabled": false,
                    "searchUrl": "https://api.search.tinyfish.ai",
                    "fetchUrl": "https://api.fetch.tinyfish.ai",
                    "keys": [],
                    "strategy": "round_robin"
                },
                "searxng": {
                    "enabled": true,
                    "baseUrl": "http://127.0.0.1:8080"
                },
                "grok": {
                    "enabled": false,
                    "baseUrl": "http://127.0.0.1:8000/v1",
                    "model": "grok-4.20-fast",
                    "keys": ["grok-secret-1"],
                    "strategy": "round_robin"
                },
                "github": {
                    "enabled": true,
                    "token": "ghp_secret_token_value"
                }
            },
            "tokens": ["tok-a", "tok-b"],
            "emptyKeys": [],
            "usage": { "tokens": 42 }
        });

        assert!(has_secret_value(&value));
        redact_value(&mut value);

        assert_eq!(value["channels"]["exa"]["keys"], json!(["***", "***"]));
        assert_eq!(value["channels"]["tavily"]["keys"], json!(["***"]));
        assert_eq!(value["channels"]["firecrawl"]["keys"], json!(["***"]));
        assert_eq!(value["channels"]["tinyfish"]["keys"], json!([]));
        assert_eq!(value["channels"]["grok"]["keys"], json!(["***"]));
        assert_eq!(value["tokens"], json!(["***", "***"]));
        assert_eq!(value["emptyKeys"], json!([]));
        assert_eq!(value["usage"]["tokens"], 42);

        // Non-secret configuration survives intact.
        assert_eq!(value["channels"]["exa"]["enabled"], true);
        assert_eq!(value["channels"]["exa"]["baseUrl"], "https://api.exa.ai");
        assert_eq!(value["channels"]["exa"]["strategy"], "round_robin");
        assert_eq!(value["channels"]["tavily"]["includeRawContent"], false);
        assert_eq!(value["channels"]["firecrawl"]["scrapeContent"], true);
        assert_eq!(
            value["channels"]["tinyfish"]["fetchUrl"],
            "https://api.fetch.tinyfish.ai"
        );
        assert_eq!(
            value["channels"]["searxng"]["baseUrl"],
            "http://127.0.0.1:8080"
        );
        assert_eq!(value["channels"]["grok"]["model"], "grok-4.20-fast");
        assert_eq!(value["channels"]["github"]["enabled"], true);

        // GitHub's personal access token is masked like any other credential.
        assert_eq!(value["channels"]["github"]["token"], REDACTED);

        let text = value.to_string();
        for secret in [
            "exa-secret-1",
            "exa-secret-2",
            "tvly-secret",
            "fc-secret",
            "grok-secret-1",
            "ghp_secret_token_value",
            "tok-a",
            "tok-b",
        ] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }
    }

    #[test]
    fn empty_key_arrays_report_no_secret_but_non_empty_ones_do() {
        assert!(!has_secret_value(&json!({"keys": []})));
        assert!(!has_secret_value(&json!({"tokens": []})));
        assert!(!has_secret_value(&json!({"tokens": 42})));
        assert!(has_secret_value(&json!({"keys": ["sk-1"]})));
        assert!(has_secret_value(&json!({"tokens": ["tok-1"]})));
        assert!(has_secret_value(
            &json!({"channels": {"exa": {"keys": ["sk-1"]}}})
        ));
    }

    #[test]
    fn secret_collection_arrays_mask_mixed_values() {
        let mut value = json!({
            "keys": ["plain-secret", 7],
            "tokens": ["token-secret"],
            "usage": {"tokens": 42},
            "empty": {"keys": []},
            "numeric": {"tokens": [1, 2]},
        });

        assert!(has_secret_value(&value));
        redact_value(&mut value);

        assert_eq!(value["keys"], REDACTED);
        assert_eq!(value["tokens"], json!(["***"]));
        assert_eq!(value["usage"]["tokens"], 42);
        assert_eq!(value["empty"]["keys"], json!([]));
        assert_eq!(value["numeric"]["tokens"], json!([1, 2]));
        let text = value.to_string();
        assert!(!text.contains("plain-secret"), "{text}");
        assert!(!text.contains("token-secret"), "{text}");
    }

    #[test]
    fn patch_merge_keeps_stored_secret_arrays_when_the_patch_echoes_the_mask() {
        let mut existing = json!({
            "keys": ["real-key-1", "real-key-2"],
            "tokens": ["real-token"],
            "tags": ["old"],
        });

        merge_patch_preserving_secrets(
            &mut existing,
            json!({
                "keys": ["***", "***"],
                "tokens": ["***"],
                "tags": ["new"],
            }),
        );

        assert_eq!(existing["keys"], json!(["real-key-1", "real-key-2"]));
        assert_eq!(existing["tokens"], json!(["real-token"]));
        assert_eq!(existing["tags"], json!(["new"]));

        // An explicitly empty array still clears the stored list.
        merge_patch_preserving_secrets(&mut existing, json!({"keys": []}));
        assert_eq!(existing["keys"], json!([]));
    }

    #[test]
    fn secret_header_names_cover_common_auth_spellings() {
        for name in [
            "Authorization",
            "proxy-authorization",
            "X-Api-Key",
            "api-key",
            "x-goog-api-key",
            "Cookie",
            "Set-Cookie",
            "x-auth-token",
            "X-Goog-Api-Key",
            "X-Key",
        ] {
            assert!(is_secret_header_name(name), "{name} must be secret");
        }
        for name in [
            "content-type",
            "x-request-id",
            "x-test",
            "user-agent",
            "idempotency-key",
            "",
        ] {
            assert!(!is_secret_header_name(name), "{name} must stay visible");
        }
    }

    #[test]
    fn task_notify_presence_flags_survive_while_credentials_are_masked() {
        let mut value = json!({
            "desktop": { "enabled": true },
            "channels": [{
                "id": "ch-1",
                "kind": "webhook",
                "name": "Hooks",
                "enabled": true,
                "url": "https://hooks.example.com/x",
                "hasSecret": true,
                "hasHeaders": false,
                "headerNames": ["Authorization"],
                "hasBotToken": true,
                "hasDeviceKey": true,
                // Real credential values must still be masked strictly, even a
                // short Bark device key that the `*key` heuristic would keep.
                "secret": "webhook-secret-value",
                "botToken": "123456:telegram-bot-token",
                "deviceKey": "bark-device-key",
                "cookie": "session=abc123"
            }]
        });

        redact_value(&mut value);

        let channel = &value["channels"][0];
        assert_eq!(channel["hasSecret"], true);
        assert_eq!(channel["hasHeaders"], false);
        assert_eq!(channel["hasBotToken"], true);
        assert_eq!(channel["hasDeviceKey"], true);
        assert_eq!(channel["headerNames"], json!(["Authorization"]));
        assert_eq!(channel["secret"], REDACTED);
        assert_eq!(channel["botToken"], REDACTED);
        assert_eq!(channel["deviceKey"], REDACTED);
        assert_eq!(channel["cookie"], REDACTED);

        let text = value.to_string();
        for secret in [
            "webhook-secret-value",
            "123456:telegram-bot-token",
            "bark-device-key",
            "session=abc123",
        ] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }
    }

    #[test]
    fn saved_secret_presence_flags_survive_redaction_while_plain_values_mask() {
        let mut value = json!({
            "id": "task-1",
            "savedSecrets": { "cookie": true, "token": true, "password": false },
            "values": {
                "cookie": "session=abc123",
                "token": "tok-live-value",
                "account": "alice"
            }
        });

        redact_value(&mut value);

        // The presence map keeps its booleans...
        assert_eq!(
            value["savedSecrets"],
            json!({ "cookie": true, "token": true, "password": false })
        );
        // ...while the same-named plain values are still masked.
        assert_eq!(value["values"]["cookie"], REDACTED);
        assert_eq!(value["values"]["token"], REDACTED);
        assert_eq!(value["values"]["account"], "alice");
        let text = value.to_string();
        for secret in ["session=abc123", "tok-live-value"] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }

        // A non-boolean entry disables the exemption: the whole map takes the
        // normal redaction path so a string can never hide behind the flag.
        let mut mixed = json!({
            "savedSecrets": { "cookie": "session=abc123", "token": true }
        });
        redact_value(&mut mixed);
        assert_eq!(mixed["savedSecrets"]["cookie"], REDACTED);
        assert_eq!(mixed["savedSecrets"]["token"], REDACTED);
        assert!(!mixed.to_string().contains("session=abc123"));

        // Only the exact `savedSecrets` key gets the exemption.
        let mut other = json!({
            "secretFlags": { "cookie": true }
        });
        redact_value(&mut other);
        assert_eq!(other["secretFlags"]["cookie"], REDACTED);
    }

    #[test]
    fn placeholder_template_values_stay_readable_under_secret_keys() {
        let mut value = json!({
            "apiKey": "{{apiKey}}",
            "authorization": "Bearer {{apiKey}}",
            "token": "Basic {{apiKey}}",
            "api_key": "{{ apiKey }}",
            "nested": {
                "headers": [
                    { "name": "Authorization", "value": "Bearer {{apiKey}}" }
                ],
                "body": "{\"apiKey\":\"{{apiKey}}\"}"
            }
        });
        redact_value(&mut value);
        assert_eq!(value["apiKey"], "{{apiKey}}");
        assert_eq!(value["authorization"], "Bearer {{apiKey}}");
        assert_eq!(value["token"], "Basic {{apiKey}}");
        assert_eq!(value["api_key"], "{{ apiKey }}");
        assert_eq!(
            value["nested"]["headers"][0]["value"],
            "Bearer {{apiKey}}"
        );
        // A string body is not itself a secret-key value; JSON templates keep
        // their placeholder tokens readable.
        let body = value["nested"]["body"].as_str().unwrap();
        assert!(body.contains("{{apiKey}}"), "{body}");
    }

    #[test]
    fn sticky_session_identifiers_survive_redaction_while_credentials_stay_masked() {
        let session_key = "session-0123456789abcdef0123456789abcdef";
        let account_key = "account-0123456789abcdef0123456789abcdef";
        let mut value = json!({
            "sessionKey": session_key,
            "accountKey": account_key,
            "apiKeyId": "key-1",
            "apiKeyName": "Primary Gateway Key",
            "secretKey": "sk-atb-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcd",
            "apiKey": "sk-real-secret",
            "accessToken": "tok-real-secret",
            "sessionToken": "sess-token-secret",
            "apiKeys": ["sk-one", "sk-two"],
        });

        redact_value(&mut value);

        assert_eq!(value["sessionKey"], session_key);
        assert_eq!(value["accountKey"], account_key);
        assert_eq!(value["apiKeyId"], "key-1");
        assert_eq!(value["apiKeyName"], "Primary Gateway Key");
        assert_eq!(value["secretKey"], REDACTED);
        assert_eq!(value["apiKey"], REDACTED);
        assert_eq!(value["accessToken"], REDACTED);
        assert_eq!(value["sessionToken"], REDACTED);
        assert_eq!(value["apiKeys"], json!(["***", "***"]));
        let text = value.to_string();
        for secret in [
            "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789",
            "sk-real-secret",
            "tok-real-secret",
            "sess-token-secret",
            "sk-one",
            "sk-two",
        ] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }
        // The session header is still credential-shaped for HTTP headers.
        assert!(is_secret_header_name("X-Session-Key"));
        assert!(is_secret_header_name("Session-Key"));
    }

    #[test]
    fn secret_keys_with_literal_material_stay_redacted() {
        let mut value = json!({
            "apiKey": "sk-real-secret",
            "authorization": "Bearer sk-real-secret",
            "token": "Bearer {{apiKey}} sk-real-secret",
            "secret": "{{apiKey}}-suffix",
            "password": "hunter2"
        });
        redact_value(&mut value);
        assert_eq!(value["apiKey"], REDACTED);
        assert_eq!(value["authorization"], REDACTED);
        assert_eq!(value["token"], REDACTED);
        assert_eq!(value["secret"], REDACTED);
        assert_eq!(value["password"], REDACTED);
        let text = value.to_string();
        for secret in ["sk-real-secret", "hunter2"] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }
    }
}
