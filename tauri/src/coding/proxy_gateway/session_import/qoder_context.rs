//! Read-only Qoder Desktop metadata context shared across transcript splitting,
//! legacy IDE deduplication, and background fork log attribution.
//!
//! New Qoder Desktop builds write `chat_sessions`, `chat_session_messages`, and
//! `skill_evolution_suggestions` to `<profile>/main.sqlite`
//! (`com.qoder.app.stable` internationally, `com.qodercn.app.stable` for CN),
//! while older builds wrote `chat_session`/`chat_message` to
//! `SharedClientCache/cache/db/local.db`. Loading this context once per sync
//! job lets transcript parsers stay pure (required for plugin source readers)
//! and avoids reopening SQLite per transcript file.

use super::{qoder_ide, GatewayUsageTool};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Metadata for one session recorded in `com.qoder*.app.stable/main.sqlite`.
#[derive(Clone, Debug, Default)]
pub(super) struct QoderMainSessionMeta {
    pub cwd: Option<String>,
    pub model: Option<String>,
}

/// One row from `skill_evolution_suggestions`, used to map
/// `skill-evolution-fork` log completions back to their `source_session_id`.
#[derive(Clone, Debug)]
pub(super) struct SkillEvolutionSuggestion {
    pub source_session_id: String,
    pub created_at_ms: i64,
}

/// Optional per-turn credits/tokens observed in `main.sqlite`'s
/// `chat_session_messages`.
///
/// The desktop client populates `turn_credits` lazily via server prefetch/hover,
/// so it is neither complete nor authoritative over transcript明细; kept as
/// reconciliation metadata rather than synthesized into duplicate request rows.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(super) struct MainTurnCreditsSummary {
    pub session_id: String,
    pub turn_id: Option<String>,
    pub request_set_id: Option<String>,
    pub turn_credits: Option<f64>,
    pub turn_total_tokens: Option<u64>,
}

/// Cross-source context loaded once per Qoder edition during a sync pass.
#[derive(Clone, Debug, Default)]
pub(super) struct QoderAppContext {
    /// Session IDs confirmed to belong to Qoder Desktop App
    /// (`main.sqlite.chat_sessions` ∪ legacy `local.db`).
    pub app_session_ids: HashSet<String>,
    /// Session metadata keyed by `session_id` from `main.sqlite`.
    pub main_sessions: HashMap<String, QoderMainSessionMeta>,
    /// Sorted by `created_at_ms` ascending for nearest-neighbor time-window lookup.
    pub skill_evolution_suggestions: Vec<SkillEvolutionSuggestion>,
    /// Per-session turn credit/token summaries observed in `main.sqlite`.
    pub main_turn_summaries: HashMap<String, Vec<MainTurnCreditsSummary>>,
    /// Provider request IDs already recorded in legacy `local.db`
    /// (`chat_message.request_id`), preventing double counting if an older
    /// session spans both `local.db` and `.qoder/projects`.
    pub legacy_request_ids: HashSet<String>,
    /// Whether at least one `main.sqlite` database was discovered for this edition.
    pub has_main_database: bool,
}

impl QoderAppContext {
    pub(super) fn is_app_session(&self, session_id: &str) -> bool {
        self.app_session_ids.contains(session_id)
    }

    pub(super) fn session_cwd(&self, session_id: &str) -> Option<&str> {
        self.main_sessions
            .get(session_id)
            .and_then(|meta| meta.cwd.as_deref())
            .filter(|cwd| !cwd.trim().is_empty())
    }

    pub(super) fn session_model(&self, session_id: &str) -> Option<&str> {
        self.main_sessions
            .get(session_id)
            .and_then(|meta| meta.model.as_deref())
            .filter(|model| !model.trim().is_empty())
    }

    pub(super) fn has_legacy_request(&self, provider_request_id: &str) -> bool {
        self.legacy_request_ids.contains(provider_request_id)
    }

