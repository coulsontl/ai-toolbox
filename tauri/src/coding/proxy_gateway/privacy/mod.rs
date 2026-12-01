//! Optional runtime privacy policy. Wire conversion and credentials remain outside this module.
mod config;
mod payload;
pub(crate) mod stream;

pub(crate) use config::load_settings;
pub use config::{
    PrivacyCustomRule, PrivacyRuleKind, PrivacyRules, PrivacySettings, PrivacySettingsUpdate,
};

use super::paths::ProxyGatewayPaths;
use super::types::GatewayCliKey;
use super::usage_parser::{
    anthropic_start_input_placeholder_bytes, from_response_body_with_provider_type,
    is_anthropic_cumulative_usage_snapshot_bytes, strip_message_start_usage_bytes, TokenUsage,
};
use crate::db::SqliteDbState;
use regex::{Captures, Regex, RegexBuilder};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) const TOKEN_PREFIX: &str = "__AITB_PRIV_";
const TOKEN_HEX_LEN: usize = 16;
const MAX_MAPPINGS: usize = 20_000;
const MAX_MAPPING_BYTES: usize = 16 * 1024 * 1024;
const MAX_RESPONSE_IDS: usize = 2048;
const RESPONSE_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_MATCHES: usize = 8192;
/// Deterministic placeholders are 64-bit; a salt retry only matters for an
/// astronomically unlikely collision between two different originals.
const MAX_PLACEHOLDER_SALT: u8 = 32;
const PRIVACY_KEY_BYTES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize, Default)]
pub struct PrivacyDetail {
    pub matched_values: usize,
    pub restored_values: usize,
    pub rules: BTreeMap<String, usize>,
    pub log_redacted: bool,
    pub failed: bool,
}

#[derive(Clone, Copy)]
enum RuleFilter {
    None,
    Credentials,
    Password,
    ConnectionString,
    Email,
    Ip,
}

struct CompiledRule {
    id: String,
    regex: Regex,
    priority: i32,
    capture_group: Option<&'static str>,
    filter: RuleFilter,
}

pub(crate) struct CompiledPolicy {
    enabled: bool,
    rules: Vec<CompiledRule>,
    allowlist: Vec<String>,
    passwords: bool,
}

impl CompiledPolicy {
    fn disabled() -> Arc<Self> {
        Arc::new(Self {
            enabled: false,
            rules: Vec::new(),
            allowlist: Vec::new(),
            passwords: false,
        })
    }

    pub(crate) fn compile(settings: &PrivacySettings) -> Result<Arc<Self>, String> {
        let config = &settings.rules;
        if config.custom.len() > 100 || config.allowlist.len() > 1000 {
            return Err(
                "privacy_config_limit: at most 100 custom rules and 1000 allowed values".into(),
            );
        }
        if config
            .allowlist
            .iter()
            .any(|value| value.trim().is_empty() || value.len() > 4096)
        {
            return Err("privacy_allowlist_invalid: values must contain 1 to 4096 bytes".into());
        }
        let mut rules = Vec::new();
        let mut ids = HashSet::new();
        for id in &config.builtins {
            if !ids.insert(id.clone()) {
                return Err("privacy_duplicate_rule".into());
            }
            // `credentials` needs three shapes: standalone token formats, and the
            // two header forms whose value follows a prefix.
            let compiled: Vec<(&'static str, i32, Option<&'static str>, RuleFilter)> = match id
                .as_str()
            {
                "credentials" => vec![
                    (CREDENTIALS_TOKEN_PATTERN, 80, None, RuleFilter::Credentials),
                    (
                        CREDENTIALS_AUTHORIZATION_PATTERN,
                        80,
                        Some("secret"),
                        RuleFilter::None,
                    ),
                    (
                        CREDENTIALS_COOKIE_PATTERN,
                        80,
                        Some("secret"),
                        RuleFilter::None,
                    ),
                ],
                "private_keys" => vec![(
                    r"(?s)-----BEGIN (?:RSA |EC |OPENSSH |DSA |ENCRYPTED )?PRIVATE KEY-----.*?-----END (?:RSA |EC |OPENSSH |DSA |ENCRYPTED )?PRIVATE KEY-----",
                    100,
                    None,
                    RuleFilter::None,
                )],
                "passwords" => vec![(PASSWORDS_PATTERN, 70, Some("secret"), RuleFilter::Password)],
                "connection_strings" => vec![(
                    CONNECTION_STRINGS_PATTERN,
                    90,
                    Some("secret"),
                    RuleFilter::ConnectionString,
                )],
                "email" => vec![(EMAIL_PATTERN, 10, Some("email"), RuleFilter::Email)],
                "ip" => vec![(IP_PATTERN, 10, None, RuleFilter::Ip)],
                _ => return Err(format!("privacy_builtin_unknown: {id}")),
            };
            for (pattern, priority, capture_group, filter) in compiled {
                rules.push(CompiledRule {
                    id: id.clone(),
                    regex: Regex::new(pattern).map_err(|_| "privacy_builtin_invalid")?,
                    priority,
                    capture_group,
                    filter,
                });
            }
        }
        for rule in &config.custom {
            if rule.id.is_empty()
                || rule.id.len() > 64
                || !rule
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                || !ids.insert(rule.id.clone())
            {
                return Err(
                    "privacy_rule_id_invalid: rule IDs must be unique ASCII identifiers".into(),
                );
            }
            if rule.name.trim().is_empty()
                || rule.name.len() > 200
                || rule.pattern.is_empty()
                || rule.pattern.len() > 4096
            {
                return Err(format!("privacy_rule_invalid: {}", rule.id));
            }
            let pattern = match rule.kind {
                PrivacyRuleKind::Literal => regex::escape(&rule.pattern),
                PrivacyRuleKind::Regex => rule.pattern.clone(),
            };
            let regex = RegexBuilder::new(&pattern).size_limit(1024 * 1024).build()
                .map_err(|_| format!("privacy_regex_invalid: {} (use Rust regex syntax; no lookaround or backreferences)", rule.id))?;
            if regex.is_match("") {
                return Err(format!("privacy_regex_empty_match: {}", rule.id));
            }
            if rule.enabled {
                rules.push(CompiledRule {
                    id: rule.id.clone(),
                    regex,
                    priority: rule.priority,
                    capture_group: None,
                    filter: RuleFilter::None,
                });
            }
        }
        rules.sort_by(|a, b| b.priority.cmp(&a.priority));
        let mut allowlist = config
            .allowlist
            .iter()
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        allowlist.sort_by(|a, b| b.len().cmp(&a.len()));
        allowlist.dedup();
        Ok(Arc::new(Self {
            enabled: settings.enabled,
            rules,
            allowlist,
            passwords: config.builtins.iter().any(|id| id == "passwords"),
        }))
    }

