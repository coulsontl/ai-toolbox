//! Markdown/frontmatter parsing plus local, agent-purge and GitHub imports.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use base64::Engine as _;
use regex::Regex;
use serde_json::{Map, Value};

use crate::db::SqliteDbState;
use crate::plugins::PluginManagerState;

use super::store::{
    get_persona, get_persona_settings, persist_github_mirror, split_frontmatter, upsert_persona,
};
use super::types::{
    AgentPurgeDetection, ParsedPersona, PersonaImportEntry, PersonaImportError,
    PersonaImportResult, PersonaImportSkip, PersonaRecord, DEFAULT_PERSONA_GITHUB_REPO,
    PERSONA_SOURCE_FILE, PERSONA_SOURCE_MANUAL,
};

const IGNORED_PERSONA_FILES: &[&str] = &[
    "readme.md",
    "readme_zh.md",
    "readme.zh.md",
    "readme.zh-cn.md",
    "license.md",
    "licence.md",
    "changelog.md",
    "contributing.md",
    "security.md",
    "active.md",
];

/// A single GitHub import never pulls more than this many markdown files.
pub(super) const MAX_GITHUB_PERSONA_FILES: usize = 100;
/// A single imported markdown file is capped at 512 KiB.
pub(super) const MAX_GITHUB_PERSONA_FILE_BYTES: usize = 512 * 1024;
/// Base64 blob JSON carries the file plus envelope overhead; 1 MiB still
/// bounds it without rejecting a valid 512 KiB document.
const MAX_GITHUB_PERSONA_BLOB_BYTES: usize = 1024 * 1024;

fn is_ignored_persona_file(lower_name: &str) -> bool {
    IGNORED_PERSONA_FILES.contains(&lower_name)
}

fn is_markdown_name(lower_name: &str) -> bool {
    lower_name.ends_with(".md") || lower_name.ends_with(".markdown")
}

fn yaml_to_json(value: serde_yaml::Value) -> Value {
    match value {
        serde_yaml::Value::Null => Value::Null,
        serde_yaml::Value::Bool(value) => Value::Bool(value),
        serde_yaml::Value::Number(value) => {
            if let Some(integer) = value.as_i64() {
                Value::from(integer)
            } else if let Some(integer) = value.as_u64() {
                Value::from(integer)
            } else if let Some(float) = value.as_f64() {
                serde_json::Number::from_f64(float)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            }
        }
        serde_yaml::Value::String(value) => Value::String(value),
        serde_yaml::Value::Sequence(items) => {
            Value::Array(items.into_iter().map(yaml_to_json).collect())
        }
        serde_yaml::Value::Mapping(mapping) => {
            let mut object = Map::new();
            for (key, value) in mapping {
                let key = match key {
                    serde_yaml::Value::String(key) => key,
                    serde_yaml::Value::Bool(key) => key.to_string(),
                    serde_yaml::Value::Number(key) => key.to_string(),
                    _ => continue,
                };
                object.insert(key, yaml_to_json(value));
            }
            Value::Object(object)
        }
        serde_yaml::Value::Tagged(tagged) => yaml_to_json(tagged.value),
    }
}

/// Parse YAML frontmatter with `serde_yaml`.
///
/// Multiline values, quoting, nested maps and lists are honoured; unknown keys
/// are carried into `extra_meta` unchanged by [`parse_persona_markdown`].
fn parse_frontmatter(head: &str) -> HashMap<String, Value> {
    let Ok(serde_yaml::Value::Mapping(mapping)) =
        serde_yaml::from_str::<serde_yaml::Value>(head)
    else {
        return HashMap::new();
    };
    let mut metadata = HashMap::new();
    for (key, value) in mapping {
        let Some(key) = key.as_str() else {
            continue;
        };
        if key.trim().is_empty() {
            continue;
        }
        metadata.insert(key.to_string(), yaml_to_json(value));
    }
    metadata
}