    /// Match a `skill-evolution-fork` completion timestamp to its originating
    /// session via `skill_evolution_suggestions.created_at`.
    ///
    /// Returns `None` when no suggestion falls within `±window_ms` or when two
    /// distinct sessions tie at the exact same minimal delta.
    pub(super) fn match_skill_evolution_session(
        &self,
        completed_at_ms: i64,
        window_ms: i64,
    ) -> Option<&str> {
        let mut best: Option<(i64, &str)> = None;
        let mut ambiguous = false;
        for suggestion in &self.skill_evolution_suggestions {
            let delta = (suggestion.created_at_ms - completed_at_ms).abs();
            if delta > window_ms {
                continue;
            }
            match best {
                None => {
                    best = Some((delta, suggestion.source_session_id.as_str()));
                    ambiguous = false;
                }
                Some((best_delta, best_session)) if delta < best_delta => {
                    best = Some((delta, suggestion.source_session_id.as_str()));
                    ambiguous = false;
                    let _ = best_session;
                }
                Some((best_delta, best_session))
                    if delta == best_delta && best_session != suggestion.source_session_id =>
                {
                    ambiguous = true;
                }
                _ => {}
            }
        }
        (!ambiguous).then(|| best.map(|(_, session)| session)).flatten()
    }
}

/// Companion Desktop App tool key for a Qoder CLI edition.
pub(super) fn ide_tool_for(tool: GatewayUsageTool) -> GatewayUsageTool {
    match tool {
        GatewayUsageTool::QoderCli | GatewayUsageTool::QoderIde => GatewayUsageTool::QoderIde,
        GatewayUsageTool::QoderCliCn | GatewayUsageTool::QoderIdeCn => GatewayUsageTool::QoderIdeCn,
        other => other,
    }
}

/// Profile directory name for the new `main.sqlite` desktop store.
///
/// Verified on Windows/macOS: international uses `com.qoder.app.stable` and CN
/// uses `com.qodercn.app.stable` (no dot/hyphen between `qoder` and `cn`,
/// matching `QODERCN_CONFIG_DIR`).
fn main_db_profile_names(tool: GatewayUsageTool) -> &'static [&'static str] {
    match tool {
        GatewayUsageTool::QoderCli | GatewayUsageTool::QoderIde => &["com.qoder.app.stable"],
        GatewayUsageTool::QoderCliCn | GatewayUsageTool::QoderIdeCn => {
            &["com.qodercn.app.stable", "com.qoder.cn.app.stable"]
        }
        _ => &[],
    }
}