    fn allowlisted(&self, text: &str) -> bool {
        let text = text.trim().to_ascii_lowercase();
        !text.is_empty() && self.allowlist.iter().any(|value| value == &text)
    }

    fn allowlist_ranges(&self, text: &str) -> Vec<(usize, usize)> {
        if self.allowlist.is_empty() {
            return Vec::new();
        }
        // `to_ascii_lowercase` keeps byte offsets identical to the original.
        let lower = text.to_ascii_lowercase();
        let mut ranges = Vec::new();
        for value in &self.allowlist {
            for (start, matched) in lower.match_indices(value.as_str()) {
                ranges.push((start, start + matched.len()));
            }
        }
        ranges
    }

    fn matches<'a>(
        &'a self,
        text: &str,
        credential: bool,
    ) -> Result<Vec<(usize, usize, &'a str)>, String> {
        if self.allowlisted(text) {
            return Ok(Vec::new());
        }
        let mut selected = Vec::new();
        let mut protected = placeholder_ranges(text);
        protected.extend(self.allowlist_ranges(text));
        if credential && self.passwords && !text.is_empty() && !is_exact_placeholder(text) {
            return Ok(vec![(0, text.len(), "passwords")]);
        }
        for rule in &self.rules {
            for captures in rule.regex.captures_iter(text) {
                let found = rule
                    .capture_group
                    .and_then(|name| captures.name(name))
                    .or_else(|| captures.get(0))
                    .expect("regex match");
                if found.is_empty() {
                    return Err("privacy_regex_empty_match".into());
                }
                if self.allowlisted(found.as_str()) || found.as_str().contains(TOKEN_PREFIX) {
                    continue;
                }
                let start = found.start();
                let end = found.end();
                if !rule_accepts(rule.filter, &captures, text, start, end) {
                    continue;
                }
                if protected
                    .iter()
                    .any(|(left, right)| start < *right && end > *left)
                {
                    continue;
                }
                if !selected
                    .iter()
                    .any(|(left, right, _)| start < *right && end > *left)
                {
                    selected.push((start, end, rule.id.as_str()));
                    if selected.len() > MAX_MATCHES {
                        return Err("privacy_match_limit".into());
                    }
                }
            }
        }
        selected.sort_by_key(|(start, _, _)| *start);
        Ok(selected)
    }
}

const CREDENTIALS_TOKEN_PATTERN: &str = r#"(?:eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}|AIza[0-9A-Za-z_-]{30,}|ASIA[0-9A-Z]{16}|(?:sk|rk)_live_[0-9A-Za-z]{16,}|glpat-[0-9A-Za-z_-]{20,}|hf_[A-Za-z0-9]{20,}|gsk_[A-Za-z0-9]{20,}|xai-[A-Za-z0-9]{20,}|npm_[A-Za-z0-9]{20,}|pypi-[A-Za-z0-9_-]{20,}|cf(?:ut|at|k|oat)_[A-Za-z0-9_-]{20,}|SG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}|ark-[A-Za-z0-9_-]{20,}|sk-(?:proj-|ant-|or-v1-)?[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}|xox[baprs]-[A-Za-z0-9-]{20,})"#;

const CREDENTIALS_AUTHORIZATION_PATTERN: &str = r#"(?i)\b(?:authorization|proxy-authorization)\s*[:=]\s*(?:bearer|basic|digest|token)\s+(?P<secret>[^\r\n"',;<>]{8,})"#;

const CREDENTIALS_COOKIE_PATTERN: &str =
    r#"(?i)\b(?:cookie|set-cookie)\s*[:=]\s*(?P<secret>[^\r\n"',;<>]{8,})"#;

const PASSWORDS_PATTERN: &str = r#"(?:(?i:password|passwd|pwd|passphrase|secret|token|api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?key|credential)\s*[:=]\s*|[A-Z][A-Z0-9_]*(?:_KEY|_PASS|_PASSWORD|_SECRET|_TOKEN)\s*[:=]\s*|(?i:密码|密钥|令牌|口令)\s*[：:=是为]\s*)["'`]?(?P<secret>[^\s"'`,;}{)\]<>]{4,})"#;

const CONNECTION_STRINGS_PATTERN: &str = r#"(?i)\b(?:https?|ftps?|sftp|socks5h?|postgres(?:ql)?|mariadb|mysql|mongodb(?:\+srv)?|rediss?|amqp(?:s)?|mssql|clickhouse)://(?P<user>[^\s/@:{}]*):(?P<secret>[^\s@/"'`;,\]}>{}]+)@"#;

const EMAIL_PATTERN: &str = r"(?:^|[^A-Za-z0-9_:./-])(?P<email>[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+)\b";

const IP_PATTERN: &str = r"\b(?:(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\b";

fn rule_accepts(
    filter: RuleFilter,
    captures: &Captures<'_>,
    text: &str,
    start: usize,
    end: usize,
) -> bool {
    match filter {
        RuleFilter::None => true,
        RuleFilter::Credentials => credential_value_is_real(&text[start..end]),
        RuleFilter::Password => {
            password_key_is_secret(captures, text, start)
                && password_value_is_real(&text[start..end])
        }
        RuleFilter::ConnectionString => connection_password_is_real(captures, &text[start..end]),
        RuleFilter::Email => email_value_is_real(&text[start..end]),
        RuleFilter::Ip => ip_value_is_real(text, start, end),
    }
}

fn credential_value_is_real(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let Some(_) = lower.strip_prefix("sk-") else {
        return true;
    };
    // Prefix checks are case-insensitive so `SK-hynix-...` gets the same
    // prose treatment as the lowercase spelling.
    if ["sk-proj-", "sk-ant-", "sk-or-v1-"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return true;
    }
    let rest = &value[3..];
    let lower_rest = lower[3..].to_string();
    // News-style slugs ("sk-hynix-Q3-profit") are prose for this gateway.
    if lower_rest.starts_with("hynix-") {
        return false;
    }
    // Every real token carries mixed case, a digit or a long hex payload.
    rest.chars().any(|character| character.is_ascii_uppercase())
        || rest.chars().any(|character| character.is_ascii_digit())
        || (rest.len() >= 24 && rest.chars().all(|character| character.is_ascii_hexdigit()))
}