fn sanitize_id_component(value: &str) -> String {
    let mut output = String::new();
    let mut previous_dash = false;
    for character in value.trim().to_ascii_lowercase().chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
            previous_dash = character == '-';
            output.push(character);
        } else if !previous_dash {
            previous_dash = true;
            output.push('-');
        }
    }
    output.trim_matches('-').to_string()
}

/// Frontmatter keys the persona model owns; everything else is kept in
/// `extra_meta` so a round-trip through the importer never drops metadata.
const PERSONA_META_KEYS: &[&str] = &[
    "id",
    "name",
    "title",
    "description",
    "desc",
    "order",
    "harness",
    "model",
];

/// Accept both a YAML list and a single scalar for `harness` / `model`.
fn frontmatter_string_list(value: Option<&Value>) -> Vec<String> {
    let items = match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::String(text)) => {
            let text = text.trim();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![text.to_string()]
            }
        }
        _ => Vec::new(),
    };
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.to_lowercase()))
        .collect()
}

fn persona_extra_meta(metadata: &HashMap<String, Value>) -> Option<Value> {
    let mut extra = Map::new();
    for (key, value) in metadata {
        if !PERSONA_META_KEYS.contains(&key.as_str()) {
            extra.insert(key.clone(), value.clone());
        }
    }
    (!extra.is_empty()).then_some(Value::Object(extra))
}

fn sanitize_persona_id(raw_id: &str, fallback_name: &str) -> String {
    let mut id = sanitize_id_component(raw_id);
    if id.is_empty() || super::store::is_reserved_persona_id(&id) {
        id = sanitize_id_component(fallback_name);
    }
    if id.is_empty() || super::store::is_reserved_persona_id(&id) {
        id = "persona".to_string();
    }
    if !id
        .chars()
        .next()
        .map(|character| character.is_ascii_alphanumeric())
        .unwrap_or(false)
    {
        id = format!("p-{id}");
    }
    if id.len() > 64 {
        id.truncate(64);
    }
    id
}

/// Parse a persona markdown document: YAML frontmatter plus body.
pub fn parse_persona_markdown(raw: &str, fallback_id: &str) -> ParsedPersona {
    let normalized = raw.replace("\r\n", "\n");
    let (head, body) = split_frontmatter(&normalized);
    let metadata = head.map(parse_frontmatter).unwrap_or_default();

    let raw_id = metadata
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_id);
    let id = sanitize_persona_id(raw_id, fallback_id);
    let name = metadata
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| metadata.get("title").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let fallback = fallback_id.trim();
            if fallback.is_empty() {
                id.clone()
            } else {
                fallback.to_string()
            }
        });
    let description = metadata
        .get("description")
        .and_then(Value::as_str)
        .or_else(|| metadata.get("desc").and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let sort_order = metadata.get("order").and_then(Value::as_i64);
    let harness = frontmatter_string_list(metadata.get("harness"));
    let model = frontmatter_string_list(metadata.get("model"));
    let extra_meta = persona_extra_meta(&metadata);

    ParsedPersona {
        id,
        name,
        description,
        sort_order,
        harness,
        model,
        extra_meta,
        body: body.trim().to_string(),
    }
}

enum ImportPersonaOutcome {
    Imported(PersonaImportEntry),
    Skipped(PersonaImportSkip),
}

