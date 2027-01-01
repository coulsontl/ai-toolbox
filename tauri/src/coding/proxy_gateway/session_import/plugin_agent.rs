//! Plugin CLI agent session usage (`magpie.agent` + `sessions.usage`).
//!
//! A plugin agent declares its own read-only session roots and exports
//! `collectSessionUsage`. The host runs it inside the same read-only sandbox as
//! `listSessions` and feeds the normalized rows into the regular session ledger
//! (`proxy_request_logs` / `usage_session_state`), so pricing, deduplication,
//! statistics and rollups are shared with every built-in collector.
//!
//! Rows are namespaced as `SESSION:<app_type>:<recordId>`. Uninstalled plugins
//! are never discovered by [`resolve_target_agents`], which is what keeps a
//! rebuild from deleting their historical rows.

use super::*;

use crate::plugins::agent_rt::AgentManifest;
use crate::plugins::agent_sessions::{self, NormalizedAgentUsageRecord};

/// Resolve the plugin agents a sync/rebuild must cover.
///
/// `explicit` is the test seam: production callers pass `None` and the active
/// (installed + enabled) agent list is discovered from the plugin manager.
pub(super) fn resolve_target_agents(
    plugins: Option<&PluginManagerState>,
    explicit: Option<&[AgentManifest]>,
    cli_keys: &[GatewayUsageTool],
) -> Result<Vec<AgentManifest>, String> {
    let agents = match explicit {
        Some(agents) => agents.to_vec(),
        None => match plugins {
            Some(manager) => crate::plugins::agent_commands::active_agents(manager)?,
            None => Vec::new(),
        },
    };
    Ok(agents
        .into_iter()
        .filter(|agent| is_target_agent(agent, cli_keys))
        .collect())
}

fn is_target_agent(agent: &AgentManifest, cli_keys: &[GatewayUsageTool]) -> bool {
    if !agent.session_usage_enabled() {
        return false;
    }
    let tool = crate::coding::proxy_gateway::usage_stats::cli_key_from_app_type(
        &agent.usage_app_type(),
    )
    .unwrap_or(GatewayUsageTool::Agent);
    cli_keys.contains(&tool)
}

/// App types a rebuild may clear.
///
/// Built-in tools contribute their own spelling. Plugin agents contribute their
/// `usage_app_type()` only while they are active and declare `sessions.usage`;
/// rows of an uninstalled plugin are intentionally absent, so the destructive
/// rebuild leaves them untouched.
pub(super) fn app_types_for(
    cli_keys: &[GatewayUsageTool],
    agents: &[AgentManifest],
) -> Vec<String> {
    let mut app_types: Vec<String> = cli_keys
        .iter()
        .filter(|tool| **tool != GatewayUsageTool::Agent)
        .map(|tool| tool.as_str().to_string())
        .collect();
    for agent in agents {
        let app_type = agent.usage_app_type();
        if !app_types.contains(&app_type) {
            app_types.push(app_type);
        }
    }
    app_types
}

/// One agent's sync inputs resolved against the ledger, before the slow
/// read-only `collectSessionUsage` call.
#[derive(Clone)]
pub(super) struct PreparedAgentSync {
    pub agent: AgentManifest,
    pub app_type: String,
    pub source_id: String,
    pub parser_revision: u32,
    pub since_ms: Option<i64>,
}

/// Resolve an agent's ledger watermark and incremental window.
///
/// A changed parser revision, a pending (unsettled) previous pass or a first
/// sync all force a full scan; otherwise the last settled record time is the
/// incremental watermark.
pub(super) fn prepare_agent_sync(
    agent: &AgentManifest,
    old_state: SourceState,
) -> PreparedAgentSync {
    let app_type = agent.usage_app_type();
    let source_id = format!("{app_type}:agent_usage");
    let parser_revision = agent.session_usage_parser_revision();
    let since_ms = if old_state.parser_revision == parser_revision
        && !old_state.pending
        && old_state.modified_nanos > 0
    {
        Some((old_state.modified_nanos / 1_000_000) as i64)
    } else {
        None
    };
    PreparedAgentSync {
        agent: agent.clone(),
        app_type,
        source_id,
        parser_revision,
        since_ms,
    }
}