/// `*_KEY` names are only sensitive when they are uppercase environment
/// variables, and even then some are ordinary identifiers (cache keys, ORM
/// primary/foreign keys). Everything else keeps the case-insensitive keyword
/// behavior.
fn password_key_is_secret(captures: &Captures<'_>, text: &str, secret_start: usize) -> bool {
    let Some(full) = captures.get(0) else {
        return true;
    };
    if secret_start < full.start() || secret_start > text.len() {
        return true;
    }
    let key = text[full.start()..secret_start]
        .split(|character| matches!(character, ':' | '=' | '：'))
        .next()
        .unwrap_or_default()
        .trim();
    !matches!(
        key.to_ascii_uppercase().as_str(),
        "CACHE_KEY"
            | "SORT_KEY"
            | "PUBLIC_KEY"
            | "PROMPT_CACHE_KEY"
            | "PRIMARY_KEY"
            | "FOREIGN_KEY"
    )
}

fn password_value_is_real(value: &str) -> bool {
    let value = value.trim();
    if value.len() < 4 {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    if lower.starts_with('$')
        || lower.starts_with('<')
        || lower.starts_with('{')
        || lower.starts_with("process.env.")
        || lower.starts_with("env.")
        || lower.starts_with("os.")
    {
        return false;
    }
    if matches!(
        lower.as_str(),
        "string"
            | "number"
            | "boolean"
            | "null"
            | "undefined"
            | "true"
            | "false"
            | "object"
            | "array"
            | "password"
            | "secret"
            | "token"
            | "passwd"
            | "pwd"
    ) {
        return false;
    }
    if value.starts_with('/')
        || value.starts_with('~')
        || value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with(".\\")
    {
        return false;
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    if value.chars().all(|character| !character.is_alphanumeric()) {
        return false;
    }
    true
}

fn connection_password_is_real(captures: &Captures<'_>, password: &str) -> bool {
    let user = captures
        .name("user")
        .map(|found| found.as_str())
        .unwrap_or("");
    if password.is_empty() || user.eq_ignore_ascii_case(password) {
        return false;
    }
    // Documentation placeholders and test credentials do not name a secret.
    if matches!(
        password.to_ascii_lowercase().as_str(),
        "pass" | "password" | "secret" | "test" | "changeme" | "example"
    ) {
        return false;
    }
    !user.contains('$') && !password.contains('$')
}

fn email_value_is_real(value: &str) -> bool {
    let Some((local, domain)) = value.rsplit_once('@') else {
        return false;
    };
    if local.eq_ignore_ascii_case("git") {
        return false;
    }
    let domain = domain.to_ascii_lowercase();
    let first = domain.split('.').next().unwrap_or_default();
    // Local-only hosts are not routable identities; example domains are ordinary
    // text to the model and stay redactable so test fixtures behave like real data.
    if matches!(first, "localhost" | "local") {
        return false;
    }
    let extension = domain.rsplit('.').next().unwrap_or_default();
    const FILE_EXTENSIONS: &[&str] = &[
        "png", "jpg", "jpeg", "gif", "svg", "webp", "avif", "bmp", "ico", "pdf", "md", "txt",
        "json", "jsonl", "yaml", "yml", "toml", "rs", "ts", "tsx", "js", "jsx", "css", "html",
        "htm", "xml", "zip", "tar", "gz", "tgz", "lock", "log", "csv", "xlsx", "xls", "docx",
        "doc", "exe", "dll", "so", "dylib", "mp4", "mp3", "wav", "sh", "py", "go", "java", "rb",
        "php", "c", "h", "cpp", "hpp", "wasm", "map",
    ];
    !FILE_EXTENSIONS.contains(&extension)
}

fn ip_value_is_real(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    if start > 0 {
        let before = bytes[start - 1];
        if before.is_ascii_alphanumeric() || before == b'.' || before == b':' || before == b'/' {
            return false;
        }
    }
    if bytes.get(end).is_some_and(|byte| *byte == b'.')
        && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)
    {
        return false;
    }
    let prefix = text[..start].trim_end();
    let word = prefix
        .rsplit(|character: char| !character.is_ascii_alphabetic())
        .next()
        .unwrap_or_default();
    !(word.eq_ignore_ascii_case("version")
        || word.eq_ignore_ascii_case("ver")
        || word.eq_ignore_ascii_case("v"))
}

/// The route key is the CLI's `as_str()` spelling, so every takeover key must
/// have an explicit arm; the fallback only serves the preview/unknown callers.
fn cli_key_from_route_key(cli: &str) -> GatewayCliKey {
    match cli {
        "claude" => GatewayCliKey::Claude,
        "claude_desktop" => GatewayCliKey::ClaudeDesktop,
        "gemini" => GatewayCliKey::Gemini,
        "kimi" => GatewayCliKey::Kimi,
        "grok" => GatewayCliKey::Grok,
        "antigravity" => GatewayCliKey::Antigravity,
        "workbuddy_desktop" | "workbuddy" => GatewayCliKey::Workbuddy,
        "codebuddy_cli" | "codebuddy" => GatewayCliKey::Codebuddy,
        _ => GatewayCliKey::Codex,
    }
}

/// Ranges of complete placeholders (including Markdown-escaped tolerant forms).
fn placeholder_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut offset = 0;
    while let Some(start) = next_placeholder_start(text, offset) {
        match parse_placeholder(text, start) {
            PlaceholderParse::Valid { end, .. } => {
                ranges.push((start, end));
                offset = end;
            }
            PlaceholderParse::Incomplete => break,
            PlaceholderParse::NotPlaceholder { consumed } => {
                offset = start + consumed.max(1);
            }
        }
    }
    ranges
}

fn is_exact_placeholder(text: &str) -> bool {
    let trimmed = text.trim();
    matches!(
        parse_placeholder(trimmed, 0),
        PlaceholderParse::Valid { end, .. } if end == trimmed.len()
    )
}

enum PlaceholderParse {
    Valid { end: usize, token: String },
    Incomplete,
    NotPlaceholder { consumed: usize },
}

/// One `_` of a placeholder, optionally escaped as `\_` (Markdown rendering).
fn escaped_underscore_at(text: &str, offset: usize) -> Option<usize> {
    let rest = text.get(offset..)?;
    if rest.starts_with('_') {
        Some(1)
    } else if rest.starts_with("\\_") {
        Some(2)
    } else {
        None
    }
}