fn store_parsed_persona(
    db: &SqliteDbState,
    parsed: ParsedPersona,
    source: &str,
    overwrite: bool,
    file: Option<String>,
) -> Result<ImportPersonaOutcome, String> {
    if parsed.body.trim().is_empty() {
        return Ok(ImportPersonaOutcome::Skipped(PersonaImportSkip {
            file,
            reason: "Persona body is empty".to_string(),
            id: Some(parsed.id),
            name: Some(parsed.name),
        }));
    }

    let existing = get_persona(db, &parsed.id)?;
    if existing.is_some() && !overwrite {
        return Ok(ImportPersonaOutcome::Skipped(PersonaImportSkip {
            file,
            reason: "Persona already exists and overwrite is disabled".to_string(),
            id: Some(parsed.id),
            name: Some(parsed.name),
        }));
    }

    let record = PersonaRecord {
        id: parsed.id,
        name: parsed.name,
        description: parsed.description,
        body: parsed.body,
        source: source.to_string(),
        sort_order: parsed.sort_order,
        harness: parsed.harness,
        model: parsed.model,
        extra_meta: parsed.extra_meta,
        created_at: String::new(),
        updated_at: String::new(),
    };
    let saved = upsert_persona(db, record)?;
    Ok(ImportPersonaOutcome::Imported(PersonaImportEntry {
        id: saved.id,
        name: saved.name,
        action: if existing.is_some() {
            "updated"
        } else {
            "created"
        }
        .to_string(),
    }))
}

fn push_import_outcome(
    outcome: Result<ImportPersonaOutcome, String>,
    file: Option<String>,
    result: &mut PersonaImportResult,
) {
    match outcome {
        Ok(ImportPersonaOutcome::Imported(entry)) => result.imported.push(entry),
        Ok(ImportPersonaOutcome::Skipped(skip)) => result.skipped.push(skip),
        Err(error) => result.errors.push(PersonaImportError { file, error }),
    }
}

pub(super) fn import_from_local_dir_with_source(
    db: &SqliteDbState,
    dir_path: &str,
    overwrite: bool,
    source: &str,
) -> Result<PersonaImportResult, String> {
    let directory = PathBuf::from(dir_path.trim());
    if directory.as_os_str().is_empty() {
        return Err("Persona directory cannot be empty".to_string());
    }
    if !directory.is_dir() {
        return Err(format!("Directory does not exist: {}", directory.display()));
    }

    let mut entries = std::fs::read_dir(&directory)
        .map_err(|error| format!("Failed to read directory {}: {error}", directory.display()))?
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.file_name());

    let mut result = PersonaImportResult::default();
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let lower = name.to_lowercase();
        if !is_markdown_name(&lower) {
            continue;
        }
        if lower.starts_with('.') || is_ignored_persona_file(&lower) {
            result.skipped.push(PersonaImportSkip {
                file: Some(name),
                reason: "Ignored file name (documentation or hidden file)".to_string(),
                id: None,
                name: None,
            });
            continue;
        }

        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(error) => {
                result.errors.push(PersonaImportError {
                    file: Some(name),
                    error: format!("Failed to read file: {error}"),
                });
                continue;
            }
        };
        let fallback_id = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_default();
        let parsed = parse_persona_markdown(&raw, &fallback_id);
        let outcome = store_parsed_persona(db, parsed, source, overwrite, Some(name.clone()));
        push_import_outcome(outcome, Some(name), &mut result);
    }

    result.total = result.imported.len();
    Ok(result)
}

pub fn import_from_local_dir(
    db: &SqliteDbState,
    dir_path: &str,
    overwrite: bool,
) -> Result<PersonaImportResult, String> {
    import_from_local_dir_with_source(db, dir_path, overwrite, PERSONA_SOURCE_FILE)
}

/// Resolve the agent-purge data home.
///
/// `AGENT_PURGE_HOME` wins; a relative value is resolved against the current
/// directory. Otherwise `~/.agent-purge` is used.
pub(super) fn resolve_agent_purge_home(
    env_value: Option<&str>,
    home: Option<PathBuf>,
    current_dir: &Path,
) -> Result<PathBuf, String> {
    if let Some(value) = env_value.map(str::trim).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(value);
        return Ok(if path.is_absolute() {
            path
        } else {
            current_dir.join(path)
        });
    }
    home.map(|home| home.join(".agent-purge"))
        .ok_or_else(|| "Cannot determine the user home directory".to_string())
}