/// Locate existing `main.sqlite` files for one Qoder edition across platforms.
pub(super) fn main_database_paths(tool: GatewayUsageTool) -> Vec<PathBuf> {
    let profiles = main_db_profile_names(tool);
    if profiles.is_empty() {
        return Vec::new();
    }
    let mut paths = Vec::new();
    for profile in profiles {
        for variable in ["APPDATA", "LOCALAPPDATA"] {
            let Some(base) = std::env::var_os(variable) else {
                continue;
            };
            let path = PathBuf::from(base).join(profile).join("main.sqlite");
            if path.is_file() {
                paths.push(path);
            }
        }
        if let Some(home) = dirs::home_dir() {
            for candidate in [
                home.join("Library/Application Support")
                    .join(profile)
                    .join("main.sqlite"),
                home.join(".config").join(profile).join("main.sqlite"),
            ] {
                if candidate.is_file() {
                    paths.push(candidate);
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

/// Load Qoder Desktop context from the host's discovered databases for `tool`.
pub(super) fn load_context(tool: GatewayUsageTool) -> QoderAppContext {
    let main_dbs = main_database_paths(tool);
    let legacy_dbs = qoder_ide::database_paths(ide_tool_for(tool));
    load_context_from_paths(&main_dbs, &legacy_dbs)
}

/// Load Qoder Desktop context from explicit database paths (used by both
/// production discovery and deterministic fixture tests).
pub(super) fn load_context_from_paths(
    main_dbs: &[PathBuf],
    legacy_dbs: &[PathBuf],
) -> QoderAppContext {
    let mut ctx = QoderAppContext::default();
    for path in main_dbs {
        if !path.is_file() {
            continue;
        }
        ctx.has_main_database = true;
        if let Err(error) = merge_main_database(path, &mut ctx) {
            log::warn!(
                "Failed to read Qoder main database {}: {error}",
                path.display()
            );
        }
    }
    for path in legacy_dbs {
        if !path.is_file() {
            continue;
        }
        if let Err(error) = merge_legacy_database(path, &mut ctx) {
            log::warn!(
                "Failed to read Qoder legacy database {}: {error}",
                path.display()
            );
        }
    }
    ctx.skill_evolution_suggestions
        .sort_by_key(|entry| entry.created_at_ms);
    ctx
}

fn table_names(source: &Connection) -> Result<HashSet<String>, String> {
    let mut query = source
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .map_err(|error| error.to_string())?;
    let rows = query
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| error.to_string())?
        .collect::<Result<HashSet<_>, _>>()
        .map_err(|error| error.to_string());
    rows
}

fn normalize_epoch_millis(raw: i64) -> i64 {
    if raw > 100_000_000_000 {
        raw
    } else {
        raw.saturating_mul(1000)
    }
}

fn merge_main_database(path: &Path, ctx: &mut QoderAppContext) -> Result<(), String> {
    let source = super::hermes::open_read_only(path)?;
    let tables = table_names(&source)?;

    if tables.contains("chat_sessions") {
        let cols = super::hermes::columns(&source, "chat_sessions")?;
        if cols.contains("session_id") {
            let session_kind = if cols.contains("session_kind") {
                "session_kind"
            } else {
                "NULL"
            };
            let cwd = if cols.contains("cwd") { "cwd" } else { "NULL" };
            let model = if cols.contains("model") {
                "model"
            } else {
                "NULL"
            };
            let sql = format!(
                "SELECT session_id, {session_kind}, {cwd}, {model}
                 FROM chat_sessions
                 WHERE session_id IS NOT NULL AND TRIM(session_id) != ''"
            );
            let mut stmt = source.prepare(&sql).map_err(|error| error.to_string())?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })
                .map_err(|error| error.to_string())?;
            for row in rows {
                let (session_id, session_kind, cwd, model) =
                    row.map_err(|error| error.to_string())?;
                let session_id = session_id.trim().to_string();
                if session_id.is_empty() {
                    continue;
                }
                ctx.app_session_ids.insert(session_id.clone());
                let meta = QoderMainSessionMeta {
                    cwd: cwd.filter(|s| !s.trim().is_empty()),
                    model: model.filter(|s| !s.trim().is_empty()),
                };
                let _ = session_kind;
                ctx.main_sessions.entry(session_id).or_insert(meta);
            }
        }
    }

    if tables.contains("chat_session_messages") {
        let cols = super::hermes::columns(&source, "chat_session_messages")?;
        let has_turn_credits = cols.contains("turn_credits");
        let has_turn_tokens = cols.contains("turn_total_tokens");
        if cols.contains("session_id") && (has_turn_credits || has_turn_tokens) {
            let turn_id = if cols.contains("turn_id") {
                "turn_id"
            } else {
                "NULL"
            };
            let request_set_id = if cols.contains("turn_credits_request_set_id") {
                "turn_credits_request_set_id"
            } else {
                "NULL"
            };
            let turn_credits = if has_turn_credits {
                "turn_credits"
            } else {
                "NULL"
            };
            let turn_total_tokens = if has_turn_tokens {
                "turn_total_tokens"
            } else {
                "NULL"
            };
            let role_filter = if cols.contains("role") {
                "AND (role IS NULL OR role = 'assistant')"
            } else {
                ""
            };
            let value_filter = match (has_turn_credits, has_turn_tokens) {
                (true, true) => "(turn_credits IS NOT NULL OR turn_total_tokens IS NOT NULL)",
                (true, false) => "turn_credits IS NOT NULL",
                (false, true) => "turn_total_tokens IS NOT NULL",
                (false, false) => unreachable!(),
            };
            let sql = format!(
                "SELECT session_id, {turn_id}, {request_set_id}, {turn_credits}, {turn_total_tokens}
                 FROM chat_session_messages
                 WHERE session_id IS NOT NULL AND TRIM(session_id) != ''
                   AND {value_filter} {role_filter}"
            );
            let mut stmt = source.prepare(&sql).map_err(|error| error.to_string())?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<f64>>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                    ))
                })
                .map_err(|error| error.to_string())?;
            for row in rows {
                let (session_id, turn_id, request_set_id, turn_credits, turn_total_tokens) =
                    row.map_err(|error| error.to_string())?;
                let session_id = session_id.trim().to_string();
                if session_id.is_empty() {
                    continue;
                }
                ctx.app_session_ids.insert(session_id.clone());
                let summary = MainTurnCreditsSummary {
                    session_id: session_id.clone(),
                    turn_id: turn_id.filter(|s| !s.trim().is_empty()),
                    request_set_id: request_set_id.filter(|s| !s.trim().is_empty()),
                    turn_credits: turn_credits.filter(|v| v.is_finite() && *v >= 0.0),
                    turn_total_tokens: turn_total_tokens
                        .and_then(|v| (v > 0).then_some(v as u64)),
                };
                ctx.main_turn_summaries
                    .entry(session_id)
                    .or_default()
                    .push(summary);
            }
        }
    }

    if tables.contains("skill_evolution_suggestions") {
        let cols = super::hermes::columns(&source, "skill_evolution_suggestions")?;
        if cols.contains("source_session_id") && cols.contains("created_at") {
            let mut stmt = source
                .prepare(
                    "SELECT source_session_id, created_at
                     FROM skill_evolution_suggestions
                     WHERE source_session_id IS NOT NULL
                       AND TRIM(source_session_id) != ''
                       AND created_at IS NOT NULL",
                )
                .map_err(|error| error.to_string())?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(|error| error.to_string())?;
            for row in rows {
                let (source_session_id, created_at) = row.map_err(|error| error.to_string())?;
                let source_session_id = source_session_id.trim().to_string();
                if source_session_id.is_empty() || created_at <= 0 {
                    continue;
                }
                ctx.app_session_ids.insert(source_session_id.clone());
                ctx.skill_evolution_suggestions
                    .push(SkillEvolutionSuggestion {
                        source_session_id,
                        created_at_ms: normalize_epoch_millis(created_at),
                    });
            }
        }
    }

    Ok(())
}