/// Read-only collection. Deliberately performs no ledger or database write;
/// the caller may run this while holding no global writer lock.
///
/// The optional manager lets the agent's active `SourceReader` serve its
/// transcript roots; without one the sandbox reads declared files itself.
/// The whole run shares one reader session and one compiled module.
pub(super) fn collect_prepared_agent(
    prepared: &PreparedAgentSync,
    plugins: Option<&PluginManagerState>,
    now: i64,
    rebuild: bool,
) -> Result<agent_sessions::AgentUsageCollection, String> {
    let total_budget = if rebuild {
        agent_sessions::USAGE_REBUILD_TOTAL_BUDGET
    } else {
        agent_sessions::USAGE_SYNC_TOTAL_BUDGET
    };
    agent_sessions::collect_agent_session_usage_paged(
        &prepared.agent,
        prepared.since_ms,
        now * 1000,
        plugins,
        total_budget,
    )
}

/// Import every target agent's usage. Each agent is independent: a failure
/// only bumps `failed_files` and is logged once per distinct message.
///
/// Used by rebuilds and tests, where prepare -> collect -> commit runs inline.
/// The normal 60-second/manual import splits the same three steps so the slow
/// read-only collection happens outside the global writer lock.
pub(super) fn sync_agent_usage(
    db: &SqliteDbState,
    plugins: Option<&PluginManagerState>,
    agents: &[AgentManifest],
    ledger: &mut LazyLedger,
    now: i64,
    rebuild: bool,
    result: &mut GatewaySessionUsageImportResult,
) {
    for agent in agents {
        let source_id = format!("{}:agent_usage", agent.usage_app_type());
        let old_state = match load_single_state(db, &source_id) {
            Ok(state) => state.unwrap_or_default(),
            Err(error) => {
                report_agent_failure(&source_id, &agent.id, &error, result);
                continue;
            }
        };
        let prepared = prepare_agent_sync(agent, old_state);
        let collection = match collect_prepared_agent(&prepared, plugins, now, rebuild) {
            Ok(collection) => collection,
            Err(error) => {
                report_agent_failure(&prepared.source_id, &prepared.agent.id, &error, result);
                continue;
            }
        };
        let fresh_state = match ledger.load_one(&prepared.source_id) {
            Ok(state) => state,
            Err(error) => {
                report_agent_failure(&prepared.source_id, &prepared.agent.id, &error, result);
                continue;
            }
        };
        commit_prepared_agent(
            db,
            &prepared,
            collection,
            fresh_state,
            ledger,
            now,
            result,
        );
    }
}