pub(super) fn detect_personas_dir(directory: &Path) -> AgentPurgeDetection {
    let mut count = 0;
    if let Ok(entries) = std::fs::read_dir(directory) {
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if is_markdown_name(&name) {
                count += 1;
            }
        }
    }
    AgentPurgeDetection {
        exists: directory.is_dir(),
        path: directory.to_string_lossy().to_string(),
        count,
    }
}

pub fn detect_agent_purge_personas() -> Result<AgentPurgeDetection, String> {
    let current_dir = std::env::current_dir()
        .map_err(|error| format!("Failed to resolve the current directory: {error}"))?;
    let home = dirs::home_dir();
    let home = resolve_agent_purge_home(
        std::env::var("AGENT_PURGE_HOME").ok().as_deref(),
        home,
        &current_dir,
    )?;
    Ok(detect_personas_dir(&home.join("personas")))
}

pub fn import_from_markdown(
    db: &SqliteDbState,
    id: Option<String>,
    name: Option<String>,
    description: Option<String>,
    raw_markdown: &str,
    overwrite: bool,
) -> Result<PersonaImportResult, String> {
    let fallback_id = id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("persona");
    let mut parsed = parse_persona_markdown(raw_markdown, fallback_id);
    if let Some(explicit_id) = id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parsed.id = explicit_id.to_string();
    }
    if let Some(explicit_name) = name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parsed.name = explicit_name.to_string();
    }
    if let Some(explicit_description) = description
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parsed.description = explicit_description.to_string();
    }

    let mut result = PersonaImportResult::default();
    let outcome = store_parsed_persona(db, parsed, PERSONA_SOURCE_MANUAL, overwrite, None);
    push_import_outcome(outcome, None, &mut result);
    result.total = result.imported.len();
    Ok(result)
}

// ---------------------------------------------------------------------------
// GitHub import
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct GitHubPersonaSource {
    pub(super) owner: String,
    pub(super) repo: String,
    pub(super) git_ref: String,
    pub(super) subpath: String,
    pub(super) mirror: String,
    /// The source explicitly named a ref (`owner/repo@ref` or `/tree/<ref>`),
    /// so a 404 must not silently fall back to another branch.
    pub(super) explicit_ref: bool,
}

fn mirror_wrapped_github_url_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"(?i)^(https?://[^/]+)/(https?://github\.com/.+)$")
            .expect("valid mirror-wrapped GitHub URL regex")
    })
}

fn query_mirror_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"[?&][^=]+=$").expect("valid query mirror regex"))
}

