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

/// Import every target agent's usage. Each agent is independent: a failure
/// only bumps `failed_files` and is logged once per distinct message.
pub(super) fn sync_agent_usage(
    db: &SqliteDbState,
    plugins: Option<&PluginManagerState>,
    agents: &[AgentManifest],
    states: &mut HashMap<String, SourceState>,
    claimed_proxies: &mut HashMap<String, String>,
    now: i64,
    result: &mut GatewaySessionUsageImportResult,
) {
    for agent in agents {
        sync_one_agent(db, plugins, agent, states, claimed_proxies, now, result);
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_one_agent(
    db: &SqliteDbState,
    plugins: Option<&PluginManagerState>,
    agent: &AgentManifest,
    states: &mut HashMap<String, SourceState>,
    claimed_proxies: &mut HashMap<String, String>,
    now: i64,
    result: &mut GatewaySessionUsageImportResult,
) {
    let app_type = agent.usage_app_type();
    let source_id = format!("{app_type}:agent_usage");
    let parser_revision = agent.session_usage_parser_revision();
    let old_state = states.get(&source_id).cloned().unwrap_or_default();
    // A changed parser revision, a pending (unsettled) previous pass or a
    // first sync all force a full scan; otherwise the last settled record time
    // is the incremental watermark.
    let since_ms = if old_state.parser_revision == parser_revision
        && !old_state.pending
        && old_state.modified_nanos > 0
    {
        Some((old_state.modified_nanos / 1_000_000) as i64)
    } else {
        None
    };
    // The optional manager lets the agent's active `SourceReader` serve its
    // transcript roots; without one the sandbox reads declared files itself.
    let collected = match agent_sessions::collect_agent_session_usage_with_plugins(
        agent,
        since_ms,
        now * 1000,
        plugins,
    ) {
        Ok(records) => records,
        Err(error) => {
            report_agent_failure(&source_id, &agent.id, &error, result);
            return;
        }
    };

    let settled_before = now.saturating_sub(SESSION_SETTLE_SECONDS);
    // `modified_nanos` follows the file-ledger meaning (nanoseconds); the
    // incremental `since_ms` is derived by dividing it by 1_000_000.
    let mut max_settled_nanos = 0u64;
    let mut records = Vec::with_capacity(collected.len());
    for record in collected {
        if record.created_at <= settled_before {
            max_settled_nanos =
                max_settled_nanos.max((record.created_at as u64).saturating_mul(1_000_000_000));
        }
        records.push(to_usage_record(&app_type, record));
    }
    let next_modified_nanos = if old_state.parser_revision == parser_revision {
        old_state.modified_nanos.max(max_settled_nanos)
    } else {
        max_settled_nanos
    };
    let next_state = SourceState {
        cost_reconciliation_fingerprint: old_state.cost_reconciliation_fingerprint.clone(),
        cost_reconciliation_sources: old_state.cost_reconciliation_sources.clone(),
        cumulative_usage: old_state.cumulative_usage.clone(),
        parser_revision,
        modified_nanos: next_modified_nanos,
        size: old_state.size,
        pending: false,
        records: old_state.records.clone(),
        codex_snapshots: Vec::new(),
    };
    match persist_records(db, &source_id, next_state, records, claimed_proxies, now) {
        Ok((state, changes)) => {
            source_failures().clear(&source_id);
            states.insert(source_id, state);
            result.merge(changes);
        }
        Err(error) => report_agent_failure(&source_id, &agent.id, &error, result),
    }
}

fn report_agent_failure(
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