fn next_placeholder_start(text: &str, from: usize) -> Option<usize> {
    let exact = text[from..].find(TOKEN_PREFIX).map(|index| from + index);
    let escaped = text[from..].find("\\_\\_AITB").map(|index| from + index);
    match (exact, escaped) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

fn parse_placeholder(text: &str, start: usize) -> PlaceholderParse {
    let mut offset = start;
    if text[offset..].starts_with(TOKEN_PREFIX) {
        offset += TOKEN_PREFIX.len();
    } else {
        // Tolerant Markdown form: every structured underscore may be escaped.
        for expected in [
            b'_', b'_', b'A', b'I', b'T', b'B', b'_', b'P', b'R', b'I', b'V', b'_',
        ] {
            match expected {
                b'_' => match escaped_underscore_at(text, offset) {
                    Some(consumed) => offset += consumed,
                    None => {
                        return PlaceholderParse::NotPlaceholder {
                            consumed: offset - start,
                        }
                    }
                },
                other => {
                    if text.as_bytes().get(offset) != Some(&other) {
                        return PlaceholderParse::NotPlaceholder {
                            consumed: offset - start,
                        };
                    }
                    offset += 1;
                }
            }
        }
    }
    let hex_start = offset;
    while offset < text.len()
        && text.as_bytes()[offset].is_ascii_hexdigit()
        && offset - hex_start < TOKEN_HEX_LEN
    {
        offset += 1;
    }
    if offset == text.len() && offset - hex_start < TOKEN_HEX_LEN {
        return PlaceholderParse::Incomplete;
    }
    if offset - hex_start < TOKEN_HEX_LEN {
        return PlaceholderParse::NotPlaceholder {
            consumed: offset - start,
        };
    }
    let hex = text[hex_start..offset].to_ascii_lowercase();
    match escaped_underscore_at(text, offset) {
        Some(first) => offset += first,
        None if offset == text.len() => return PlaceholderParse::Incomplete,
        None => {
            return PlaceholderParse::NotPlaceholder {
                consumed: offset - start,
            }
        }
    }
    match escaped_underscore_at(text, offset) {
        Some(second) => offset += second,
        None if offset == text.len() => return PlaceholderParse::Incomplete,
        None => {
            return PlaceholderParse::NotPlaceholder {
                consumed: offset - start,
            }
        }
    }
    PlaceholderParse::Valid {
        end: offset,
        token: format!("{TOKEN_PREFIX}{hex}__"),
    }
}

/// Choose ranges in the original text once, so short secrets cannot rewrite generated tokens.
fn redact_known_values(text: &str, originals: &[(String, String)]) -> Result<String, String> {
    let protected = placeholder_ranges(text);
    let mut selected = Vec::new();
    for (token, original) in originals {
        if original.is_empty() {
            continue;
        }
        for (start, matched) in text.match_indices(original.as_str()) {
            let end = start + matched.len();
            if !known_value_stands_alone(text, start, end)
                || protected
                    .iter()
                    .any(|(left, right)| start < *right && end > *left)
                || selected
                    .iter()
                    .any(|(left, right, _)| start < *right && end > *left)
            {
                continue;
            }
            selected.push((start, end, token.as_str()));
            if selected.len() > MAX_MATCHES {
                return Err("privacy_match_limit".into());
            }
        }
    }
    selected.sort_by_key(|(start, _, _)| *start);
    Ok(apply_ranges(text, &selected))
}

fn apply_ranges(text: &str, ranges: &[(usize, usize, &str)]) -> String {
    let mut result = String::new();
    let mut offset = 0;
    for (start, end, replacement) in ranges {
        result.push_str(&text[offset..*start]);
        result.push_str(replacement);
        offset = *end;
    }
    result.push_str(&text[offset..]);
    result
}

/// A short known value must not rewrite a substring of an ordinary ASCII word.
/// CJK scripts do not separate words with spaces, so a secret glued to Chinese
/// prose (e.g. `密码hunter2已保存`) still stands alone and must be redacted.
fn known_value_stands_alone(text: &str, start: usize, end: usize) -> bool {
    let word = |character: char| character.is_ascii_alphanumeric() || character == '_';
    let before = text[..start].chars().next_back();
    let first = text[start..].chars().next();
    if before.is_some_and(word) && first.is_some_and(word) {
        return false;
    }
    let last = text[..end].chars().next_back();
    let after = text[end..].chars().next();
    if last.is_some_and(word) && after.is_some_and(word) {
        return false;
    }
    true
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; BLOCK];
    let mut outer_pad = [0x5cu8; BLOCK];
    for index in 0..BLOCK {
        inner_pad[index] ^= block[index];
        outer_pad[index] ^= block[index];
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(message);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner);
    let digest = outer.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn placeholder_token(key: &[u8], original: &str, salt: u8) -> String {
    let mut message = Vec::with_capacity(original.len() + 4);
    if salt > 0 {
        message.extend_from_slice(format!("salt-{salt}\0").as_bytes());
    }
    message.extend_from_slice(original.as_bytes());
    let digest = hmac_sha256(key, &message);
    let mut hex = String::with_capacity(TOKEN_HEX_LEN);
    for byte in &digest[..8] {
        let _ = write!(hex, "{byte:02x}");
    }
    format!("{TOKEN_PREFIX}{hex}__")
}

fn load_privacy_key(paths: Option<&ProxyGatewayPaths>) -> Arc<[u8; PRIVACY_KEY_BYTES]> {
    if let Some(path) = paths.map(ProxyGatewayPaths::privacy_key_path) {
        if let Some(key) = read_privacy_key(&path) {
            return Arc::new(key);
        }
        let key = random_privacy_key();
        if let Err(error) = write_privacy_key(&path, &key) {
            log::warn!("Failed to persist the gateway privacy key: {error}");
        }
        return Arc::new(key);
    }
    Arc::new(random_privacy_key())
}

fn random_privacy_key() -> [u8; PRIVACY_KEY_BYTES] {
    let mut key = [0u8; PRIVACY_KEY_BYTES];
    key[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    key[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    key
}

fn read_privacy_key(path: &Path) -> Option<[u8; PRIVACY_KEY_BYTES]> {
    let bytes = std::fs::read(path).ok()?;
    bytes.try_into().ok()
}

fn write_privacy_key(path: &Path, key: &[u8; PRIVACY_KEY_BYTES]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(key)?;
        Ok(())
    }
    #[cfg(not(unix))]
    std::fs::write(path, key)
}

#[derive(Default)]
struct KnownEntry {
    original: String,
    last_used: u64,
}

/// One process-wide, bounded LRU. Deterministic placeholders make the mapping
/// global: the same original always produces the same token, so unrelated
/// requests no longer need their own session-scoped table.
#[derive(Default)]
struct GlobalMappings {
    by_token: HashMap<String, KnownEntry>,
    by_original: HashMap<String, String>,
    order: VecDeque<(String, u64)>,
    heads: HashMap<[u8; 4], Vec<String>>,
    short_originals: Vec<String>,
    bytes: usize,
    clock: u64,
}

impl GlobalMappings {
    fn next_clock(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn touch(&mut self, token: &str) {
        let clock = self.next_clock();
        if let Some(entry) = self.by_token.get_mut(token) {
            entry.last_used = clock;
            self.order.push_back((token.to_string(), clock));
        }
    }

    fn original_for(&mut self, token: &str) -> Option<String> {
        let original = self.by_token.get(token)?.original.clone();
        self.touch(token);
        Some(original)
    }

    fn token_for(&mut self, key: &[u8], original: &str) -> Result<String, String> {
        if let Some(token) = self.by_original.get(original) {
            let token = token.clone();
            self.touch(&token);
            return Ok(token);
        }
        if original.len() > MAX_MAPPING_BYTES {
            return Err("privacy_mapping_limit: start a new conversation".into());
        }
        let mut token = None;
        for salt in 0..=MAX_PLACEHOLDER_SALT {
            let candidate = placeholder_token(key, original, salt);
            match self.by_token.get(&candidate) {
                Some(entry) if entry.original == original => {
                    token = Some(candidate);
                    break;
                }
                None => {
                    token = Some(candidate);
                    break;
                }
                _ => continue,
            }
        }
        let token =
            token.ok_or("privacy_placeholder_collision: start a new conversation".to_string())?;
        while self.by_token.len() >= MAX_MAPPINGS
            || self.bytes.saturating_add(original.len()) > MAX_MAPPING_BYTES
        {
            if !self.evict_one() {
                return Err("privacy_mapping_limit: start a new conversation".into());
            }
        }
        let clock = self.next_clock();
        self.bytes += original.len();
        self.by_original.insert(original.to_string(), token.clone());
        self.by_token.insert(
            token.clone(),
            KnownEntry {
                original: original.to_string(),
                last_used: clock,
            },
        );
        self.order.push_back((token.clone(), clock));
        if original.len() >= 4 {
            let mut head = [0u8; 4];
            head.copy_from_slice(&original.as_bytes()[..4]);
            self.heads
                .entry(head)
                .or_default()
                .push(original.to_string());
        } else {
            self.short_originals.push(original.to_string());
        }
        Ok(token)
    }

    fn evict_one(&mut self) -> bool {
        while let Some((token, clock)) = self.order.pop_front() {
            let stale = self
                .by_token
                .get(&token)
                .is_some_and(|entry| entry.last_used != clock);
            if stale {
                continue;
            }
            let Some(entry) = self.by_token.remove(&token) else {
                continue;
            };
            self.by_original.remove(&entry.original);
            self.bytes = self.bytes.saturating_sub(entry.original.len());
            if entry.original.len() >= 4 {
                let mut head = [0u8; 4];
                head.copy_from_slice(&entry.original.as_bytes()[..4]);
                if let Some(values) = self.heads.get_mut(&head) {
                    if let Some(index) = values.iter().position(|value| value == &entry.original) {
                        values.swap_remove(index);
                    }
                    if values.is_empty() {
                        self.heads.remove(&head);
                    }
                }
            } else if let Some(index) = self
                .short_originals
                .iter()
                .position(|value| value == &entry.original)
            {
                self.short_originals.remove(index);
            }
            return true;
        }
        false
    }

    fn snapshot_pairs(&self) -> Vec<(String, String)> {
        let mut pairs = self
            .by_token
            .iter()
            .map(|(token, entry)| (token.clone(), entry.original.clone()))
            .collect::<Vec<_>>();
        pairs.sort_by(|left, right| right.1.len().cmp(&left.1.len()));
        pairs
    }

    /// Known values in `text`, longest first, never overlapping `blocked`.
    fn known_spans(&self, text: &str, blocked: &[(usize, usize)]) -> Vec<(usize, usize, String)> {
        let mut found: Vec<(usize, usize, String)> = Vec::new();
        let bytes = text.as_bytes();
        if bytes.len() >= 4 {
            for start in 0..=bytes.len() - 4 {
                let head = [
                    bytes[start],
                    bytes[start + 1],
                    bytes[start + 2],
                    bytes[start + 3],
                ];
                let Some(candidates) = self.heads.get(&head) else {
                    continue;
                };
                let mut candidates = candidates.iter().collect::<Vec<_>>();
                candidates.sort_by(|left, right| right.len().cmp(&left.len()));
                for original in candidates {
                    let end = start + original.len();
                    if end > text.len()
                        || !text.is_char_boundary(start)
                        || !text.is_char_boundary(end)
                        || &text.as_bytes()[start..end] != original.as_bytes()
                    {
                        continue;
                    }
                    if !known_value_stands_alone(text, start, end)
                        || overlaps(&found, start, end)
                        || blocked
                            .iter()
                            .any(|(left, right)| start < *right && end > *left)
                    {
                        continue;
                    }
                    found.push((start, end, original.clone()));
                    break;
                }
            }
        }
        for original in &self.short_originals {
            for (start, matched) in text.match_indices(original.as_str()) {
                let end = start + matched.len();
                if text.is_char_boundary(start)
                    && text.is_char_boundary(end)
                    && known_value_stands_alone(text, start, end)
                    && !overlaps(&found, start, end)
                    && !blocked
                        .iter()
                        .any(|(left, right)| start < *right && end > *left)
                {
                    found.push((start, end, original.clone()));
                }
            }
        }
        found.sort_by_key(|(start, _, _)| *start);
        found
    }
}

fn overlaps(found: &[(usize, usize, String)], start: usize, end: usize) -> bool {
    found
        .iter()
        .any(|(left, right, _)| start < *right && end > *left)
}

struct ResponseEntry {
    touched: Instant,
    session: Option<String>,
}

#[derive(Default)]
struct ResponseStore {
    responses: HashMap<String, ResponseEntry>,
}

impl ResponseStore {
    fn prune(&mut self) {
        self.responses
            .retain(|_, entry| entry.touched.elapsed() < RESPONSE_TTL);
    }

    fn remember(&mut self, key: String, session: Option<String>) {
        self.prune();
        if self.responses.len() >= MAX_RESPONSE_IDS && !self.responses.contains_key(&key) {
            if let Some(oldest) = self
                .responses
                .iter()
                .min_by_key(|(_, entry)| entry.touched)
                .map(|(key, _)| key.clone())
            {
                self.responses.remove(&oldest);
            }
        }
        self.responses.insert(
            key,
            ResponseEntry {
                touched: Instant::now(),
                session,
            },
        );
    }

    fn authorize(
        &mut self,
        key: &str,
        session: Option<&str>,
        provider: &str,
    ) -> Result<(), String> {
        self.prune();
        let entry = self.responses.get_mut(key).ok_or_else(|| {
            format!(
                "privacy_history_missing: previous response mapping expired or belongs to another provider ({provider}); start a new conversation"
            )
        })?;
        if entry.session.as_deref() != session {
            return Err("privacy_history_scope_mismatch".into());
        }
        entry.touched = Instant::now();
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct PrivacyRuntime {
    policy: Arc<RwLock<Result<Arc<CompiledPolicy>, String>>>,
    mappings: Arc<Mutex<GlobalMappings>>,
    responses: Arc<Mutex<ResponseStore>>,
    key: Arc<[u8; PRIVACY_KEY_BYTES]>,
    epoch: Arc<AtomicU64>,
}

impl PrivacyRuntime {
    pub(crate) fn new(db: Option<&SqliteDbState>, paths: Option<&ProxyGatewayPaths>) -> Self {
        let policy = db
            .map(load_settings)
            .unwrap_or_else(|| Ok(PrivacySettings::default()))
            .and_then(|settings| {
                if settings.enabled {
                    CompiledPolicy::compile(&settings)
                } else {
                    Ok(CompiledPolicy::disabled())
                }
            });
        Self {
            policy: Arc::new(RwLock::new(policy)),
            mappings: Arc::new(Mutex::new(GlobalMappings::default())),
            responses: Arc::new(Mutex::new(ResponseStore::default())),
            key: load_privacy_key(paths),
            epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn publish(&self, policy: Arc<CompiledPolicy>) {
        let mut current = self
            .policy
            .write()
            .unwrap_or_else(|error| error.into_inner());
        // Old requests keep restoring through the deterministic LRU; a mode
        // change only starts a new epoch so old response IDs cannot authorize
        // against the new runtime.
        if current.as_ref().map(|policy| policy.enabled).ok() != Some(policy.enabled) {
            self.epoch.fetch_add(1, Ordering::Relaxed);
        }
        *current = Ok(policy);
    }

    pub(crate) fn enabled(&self) -> bool {
        self.policy
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(|policy| policy.enabled)
            .unwrap_or(true)
    }

    /// Rule-based redaction without request state, for log lines that must
    /// never fall back to raw request text. Known values come from a read-only
    /// snapshot; tokens generated here stay in a throwaway map and never
    /// pollute the production LRU used by live requests.
    pub(crate) fn redact_log_text(&self, text: &str) -> String {
        let Ok(policy) = self
            .policy
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        else {
            return "[privacy: text omitted]".into();
        };
        let originals = self
            .mappings
            .lock()
            .map(|mapping| mapping.snapshot_pairs())
            .unwrap_or_default();
        let Ok(text) = redact_known_values(text, &originals) else {
            return "[privacy: text omitted]".into();
        };
        let request = PrivacyRequest {
            policy,
            mappings: Arc::new(Mutex::new(GlobalMappings::default())),
            responses: Arc::new(Mutex::new(ResponseStore::default())),
            key: self.key.clone(),
            namespace: String::new(),
            session: None,
            previous: None,
            cli_key: GatewayCliKey::Codex,
            state: Arc::new(Mutex::new(RequestState::default())),
        };
        request
            .redact_text(&text, false)
            .unwrap_or_else(|_| "[privacy: text omitted]".into())
    }

    pub(crate) fn begin(
        &self,
        cli: &str,
        headers: &[(String, String)],
        body: &[u8],
        connection: Option<&str>,
    ) -> Result<Option<PrivacyRequest>, String> {
        let (policy, epoch) = {
            let current = self
                .policy
                .read()
                .unwrap_or_else(|error| error.into_inner());
            (current.clone()?, self.epoch.load(Ordering::Relaxed))
        };
        if !policy.enabled {
            return Ok(None);
        }
        let value: Value = serde_json::from_slice(body)
            .map_err(|_| "privacy_request_invalid: expected a JSON request")?;
        if !value.is_object() {
            return Err("privacy_request_invalid: expected a JSON object".into());
        }
        let header = |names: &[&str]| {
            headers
                .iter()
                .find(|(name, value)| {
                    !value.trim().is_empty()
                        && names.iter().any(|key| name.eq_ignore_ascii_case(key))
                })
                .map(|(_, value)| value.as_str())
        };
        let namespace = format!(
            "{epoch}:{cli}:{:x}",
            Sha256::digest(header(&["authorization", "x-api-key"]).unwrap_or_default())
        );
        let turn_metadata = header(&["x-codex-turn-metadata"])
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        let session = header(&[
            "session_id",
            "x-ai-toolbox-session-id",
            "x-session-id",
            "x-conversation-id",
            "chatgpt-conversation-id",
        ])
        .or_else(|| {
            value
                .pointer("/metadata/session_id")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            value
                .pointer("/metadata/conversation_id")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            turn_metadata
                .as_ref()
                .and_then(|value| value.get("session_id"))
                .and_then(Value::as_str)
        })
        .or(connection)
        .filter(|id| !id.is_empty())
        .map(|id| format!("{namespace}:{:x}", Sha256::digest(id)));
        let previous = value
            .get("previous_response_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let cli_key = cli_key_from_route_key(cli);
        Ok(Some(PrivacyRequest {
            policy,
            mappings: self.mappings.clone(),
            responses: self.responses.clone(),
            key: self.key.clone(),
            namespace,
            session,
            previous,
            cli_key,
            state: Arc::new(Mutex::new(RequestState::default())),
        }))
    }
}

#[derive(Default)]
struct RequestState {
    provider: String,
    previous_authorized: bool,
    matched_tokens: HashSet<String>,
    detail: PrivacyDetail,
    usage: TokenUsage,
    usage_provider_type: Option<String>,
    /// Set once an Anthropic `message_delta` snapshot replaced the accumulated
    /// input count, so a repeat of that input may still bring final cache
    /// counters (see `TokenUsage::apply_snapshot`).
    usage_input_from_delta: bool,
    /// Set once an Anthropic `message_start` reported a positive input count.
    /// Until then the start is a placeholder, so any positive delta may fill it.
    usage_start_input_authoritative: bool,
    /// Set when the observed bytes came from our own conversion layer; its
    /// `message_start` usage is a fixed placeholder, not an upstream estimate.
    usage_gateway_generated: bool,
}

#[derive(Clone)]
pub(crate) struct PrivacyRequest {
    policy: Arc<CompiledPolicy>,
    mappings: Arc<Mutex<GlobalMappings>>,
    responses: Arc<Mutex<ResponseStore>>,
    key: Arc<[u8; PRIVACY_KEY_BYTES]>,
    namespace: String,
    session: Option<String>,
    previous: Option<String>,
    cli_key: GatewayCliKey,
    state: Arc<Mutex<RequestState>>,
}

impl PrivacyRequest {
    pub(crate) fn prepare(&self, body: &[u8], provider: &str) -> Result<Vec<u8>, String> {
        {
            let mut state = self.state.lock().map_err(|_| "privacy_state_unavailable")?;
            if self.previous.is_some() && !state.provider.is_empty() && state.provider != provider {
                return Err("privacy_history_provider_changed: start a new conversation".into());
            }
            if let Some(previous) = &self.previous {
                if !state.previous_authorized {
                    self.responses
                        .lock()
                        .map_err(|_| "privacy_state_unavailable")?
                        .authorize(
                            &format!("{}:{provider}:{previous}", self.namespace),
                            self.session.as_deref(),
                            provider,
                        )?;
                    state.previous_authorized = true;
                }
            }
            state.provider = provider.to_string();
        }
        self.transform_body(body, false)
    }

    pub(crate) fn restore(&self, body: &[u8]) -> Result<Vec<u8>, String> {
        self.transform_body(body, true)
    }

    fn transform_body(&self, body: &[u8], restoring: bool) -> Result<Vec<u8>, String> {
        if body.is_empty() {
            return Ok(body.to_vec());
        }
        let mut value: Value =
            serde_json::from_slice(body).map_err(|_| "privacy_payload_invalid: expected JSON")?;
        let changed = self.transform_value(&mut value, restoring)?;
        if changed {
            serde_json::to_vec(&value).map_err(|_| "privacy_payload_invalid".into())
        } else {
            Ok(body.to_vec())
        }
    }

    pub(crate) fn transform_value(
        &self,
        value: &mut Value,
        restoring: bool,
    ) -> Result<bool, String> {
        let mut ops = RequestOps { request: self };
        payload::transform(value, &mut ops, restoring)
    }

    pub(crate) fn redact_text(&self, text: &str, credential: bool) -> Result<String, String> {
        let matches = self.policy.matches(text, credential)?;
        let mut state = self.state.lock().map_err(|_| "privacy_state_unavailable")?;
        let mut mapping = self
            .mappings
            .lock()
            .map_err(|_| "privacy_state_unavailable")?;
        let key: &[u8] = &self.key[..];
        let mut selected = matches
            .iter()
            .map(|(start, end, rule)| (*start, *end, (*rule).to_string()))
            .collect::<Vec<_>>();
        if !credential {
            let blocked = placeholder_ranges(text)
                .into_iter()
                .chain(selected.iter().map(|(start, end, _)| (*start, *end)))
                .chain(self.policy.allowlist_ranges(text))
                .collect::<Vec<_>>();
            for (start, end, original) in mapping.known_spans(text, &blocked) {
                // A value the user explicitly allowlisted must not come back
                // through the known-values LRU.
                if self.policy.allowlisted(&original) {
                    continue;
                }
                if selected.len() >= MAX_MATCHES {
                    return Err("privacy_match_limit".into());
                }
                selected.push((start, end, "known_values".to_string()));
            }
        }
        selected.sort_by_key(|(start, _, _)| *start);
        let mut out = String::new();
        let mut offset = 0;
        for (start, end, rule) in selected {
            out.push_str(&text[offset..start]);
            let token = mapping.token_for(key, &text[start..end])?;
            if state.matched_tokens.insert(token.clone()) {
                state.detail.matched_values += 1;
                *state.detail.rules.entry(rule).or_default() += 1;
            }
            out.push_str(&token);
            offset = end;
        }
        out.push_str(&text[offset..]);
        Ok(out)
    }

    /// Request-side signed blocks may only be reverted to the placeholders
    /// that signed them; running generic rules would invalidate the signature.
    pub(crate) fn remap_known_values(&self, text: &str) -> Result<String, String> {
        let mapping = self
            .mappings
            .lock()
            .map_err(|_| "privacy_state_unavailable")?;
        let blocked = placeholder_ranges(text);
        let spans = mapping.known_spans(text, &blocked);
        if spans.is_empty() {
            return Ok(text.to_string());
        }
        let mut out = String::new();
        let mut offset = 0;
        for (start, end, original) in spans {
            let token = mapping
                .by_original
                .get(&original)
                .cloned()
                .unwrap_or_else(|| text[start..end].to_string());
            out.push_str(&text[offset..start]);
            out.push_str(&token);
            offset = end;
        }
        out.push_str(&text[offset..]);
        Ok(out)
    }

    /// Partial tokens are held only by the event restorer, never emitted to the client.
    pub(crate) fn restore_text(
        &self,
        text: &str,
        json_fragment: bool,
    ) -> Result<(String, usize), String> {
        if !text.contains("AITB") {
            return Ok((text.to_string(), 0));
        }
        let mut state = self.state.lock().map_err(|_| "privacy_state_unavailable")?;
        let mut mapping = self
            .mappings
            .lock()
            .map_err(|_| "privacy_state_unavailable")?;
        let mut out = String::new();
        let mut offset = 0;
        let mut count = 0;
        while let Some(start) = next_placeholder_start(text, offset) {
            out.push_str(&text[offset..start]);
            match parse_placeholder(text, start) {
                PlaceholderParse::Valid { end, token } => {
                    let original = mapping.original_for(&token).ok_or(
                        "privacy_token_unknown: mapping unavailable; start a new conversation",
                    )?;
                    if json_fragment {
                        let escaped = serde_json::to_string(&original)
                            .map_err(|_| "privacy_payload_invalid")?;
                        out.push_str(&escaped[1..escaped.len() - 1]);
                    } else {
                        out.push_str(&original);
                    }
                    count += 1;
                    offset = end;
                }
                PlaceholderParse::Incomplete | PlaceholderParse::NotPlaceholder { consumed: 0 } => {
                    // A literal prefix is ordinary text, not a malformed token.
                    out.push_str(&text[start..]);
                    offset = text.len();
                }
                PlaceholderParse::NotPlaceholder { consumed } => {
                    offset = start + consumed;
                    out.push_str(&text[start..offset]);
                }
            }
        }
        out.push_str(&text[offset..]);
        state.detail.restored_values += count;
        Ok((out, count))
    }

    pub(crate) fn remember_response(&self, value: &Value) {
        let response = value.get("response").unwrap_or(value);
        let Some(id) = response.get("id").and_then(Value::as_str) else {
            return;
        };
        if id.len() > 512 {
            return;
        }
        let Ok(state) = self.state.lock() else {
            return;
        };
        if state.provider.is_empty() {
            return;
        }
        let Ok(mut store) = self.responses.lock() else {
            return;
        };
        store.remember(
            format!("{}:{}:{id}", self.namespace, state.provider),
            self.session.clone(),
        );
    }

    pub(crate) fn observe_usage(&self, bytes: &[u8]) {
        if let Ok(mut state) = self.state.lock() {
            let start_placeholder = anthropic_start_input_placeholder_bytes(bytes);
            if let Some(placeholder) = start_placeholder {
                state.usage_start_input_authoritative = !placeholder;
            }
            // Converted streams start with a client-facing request estimate;
            // drop the usage (keep the id) so it never enters recorded totals.
            let sanitized_bytes;
            let bytes = if state.usage_gateway_generated && start_placeholder.is_some() {
                sanitized_bytes = strip_message_start_usage_bytes(bytes);
                sanitized_bytes.as_deref().unwrap_or(bytes)
            } else {
                bytes
            };
            let usage = from_response_body_with_provider_type(
                self.cli_key,
                state.usage_provider_type.as_deref(),
                bytes,
            );
            // The redactor sees one SSE `data` payload at a time, so the
            // collector never gets to fold an Anthropic cumulative
            // `message_delta` into its `message_start` estimate; apply the same
            // rule here instead of max-merging the two snapshots.
            if !state.usage_gateway_generated && is_anthropic_cumulative_usage_snapshot_bytes(bytes)
            {
                let input_from_delta = state.usage_input_from_delta;
                let start_input_placeholder = !state.usage_start_input_authoritative;
                state.usage_input_from_delta |=
                    state
                        .usage
                        .apply_snapshot(usage, input_from_delta, start_input_placeholder);
            } else {
                state.usage.merge_max(usage);
            }
        }
    }

    /// Mark the observed stream as produced by our own conversion layer, whose
    /// `message_start` usage is a fixed placeholder rather than an upstream
    /// estimate. Must be set before the stream is wrapped.
    pub(crate) fn set_usage_gateway_generated(&self, gateway_generated: bool) {
        if let Ok(mut state) = self.state.lock() {
            state.usage_gateway_generated = gateway_generated;
        }
    }

    pub(crate) fn set_usage_provider(&self, provider_type: Option<String>) {
        if let Ok(mut state) = self.state.lock() {
            state.usage_provider_type = provider_type;
        }
    }

    pub(crate) fn usage(&self) -> TokenUsage {
        self.state
            .lock()
            .map(|state| state.usage.clone())
            .unwrap_or_default()
    }

    pub(crate) fn fail(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.detail.failed = true;
        }
    }

    pub(crate) fn detail(&self) -> PrivacyDetail {
        self.state
            .lock()
            .map(|state| state.detail.clone())
            .unwrap_or_else(|_| PrivacyDetail {
                failed: true,
                ..Default::default()
            })
    }

    /// Logs are independent copies; truncated/invalid payloads must never fall back to plaintext.
    pub(crate) fn log_body(&self, body: &[u8], original_len: u64) -> String {
        if (body.len() as u64) < original_len {
            return "[privacy: truncated body omitted]".into();
        }
        let preview = self.isolated();
        let originals = self.known_values();
        let mut redact = |text: &str, credential: bool| {
            let text = redact_known_values(text, &originals)?;
            preview.redact_text(&text, credential)
        };
        if let Ok(mut value) = serde_json::from_slice::<Value>(body) {
            let mut ops = payload::ClosureOps::new(&mut redact);
            if payload::transform_business(&mut value, &mut ops, true).is_ok() {
                return value.to_string();
            }
        } else if let Ok(log) = stream::redact_log(body, &mut redact) {
            return log;
        }
        "[privacy: unparseable or incomplete body omitted]".into()
    }

    fn known_values(&self) -> Vec<(String, String)> {
        self.mappings
            .lock()
            .map(|mapping| mapping.snapshot_pairs())
            .unwrap_or_default()
    }

    pub(crate) fn log_text(&self, text: &str) -> String {
        redact_known_values(text, &self.known_values())
            .and_then(|text| self.isolated().redact_text(&text, false))
            .unwrap_or_else(|_| "[privacy: text omitted]".into())
    }

    fn isolated(&self) -> Self {
        Self {
            policy: self.policy.clone(),
            // Logging runs in its own throwaway map: otherwise every fresh
            // secret found in a log would enter the production known-values LRU
            // and start rewriting later request text.
            mappings: Arc::new(Mutex::new(GlobalMappings::default())),
            responses: Arc::new(Mutex::new(ResponseStore::default())),
            key: self.key.clone(),
            namespace: String::new(),
            session: None,
            previous: None,
            cli_key: self.cli_key,
            state: Arc::new(Mutex::new(RequestState::default())),
        }
    }
}

struct RequestOps<'a> {
    request: &'a PrivacyRequest,
}

impl payload::TextOps for RequestOps<'_> {
    fn redact(&mut self, text: &str, credential: bool) -> Result<String, String> {
        self.request.redact_text(text, credential)
    }

    fn remap_known(&mut self, text: &str) -> Result<String, String> {
        self.request.remap_known_values(text)
    }

    fn restore(&mut self, text: &str) -> Result<String, String> {
        self.request
            .restore_text(text, false)
            .map(|restored| restored.0)
    }
}

#[derive(Serialize)]
pub struct PrivacyPreview {
    pub redacted: String,
    pub restored: String,
    pub detail: PrivacyDetail,
}

pub(crate) fn preview(rules: PrivacyRules, text: String) -> Result<PrivacyPreview, String> {
    if text.len() > 64 * 1024 {
        return Err("privacy_preview_limit: at most 64 KiB".into());
    }
    let runtime = PrivacyRuntime::new(None, None);
    runtime.publish(CompiledPolicy::compile(&PrivacySettings {
        enabled: true,
        rules,
    })?);
    let request = runtime
        .begin("preview", &[], b"{}", None)?
        .ok_or("privacy_preview_unavailable")?;
    let redacted = request.redact_text(&text, false)?;
    let restored = request.restore_text(&redacted, false)?.0;
    Ok(PrivacyPreview {
        redacted,
        restored,
        detail: request.detail(),
    })
}

/// Caller serializes the entire read/compile/save/publish operation with the manager lock.
pub(crate) fn update_settings(
    db: &SqliteDbState,
    update: PrivacySettingsUpdate,
) -> Result<(PrivacySettings, Arc<CompiledPolicy>), String> {
    let mut settings = load_settings(db)?;
    let validate_rules = update.rules.is_some();
    if let Some(enabled) = update.enabled {
        settings.enabled = enabled;
    }
    if let Some(rules) = update.rules {
        settings.rules = rules;
    }
    let policy = if !settings.enabled && !validate_rules {
        CompiledPolicy::disabled()
    } else {
        CompiledPolicy::compile(&settings)?
    };
    config::save_settings(db, &settings)?;
    Ok((settings, policy))
}

#[cfg(test)]
mod extra_tests;
#[cfg(test)]
mod tests;