/// Short transaction: persist one prepared agent's collected rows and advance
/// its ledger watermark. The strict watermark invariant is preserved: a
/// truncated run lands its rows but never advances the watermark, and a
/// parser-revision change restarts the window from zero.
pub(super) fn commit_prepared_agent(
    db: &SqliteDbState,
    prepared: &PreparedAgentSync,
    collection: agent_sessions::AgentUsageCollection,
    old_state: SourceState,
    ledger: &mut LazyLedger,
    now: i64,
    result: &mut GatewaySessionUsageImportResult,
) {
    let PreparedAgentSync {
        agent,
        app_type,
        source_id,
        parser_revision,
        ..
    } = prepared;
    // The caller loads the freshest ledger state under `sync_mutex` so an
    // earlier concurrent sync's committed records and watermark cannot be
    // overwritten by a snapshot taken before waiting on the collection lock.
    let old_state = &old_state;
    if collection.truncated {
        log::warn!(
            "Plugin agent '{}' usage collection was truncated after {} page(s); keeping the \
             previous watermark and retrying the remaining records next sync",
            agent.id,
            collection.pages
        );
    }

    let settled_before = now.saturating_sub(SESSION_SETTLE_SECONDS);
    // `modified_nanos` follows the file-ledger meaning (nanoseconds); the
    // incremental `since_ms` is derived by dividing it by 1_000_000.
    let mut max_settled_nanos = 0u64;
    let mut records = Vec::with_capacity(collection.records.len());
    for record in collection.records {
        if record.created_at <= settled_before {
            max_settled_nanos =
                max_settled_nanos.max((record.created_at as u64).saturating_mul(1_000_000_000));
        }
        records.push(to_usage_record(app_type, record));
    }
    // A truncated run still lands the rows it did collect (they are idempotent
    // by request id), but it must never advance the watermark: doing so would
    // skip every record the plugin could not deliver this time. A revision
    // change starts over from zero, exactly like the untruncated path.
    let (next_modified_nanos, next_pending) = if collection.truncated {
        let kept = if old_state.parser_revision == *parser_revision {
            old_state.modified_nanos
        } else {
            0
        };
        (kept, true)
    } else if old_state.parser_revision == *parser_revision {
        (old_state.modified_nanos.max(max_settled_nanos), false)
    } else {
        (max_settled_nanos, false)
    };
    let next_state = SourceState {
        cost_reconciliation_fingerprint: old_state.cost_reconciliation_fingerprint.clone(),
        cost_reconciliation_sources: old_state.cost_reconciliation_sources.clone(),
        cumulative_usage: old_state.cumulative_usage.clone(),
        parser_revision: *parser_revision,
        modified_nanos: next_modified_nanos,
        size: old_state.size,
        pending: next_pending,
        records: old_state.records.clone(),
        codex_snapshots: Vec::new(),
        ..Default::default()
    };
    match persist_records(db, source_id, next_state, records, ledger, now) {
        Ok((_state, changes)) => {
            source_failures().clear(source_id);
            result.merge(changes);
        }
        Err(error) => report_agent_failure(source_id, &agent.id, &error, result),
    }
}

pub(super) fn report_agent_failure(
    source_id: &str,
    agent_id: &str,
    error: &str,
    result: &mut GatewaySessionUsageImportResult,
) {
    result.failed_files += 1;
    let message = format!("Skipping plugin agent '{agent_id}' session usage: {error}");
    if source_failures().should_log(source_id, &message) {
        log::warn!("{message}");
    }
}

fn to_usage_record(app_type: &str, record: NormalizedAgentUsageRecord) -> SessionUsageRecord {
    let cli_key = crate::coding::proxy_gateway::usage_stats::cli_key_from_app_type(app_type)
        .unwrap_or(GatewayUsageTool::Agent);
    let granularity = match record.granularity.as_str() {
        "turn" => SessionUsageGranularity::Turn,
        "session" => SessionUsageGranularity::Session,
        _ => SessionUsageGranularity::Request,
    };
    SessionUsageRecord {
        metadata: SessionUsageMetadata {
            granularity,
            native_provider: record.native_provider,
            call_count: record.call_count,
            reported_total_tokens: record.reported_total_tokens,
            ..Default::default()
        },
        request_id: format!("SESSION:{app_type}:{}", record.record_id),
        legacy_request_ids: Vec::new(),
        cli_key,
        app_type_override: Some(app_type.to_string()),
        model: record.model,
        usage: TokenUsage {
            input_tokens: record.input_tokens,
            output_tokens: record.output_tokens,
            cache_read_tokens: record.cache_read_tokens,
            cache_creation_tokens: record.cache_creation_tokens,
            cache_creation_1h_tokens: None,
            envelope_id: record.envelope_id,
        },
        created_at: record.created_at,
        session_id: record.session_id,
        reported_cost_usd: record.reported_cost_usd,
        project_path: record.project_path,
        credits: None,
        duration_ms: record.duration_ms,
        first_token_ms: record.first_token_ms,
        reasoning_effort: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_types_cover_builtin_tools_and_active_plugins_only() {
        // The built-in selection contributes its own spelling; `Agent` itself
        // (the wildcard bucket) never becomes an exact app type.
        let app_types = app_types_for(
            &[
                GatewayUsageTool::Claude,
                GatewayUsageTool::Agent,
                GatewayUsageTool::Codex,
            ],
            &[],
        );
        assert_eq!(app_types, vec!["claude".to_string(), "codex".to_string()]);
    }
}