fn has_url_scheme(value: &str) -> bool {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX
        .get_or_init(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").expect("valid scheme regex"))
        .is_match(value)
}

/// Parse `owner/repo`, `owner/repo@ref`, `owner/repo/subpath`, a GitHub URL or
/// a mirror-wrapped GitHub URL. An empty source falls back to the built-in
/// repository.
pub(super) fn parse_github_source(source: &str) -> Result<GitHubPersonaSource, String> {
    let raw = source.trim();
    let raw = if raw.is_empty() {
        DEFAULT_PERSONA_GITHUB_REPO
    } else {
        raw
    };

    let mut mirror = String::new();
    let target = match mirror_wrapped_github_url_regex().captures(raw) {
        Some(captures) => {
            mirror = captures
                .get(1)
                .map(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            captures
                .get(2)
                .map(|value| value.as_str())
                .unwrap_or(raw)
                .to_string()
        }
        None => raw.to_string(),
    };

    let owner: String;
    let repo: String;
    let mut git_ref = "main".to_string();
    let mut explicit_ref = false;
    let mut subpath = String::new();

    if target.starts_with("http://") || target.starts_with("https://") {
        let parsed = url::Url::parse(&target)
            .map_err(|error| format!("Failed to parse the GitHub URL: {error}"))?;
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        if !matches!(host.as_str(), "github.com" | "www.github.com") {
            return Err(
                "External imports only support GitHub repositories or local directories"
                    .to_string(),
            );
        }
        let parts: Vec<&str> = parsed
            .path()
            .trim_matches('/')
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() < 2 {
            return Err("Invalid GitHub repository URL".to_string());
        }
        owner = parts[0].to_string();
        repo = parts[1].trim_end_matches(".git").to_string();
        if parts.get(2) == Some(&"tree") && parts.len() > 3 {
            git_ref = parts[3].to_string();
            explicit_ref = true;
            subpath = parts[4..].join("/");
        }
    } else {
        let clean = raw.trim_end_matches(".git");
        let mut pieces = clean.splitn(2, '@');
        let repo_part = pieces.next().unwrap_or_default();
        if let Some(reference) = pieces
            .next()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            git_ref = reference.to_string();
            explicit_ref = true;
        }
        let parts: Vec<&str> = repo_part
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() < 2 {
            return Err(format!(
                "Unrecognized import source '{source}' (specify owner/repo or a local directory path)"
            ));
        }
        owner = parts[0].to_string();
        repo = parts[1].trim_end_matches(".git").to_string();
        if parts.len() > 2 {
            subpath = parts[2..].join("/");
        }
    }

    if owner.is_empty() || repo.is_empty() || owner == "." || repo == "." {
        return Err("Invalid GitHub repository".to_string());
    }

    Ok(GitHubPersonaSource {
        owner,
        repo,
        git_ref,
        subpath,
        mirror,
        explicit_ref,
    })
}

/// Normalize a GitHub mirror to a scheme-qualified base. Placeholder templates
/// (`{url}` / `{encodedUrl}`) and query prefixes (`?url=`) are preserved
/// verbatim except for trimming.
pub(super) fn normalize_github_mirror(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    let candidate = if has_url_scheme(raw) {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let validation_target = candidate
        .replace("{encodedUrl}", "https://github.com/")
        .replace("{url}", "https://github.com/");
    let parsed =
        url::Url::parse(&validation_target).map_err(|_| "Invalid mirror URL".to_string())?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err("The mirror URL must start with http:// or https://".to_string()),
    }
    if candidate.contains("{url}")
        || candidate.contains("{encodedUrl}")
        || query_mirror_regex().is_match(&candidate)
    {
        return Ok(candidate);
    }
    Ok(candidate.trim_end_matches('/').to_string())
}

fn url_encode_component(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        let allowed = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if allowed {
            output.push(byte as char);
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

pub(super) fn apply_github_mirror(target: &str, mirror: &str) -> String {
    let base = mirror.trim();
    if base.is_empty() {
        return target.to_string();
    }
    if base.contains("{encodedUrl}") {
        return base.replace("{encodedUrl}", &url_encode_component(target));
    }
    if base.contains("{url}") {
        return base.replace("{url}", target);
    }
    if target == base || target.starts_with(&format!("{base}/")) {
        return target.to_string();
    }
    if query_mirror_regex().is_match(base) {
        return format!("{base}{}", url_encode_component(target));
    }
    format!("{}/{}", base.trim_end_matches('/'), target)
}

/// Resolve the effective GitHub mirror.
///
/// Priority: a non-empty explicitly passed value, then a mirror embedded in
/// the source string, then the persisted setting. `Some("")` counts as "not
/// specified", matching agent-purge's `mirror || sourceMirror`.
pub(super) fn resolve_github_mirror(
    explicit: Option<&str>,
    source_mirror: &str,
    settings_mirror: &str,
) -> Result<String, String> {
    let raw = match explicit.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => value.to_string(),
        None => {
            if !source_mirror.trim().is_empty() {
                source_mirror.to_string()
            } else {
                settings_mirror.to_string()
            }
        }
    };
    normalize_github_mirror(&raw)
}

pub(super) struct ImportMirrorPlan {
    pub(super) effective: String,
    /// Mirror value to persist after a successful listing; `None` leaves the
    /// stored setting untouched.
    pub(super) persist: Option<String>,
}

/// Resolve the mirror for one import without touching persisted settings.
///
/// Persistence happens only after the GitHub listing request succeeds, so a
/// failed import never pollutes the stored mirror.
pub(super) fn resolve_import_mirror(
    db: &SqliteDbState,
    explicit: Option<&str>,
    clear_mirror: bool,
    source_mirror: &str,
) -> Result<ImportMirrorPlan, String> {
    let stored = get_persona_settings(db)?.github_mirror;
    let settings_mirror = if clear_mirror { "" } else { stored.as_str() };
    let effective = resolve_github_mirror(explicit, source_mirror, settings_mirror)?;
    let explicit_non_empty = explicit
        .map(str::trim)
        .is_some_and(|value| !value.is_empty());
    let persist = if explicit_non_empty {
        Some(effective.clone())
    } else if clear_mirror {
        Some(String::new())
    } else {
        None
    };
    Ok(ImportMirrorPlan { effective, persist })
}

fn github_repo_api_url(source: &GitHubPersonaSource) -> Result<String, String> {
    let mut url = url::Url::parse("https://api.github.com")
        .map_err(|error| format!("Failed to build the GitHub API URL: {error}"))?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| "Failed to build the GitHub API URL".to_string())?;
        segments
            .push("repos")
            .push(&source.owner)
            .push(&source.repo);
    }
    Ok(url.to_string())
}