fn merge_legacy_database(path: &Path, ctx: &mut QoderAppContext) -> Result<(), String> {
    let source = super::hermes::open_read_only(path)?;
    let tables = table_names(&source)?;

    if tables.contains("chat_session") {
        let cols = super::hermes::columns(&source, "chat_session")?;
        if cols.contains("session_id") {
            let mut stmt = source
                .prepare(
                    "SELECT session_id FROM chat_session
                     WHERE session_id IS NOT NULL AND TRIM(session_id) != ''",
                )
                .map_err(|error| error.to_string())?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|error| error.to_string())?;
            for row in rows {
                let sid = row.map_err(|error| error.to_string())?;
                let sid = sid.trim();
                if !sid.is_empty() {
                    ctx.app_session_ids.insert(sid.to_string());
                }
            }
        }
    }

    if tables.contains("chat_message") {
        let cols = super::hermes::columns(&source, "chat_message")?;
        if cols.contains("session_id") {
            let mut stmt = source
                .prepare(
                    "SELECT DISTINCT session_id FROM chat_message
                     WHERE session_id IS NOT NULL AND TRIM(session_id) != ''",
                )
                .map_err(|error| error.to_string())?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|error| error.to_string())?;
            for row in rows {
                let sid = row.map_err(|error| error.to_string())?;
                let sid = sid.trim();
                if !sid.is_empty() {
                    ctx.app_session_ids.insert(sid.to_string());
                }
            }
        }
        if cols.contains("request_id") {
            let mut stmt = source
                .prepare(
                    "SELECT DISTINCT request_id FROM chat_message
                     WHERE request_id IS NOT NULL AND TRIM(request_id) != ''",
                )
                .map_err(|error| error.to_string())?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|error| error.to_string())?;
            for row in rows {
                let rid = row.map_err(|error| error.to_string())?;
                let rid = rid.trim();
                if !rid.is_empty() {
                    ctx.legacy_request_ids.insert(rid.to_string());
                }
            }
        }
    }

    Ok(())
}