fn github_contents_api_url(
    source: &GitHubPersonaSource,
    git_ref: &str,
) -> Result<String, String> {
    let mut url = url::Url::parse("https://api.github.com")
        .map_err(|error| format!("Failed to build the GitHub API URL: {error}"))?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| "Failed to build the GitHub API URL".to_string())?;
        segments
            .push("repos")
            .push(&source.owner)
            .push(&source.repo)
            .push("contents");
        for part in source
            .subpath
            .trim_matches('/')
            .split('/')
            .filter(|part| !part.is_empty())
        {
            segments.push(part);
        }
    }
    url.query_pairs_mut().append_pair("ref", git_ref);
    Ok(url.to_string())
}

fn github_token() -> Option<String> {
    ["GITHUB_TOKEN", "GH_TOKEN"].iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

fn github_headers(effective_mirror: &str) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("ai-toolbox-persona-import"),
    );
    headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static("application/vnd.github.v3+json"),
    );
    // Never leak a GitHub token to a third-party mirror.
    if effective_mirror.is_empty() {
        if let Some(token) = github_token() {
            if let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")) {
                headers.insert(reqwest::header::AUTHORIZATION, value);
            }
        }
    }
    headers
}

async fn fetch_default_github_branch(
    client: &reqwest::Client,
    source: &GitHubPersonaSource,
    effective_mirror: &str,
    headers: &reqwest::header::HeaderMap,
) -> Option<String> {
    let url = apply_github_mirror(&github_repo_api_url(source).ok()?, effective_mirror);
    let response = client
        .get(&url)
        .headers(headers.clone())
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let value: Value = response.json().await.ok()?;
    value
        .get("default_branch")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|branch| !branch.is_empty())
        .map(str::to_string)
}

/// Candidate refs for an import without an explicit `@ref`.
///
/// The repository's default branch is tried first, then `main`, then `master`.
pub(super) fn github_ref_candidates(explicit: bool, git_ref: &str, default_branch: Option<String>) -> Vec<String> {
    if explicit {
        return vec![git_ref.to_string()];
    }
    let mut refs = Vec::new();
    if let Some(branch) = default_branch {
        refs.push(branch);
    }
    for fallback in ["main", "master"] {
        if !refs.iter().any(|existing| existing == fallback) {
            refs.push(fallback.to_string());
        }
    }
    refs
}

fn decode_github_blob(blob: &Value) -> Option<String> {
    if blob.get("encoding").and_then(Value::as_str) != Some("base64") {
        return None;
    }
    let encoded = blob.get("content").and_then(Value::as_str)?;
    let cleaned = encoded
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(cleaned)
        .ok()?;
    String::from_utf8(bytes).ok()
}

fn truncate_for_error(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

enum GithubFileFetch {
    Loaded(String),
    TooLarge,
    Unavailable,
}

enum CappedBodyError {
    TooLarge,
    Unavailable,
}

/// Read a response body chunk by chunk, aborting as soon as it exceeds
/// `max_bytes`. `content_length` is only a fast path: a missing or lying
/// header cannot make the read unbounded.
async fn read_response_bytes_capped(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, CappedBodyError> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(CappedBodyError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| CappedBodyError::Unavailable)?
    {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(CappedBodyError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn fetch_github_text(
    client: &reqwest::Client,
    url: &str,
    headers: Option<&reqwest::header::HeaderMap>,
) -> GithubFileFetch {
    let mut request = client.get(url);
    if let Some(headers) = headers {
        request = request.headers(headers.clone());
    } else {
        request = request.header(reqwest::header::USER_AGENT, "ai-toolbox-persona-import");
    }
    let Ok(response) = request.send().await else {
        return GithubFileFetch::Unavailable;
    };
    if !response.status().is_success() {
        return GithubFileFetch::Unavailable;
    }
    match read_response_bytes_capped(response, MAX_GITHUB_PERSONA_FILE_BYTES).await {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => GithubFileFetch::Loaded(text),
            Err(_) => GithubFileFetch::Unavailable,
        },
        Err(CappedBodyError::TooLarge) => GithubFileFetch::TooLarge,
        Err(CappedBodyError::Unavailable) => GithubFileFetch::Unavailable,
    }
}

pub async fn import_from_github(
    manager: &PluginManagerState,
    app: &crate::host::AppHandle,
    source: &str,
    overwrite: bool,
    mirror: Option<&str>,
    clear_mirror: bool,
) -> Result<PersonaImportResult, String> {
    let repository = parse_github_source(source)?;
    let mirror_plan =
        resolve_import_mirror(manager.db(), mirror, clear_mirror, &repository.mirror)?;
    let effective_mirror = mirror_plan.effective;

    let client = manager.http_client().await?;
    let headers = github_headers(&effective_mirror);
    let default_branch = if repository.explicit_ref {
        None
    } else {
        fetch_default_github_branch(&client, &repository, &effective_mirror, &headers).await
    };
    let refs = github_ref_candidates(
        repository.explicit_ref,
        &repository.git_ref,
        default_branch,
    );

    let mut listing: Option<Value> = None;
    let mut last_error = String::new();
    for git_ref in refs {
        let api_url = apply_github_mirror(
            &github_contents_api_url(&repository, &git_ref)?,
            &effective_mirror,
        );
        let response = client
            .get(&api_url)
            .headers(headers.clone())
            .send()
            .await
            .map_err(|error| {
                format!(
                    "Failed to connect to GitHub{}: {error}",
                    if effective_mirror.is_empty() {
                        String::new()
                    } else {
                        format!(" (mirror {effective_mirror})")
                    }
                )
            })?;
        let status = response.status();
        if status.is_success() {
            listing = Some(
                response
                    .json()
                    .await
                    .map_err(|error| format!("Failed to parse the GitHub response: {error}"))?,
            );
            break;
        }
        let body = response.text().await.unwrap_or_default();
        last_error = format!(
            "GitHub API responded with {status} for ref '{git_ref}': {}",
            truncate_for_error(&body, 200)
        );
        if status != reqwest::StatusCode::NOT_FOUND || repository.explicit_ref {
            return Err(last_error);
        }
    }
    let Some(listing) = listing else {
        return Err(if last_error.is_empty() {
            "GitHub API did not return a file listing".to_string()
        } else {
            last_error
        });
    };

    // Persist only after the listing request proved the mirror is usable.
    if let Some(mirror_to_persist) = &mirror_plan.persist {
        persist_github_mirror(manager.db(), mirror_to_persist)?;
        super::refresh_persona_runtime(manager);
        super::emit_persona_changed(app);
    }

    let Some(items) = listing.as_array() else {
        return Err("The GitHub path is not a file listing".to_string());
    };

    let mut result = PersonaImportResult::default();
    let mut attempted_files = 0usize;
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("file") {
            continue;
        }
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let name = name.to_string();
        let lower = name.to_lowercase();
        if !is_markdown_name(&lower) {
            continue;
        }
        if lower.starts_with('.') || is_ignored_persona_file(&lower) {
            result.skipped.push(PersonaImportSkip {
                file: Some(name),
                reason: "Ignored file name (documentation or hidden file)".to_string(),
                id: None,
                name: None,
            });
            continue;
        }
        if attempted_files >= MAX_GITHUB_PERSONA_FILES {
            result.skipped.push(PersonaImportSkip {
                file: Some(name),
                reason: format!(
                    "Exceeds the per-import limit of {MAX_GITHUB_PERSONA_FILES} markdown files"
                ),
                id: None,
                name: None,
            });
            continue;
        }
        attempted_files += 1;

        let mut content: Option<String> = None;
        let mut file_error: Option<String> = None;
        if let Some(download_url) = item.get("download_url").and_then(Value::as_str) {
            let url = apply_github_mirror(download_url, &effective_mirror);
            match fetch_github_text(&client, &url, None).await {
                GithubFileFetch::Loaded(text) => content = Some(text),
                GithubFileFetch::TooLarge => {
                    file_error = Some(format!(
                        "File exceeds the {} KiB per-file limit",
                        MAX_GITHUB_PERSONA_FILE_BYTES / 1024
                    ));
                }
                GithubFileFetch::Unavailable => {}
            }
        }
        if content.is_none() && file_error.is_none() {
            if let Some(git_url) = item.get("git_url").and_then(Value::as_str) {
                let url = apply_github_mirror(git_url, &effective_mirror);
                if let Ok(blob_response) = client.get(&url).headers(headers.clone()).send().await {
                    if blob_response.status().is_success() {
                        match read_response_bytes_capped(
                            blob_response,
                            MAX_GITHUB_PERSONA_BLOB_BYTES,
                        )
                        .await
                        {
                            Ok(bytes) => {
                                if let Ok(blob) = serde_json::from_slice::<Value>(&bytes) {
                                    if let Some(decoded) = decode_github_blob(&blob) {
                                        if decoded.len() > MAX_GITHUB_PERSONA_FILE_BYTES {
                                            file_error = Some(format!(
                                                "File exceeds the {} KiB per-file limit",
                                                MAX_GITHUB_PERSONA_FILE_BYTES / 1024
                                            ));
                                        } else {
                                            content = Some(decoded);
                                        }
                                    }
                                }
                            }
                            Err(CappedBodyError::TooLarge) => {
                                file_error = Some(format!(
                                    "File exceeds the {} KiB per-file limit",
                                    MAX_GITHUB_PERSONA_FILE_BYTES / 1024
                                ));
                            }
                            Err(CappedBodyError::Unavailable) => {}
                        }
                    }
                }
            }
        }
        if let Some(error) = file_error {
            result.errors.push(PersonaImportError {
                file: Some(name),
                error,
            });
            continue;
        }

        let Some(content) = content.filter(|value| !value.trim().is_empty()) else {
            result.errors.push(PersonaImportError {
                file: Some(name),
                error: "Unable to read file content".to_string(),
            });
            continue;
        };

        let fallback_id = Path::new(&name)
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_default();
        let document = parse_persona_markdown(&content, &fallback_id);
        let source_label = format!("github:{}/{}", repository.owner, repository.repo);
        let outcome = store_parsed_persona(
            manager.db(),
            document,
            &source_label,
            overwrite,
            Some(name.clone()),
        );
        push_import_outcome(outcome, Some(name), &mut result);
    }

    result.total = result.imported.len();
    Ok(result)
}
