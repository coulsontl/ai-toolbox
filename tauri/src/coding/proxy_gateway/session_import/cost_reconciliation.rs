use super::{
    cost_reconciliation_gate_matches, modified_nanos, parsers, record_cost_reconciliation_gate,
    save_state_unchecked, session_files, source_identity, CostGateSignature, GatewayUsageTool,
    LazyLedger, PluginSourceReader, SessionUsageRecord, SourceState, SqliteDbState,
    SourceReaderSession,
};
use crate::coding::proxy_gateway::usage_stats;
use rusqlite::{params, Connection, OptionalExtension};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;

pub(super) fn supports(tool: GatewayUsageTool) -> bool {
    // Hermes prices cumulative deltas in its adapter so a later native total
    // can replace earlier estimates without charging both values.
    tool != GatewayUsageTool::Hermes
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct RecordedCost {
    pub source: String,
    pub total_usd: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CostRepair {
    pub previous_total_usd: String,
    pub repaired_total_usd: String,
}

pub(super) fn read_recorded_cost(
    conn: &Connection,
    request_id: &str,
) -> Result<Option<RecordedCost>, String> {
    conn.query_row(
        "SELECT total_cost_usd, json_extract(usage_metadata, '$.cost_source')
         FROM proxy_request_logs WHERE request_id = ?1 AND data_source = 'session'",
        [request_id],
        |row| {
            Ok(RecordedCost {
                total_usd: row.get(0)?,
                source: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            })
        },
    )
    .optional()
    .map_err(|error| error.to_string())
}

struct Candidate {
    record: SessionUsageRecord,
    previous_cost: RecordedCost,
    replacement: Option<RecordedCost>,
}

struct ArchivedRollupRow {
    request_model: String,
    pricing_model: String,
    pricing_tier: String,
    counters: [i64; 6],
    total_cost_usd: String,
}

fn record_rollup_counters(record: &SessionUsageRecord) -> [i64; 6] {
    [
        record.call_count() as i64,
        record.usage.input_tokens.unwrap_or(0) as i64,
        record.usage.output_tokens.unwrap_or(0) as i64,
        record.usage.cache_read_tokens.unwrap_or(0) as i64,
        record.usage.cache_creation_tokens.unwrap_or(0) as i64,
        record.extra_tokens() as i64,
    ]
}

/// Rollup dimensions stored when the record was archived. Records that were
/// written while unpriced (or with a reported cost) carry empty pricing dims;
/// priced records resolve against the current pricing row, which matches the
/// stored model id unless the pricing table was changed after archiving.
fn archived_rollup_dims(
    conn: &Connection,
    record: &SessionUsageRecord,
    previous: &RecordedCost,
) -> Result<(String, String, String), String> {
    let request_model = record.model.clone();
    if record.reported_cost_usd.is_some() || previous.source != "model_pricing" {
        return Ok((request_model, String::new(), String::new()));
    }
    let pricing = usage_stats::calculate_session_costs_with_1h_and_tiers(
        conn,
        &record.model,
        record.usage.input_tokens.unwrap_or(0),
        record.usage.output_tokens.unwrap_or(0),
        record.usage.cache_read_tokens.unwrap_or(0),
        record.usage.cache_creation_tokens.unwrap_or(0),
        record.usage.cache_creation_1h_tokens.unwrap_or(0),
        record.applies_context_tiers(),
    );
    Ok((
        request_model,
        pricing.pricing_model.unwrap_or_default(),
        pricing.pricing_tier.unwrap_or_default(),
    ))
}

fn summarize_candidates(
    candidates: &[&Candidate],
) -> Result<([i64; 6], Decimal, Decimal), String> {
    let mut expected = [0i64; 6];
    let mut expected_cost = Decimal::ZERO;
    let mut repaired_cost = Decimal::ZERO;
    for candidate in candidates {
        for (counter, value) in expected
            .iter_mut()
            .zip(record_rollup_counters(&candidate.record))
        {
            *counter += value;
        }
        expected_cost += amount(&candidate.previous_cost.total_usd)?;
        repaired_cost += amount(
            &candidate
                .replacement
                .as_ref()
                .unwrap_or(&candidate.previous_cost)
                .total_usd,
        )?;
    }
    Ok((expected, expected_cost, repaired_cost))
}

fn insert_repairs(
    repaired: &mut HashMap<String, (RecordedCost, CostRepair)>,
    candidates: &[&Candidate],
) {
    for candidate in candidates {
        if let Some(replacement) = &candidate.replacement {
            repaired.insert(
                candidate.record.request_id.clone(),
                (
                    replacement.clone(),
                    CostRepair {
                        previous_total_usd: candidate.previous_cost.total_usd.clone(),
                        repaired_total_usd: replacement.total_usd.clone(),
                    },
                ),
            );
        }
    }
}

struct SourceStamp {
    source_id: String,
    path: PathBuf,
    size: u64,
    modified: u64,
    database: bool,
    wal_stamp: Option<(u64, u64)>,
    /// `(root_id, rel_path)` when this transcript came from a plugin reader;
    /// the pricing pass must reopen it through that reader.
    reader_ref: Option<(String, String)>,
    /// `true` when the transcript is owned by an active plugin reader and must
    /// never fall back to a host-process disk read.
    is_reader: bool,
}

/// One transcript candidate before its metadata is resolved.
struct CandidateFile {
    path: PathBuf,
    database: bool,
    discovered: Option<(u64, u64)>,
    reader_ref: Option<(String, String)>,
    is_reader: bool,
}

/// Transcript candidate already enumerated by the main sync loop.
pub(super) struct PreDiscoveredFile {
    pub logical_path: PathBuf,
    pub size: u64,
    pub modified_nanos: u64,
    pub reader_ref: Option<(String, String)>,
    pub is_reader: bool,
}

/// Lightweight hash of the file inventory and the unresolved-cost sources the
/// last committed reconciliation was based on. Used by the gate to skip the
/// full fingerprint (which serializes every imported record) when nothing that
/// can affect it changed.
fn files_and_relevant_hash(
    files: &[SourceStamp],
    relevant: &BTreeSet<String>,
) -> Result<[u8; 32], String> {
    let mut signature = Sha256::new();
    signature.update(b"native-cost-reconciliation-gate-v1");
    for file in files {
        let stamp = relevant
            .contains(&file.source_id)
            .then_some((file.size, file.modified, file.wal_stamp));
        signature.update(
            serde_json::to_vec(&(file.path.to_string_lossy(), stamp))
                .map_err(|error| error.to_string())?,
        );
    }
    Ok(signature.finalize().into())
}

/// Register the database stores a tool prices alongside its transcripts.
fn add_database_candidates(
    cli_key: GatewayUsageTool,
    sources: &[(GatewayUsageTool, PathBuf)],
    files: &mut Vec<CandidateFile>,
) {
    for (_, root) in sources.iter().filter(|(tool, _)| *tool == cli_key) {
        match cli_key {
            GatewayUsageTool::OpenCode => {
                let path = root.join("opencode.db");
                if path.is_file() {
                    files.push(CandidateFile {
                        path,
                        database: true,
                        discovered: None,
                        reader_ref: None,
                        is_reader: false,
                    });
                }
            }
            // MiMoCode's root is the database file itself.
            GatewayUsageTool::Mimocode => {
                if root.is_file() {
                    files.push(CandidateFile {
                        path: root.clone(),
                        database: true,
                        discovered: None,
                        reader_ref: None,
                        is_reader: false,
                    });
                }
            }
            GatewayUsageTool::OpenClaw => files.extend(
                super::open_claw::database_files(root)
                    .into_iter()
                    .map(|path| CandidateFile {
                        path,
                        database: true,
                        discovered: None,
                        reader_ref: None,
                        is_reader: false,
                    }),
            ),
            GatewayUsageTool::Devin
            | GatewayUsageTool::Minimax
            | GatewayUsageTool::QoderIde
            | GatewayUsageTool::QoderIdeCn => {
                // The root itself is the database; `session_files` never walks
                // it, so pricing must re-read that one file.
                if root.is_file() {
                    files.push(CandidateFile {
                        path: root.clone(),
                        database: true,
                        discovered: None,
                        reader_ref: None,
                        is_reader: false,
                    });
                }
            }
            GatewayUsageTool::Antigravity => {
                // Usage comes from `conversations/<uuid>.db`, so the pricing
                // retry must read the same databases rather than the mirror.
                if let Ok(entries) = fs::read_dir(root.join("conversations")) {
                    files.extend(
                        entries
                            .flatten()
                            .map(|entry| entry.path())
                            .filter(|path| {
                                path.extension().and_then(|value| value.to_str()) == Some("db")
                            })
                            .map(|path| CandidateFile {
                                path,
                                database: true,
                                discovered: None,
                                reader_ref: None,
                                is_reader: false,
                            }),
                    );
                }
            }
            _ => {}
        }
    }
}

fn source_fingerprint(
    files: &[SourceStamp],
    relevant: &BTreeSet<String>,
    imported: &BTreeMap<&String, &SourceState>,
    prices: &[[String; 5]],
) -> Result<String, String> {
    let mut signature = Sha256::new();
    signature.update(b"native-cost-reconciliation-v3");
    signature.update(serde_json::to_vec(prices).map_err(|error| error.to_string())?);
    for file in files {
        // Inventory changes discover restored or newly imported history. Only
        // files with unresolved costs need content-change invalidation; normal
        // traffic must not reparse every historical Claude transcript.
        let stamp = relevant.contains(&file.source_id).then_some((
            file.size,
            file.modified,
            file.wal_stamp,
        ));
        signature.update(
            serde_json::to_vec(&(file.path.to_string_lossy(), stamp))
                .map_err(|error| error.to_string())?,
        );
    }
    let has_relevant_database = files
        .iter()
        .any(|file| file.database && relevant.contains(&file.source_id));
    for (source_id, state) in imported
        .iter()
        .filter(|(id, _)| has_relevant_database || relevant.contains(id.as_str()))
    {
        for (id, record) in &state.records {
            signature.update(
                serde_json::to_vec(&(
                    source_id,
                    id,
                    &record.fingerprint,
                    &record.envelope_id,
                    &record.matched_proxy_id,
                    record.retired,
                ))
                .map_err(|error| error.to_string())?,
            );
        }
    }
    Ok(format!("{:x}", signature.finalize()))
}

fn amount(value: &str) -> Result<Decimal, String> {
    value
        .parse()
        .map_err(|error| format!("Invalid recorded session cost: {error}"))
}

fn replacement_cost(
    conn: &Connection,
    record: &SessionUsageRecord,
    previous: &RecordedCost,
) -> Option<RecordedCost> {
    if previous.source != "unavailable"
        || amount(&previous.total_usd).ok()? != Decimal::ZERO
        || !usage_stats::session_model_has_pricing(conn, &record.model)
    {
        return None;
    }
    let cost = usage_stats::calculate_session_costs_with_1h_and_tiers(
        conn,
        &record.model,
        record.usage.input_tokens.unwrap_or(0),
        record.usage.output_tokens.unwrap_or(0),
        record.usage.cache_read_tokens.unwrap_or(0),
        record.usage.cache_creation_tokens.unwrap_or(0),
        record.usage.cache_creation_1h_tokens.unwrap_or(0),
        record.applies_context_tiers(),
    )
    .cost;
    Some(RecordedCost {
        source: "model_pricing".into(),
        total_usd: usage_stats::format_decimal_cost(cost.total()),
    })
}

/// Retry missing estimates without reimporting usage or repricing known costs.
/// Old archived rows are repaired only when the complete tool/day/model bucket
/// is proven by native IDs, saved fingerprints, counters and its previous cost.
/// Test helper: price a tool without a plugin reader.
#[cfg(test)]
pub(super) fn reconcile_session_costs(
    db: &SqliteDbState,
    cli_key: GatewayUsageTool,
    sources: &[(GatewayUsageTool, PathBuf)],
    states: &mut HashMap<String, SourceState>,
) -> Result<u64, String> {
    let mut ledger = LazyLedger::open(db)?;
    let active_readers = HashMap::new();
    let mut qoder_labels = super::LazyQoderLabels::new(sources, &active_readers, None);
    let mut qoder_contexts = super::LazyQoderContexts::new(Some(HashMap::new()));
    let repaired = reconcile_session_costs_with_reader(
        db,
        cli_key,
        sources,
        &mut ledger,
        None,
        None,
        None,
        None,
        &mut qoder_labels,
        &mut qoder_contexts,
    );
    for (id, state) in ledger.loaded_states() {
        states.insert(id.clone(), state.clone());
    }
    if repaired.is_ok() {
        ledger.finish();
    }
    repaired
}

/// [`reconcile_session_costs`] with the reader context the sync job opened.
///
/// A tool routed to a plugin reader is discovered and re-read through that
/// reader here as well; it never falls back to host-process transcript reads.
/// The main loop's already enumerated transcript files are reused through
/// `pre_discovered`, and the cost gate skips the full fingerprint when the
/// file inventory, prices and committed cache state are unchanged.
#[allow(clippy::too_many_arguments)]
pub(super) fn reconcile_session_costs_with_reader(
    db: &SqliteDbState,
    cli_key: GatewayUsageTool,
    sources: &[(GatewayUsageTool, PathBuf)],
    ledger: &mut LazyLedger,
    mut reader: Option<&mut PluginSourceReader>,
    active_reader_binding: Option<(&str, &str)>,
    pre_discovered: Option<&[PreDiscoveredFile]>,
    shared_prices: Option<(&[[String; 5]], [u8; 32])>,
    qoder_labels: &mut super::LazyQoderLabels<'_>,
    qoder_contexts: &mut super::LazyQoderContexts,
) -> Result<u64, String> {
    let source_prefix = format!("{}:", cli_key.as_str());
    let cache_id = format!("cost-reconciliation:{}", cli_key.as_str());
    // A failed import has no committed usage to price. Do not turn its one
    // ledger failure into a second error while trying to save an empty cache.
    if !ledger.has_any_records_for_prefix(&source_prefix, &cache_id) {
        return Ok(0);
    }
    let mut files = Vec::<CandidateFile>::new();
    if let Some(discovered_files) = pre_discovered {
        // The main loop already enumerated this tool's transcripts; only the
        // database stores are resolved again here.
        files.extend(discovered_files.iter().map(|file| CandidateFile {
            path: file.logical_path.clone(),
            database: false,
            discovered: Some((file.size, file.modified_nanos)),
            reader_ref: file.reader_ref.clone(),
            is_reader: file.is_reader,
        }));
        add_database_candidates(cli_key, sources, &mut files);
    } else if let Some(session) = reader.as_deref_mut() {
        // Reader-backed tool: enumerate through the same session the import
        // used, with the importer's per-root `not_found` rule. A real discovery
        // error fails pricing for this tool; the native disk walk is never
        // substituted.
        let roots = super::reader_root_specs(sources, cli_key);
        let discovered =
            super::discover_through_reader(cli_key, &roots, session).map_err(|error| {
                format!(
                    "Reader could not discover {} files: {error}",
                    cli_key.as_str()
                )
            })?;
        for file in discovered {
            files.push(CandidateFile {
                path: file.logical_path,
                database: false,
                discovered: Some((file.size, file.modified_nanos)),
                reader_ref: Some((file.root_id, file.rel_path)),
                is_reader: true,
            });
        }
    } else {
        for (_, root) in sources.iter().filter(|(tool, _)| *tool == cli_key) {
            // ZCode reads its database through the generic transcript path, and
            // that path applies to pricing too, so it keeps the ordinary entry.
            // Every other database-rooted tool registers its file once below, as
            // `database = true`; adding it here as well parsed binary as JSON.
            if !matches!(
                cli_key,
                GatewayUsageTool::QoderIde
                    | GatewayUsageTool::QoderIdeCn
                    | GatewayUsageTool::Devin
                    | GatewayUsageTool::Minimax
                    | GatewayUsageTool::Mimocode
            ) {
                files.extend(
                    session_files(cli_key, root)
                        .into_iter()
                        .map(|path| CandidateFile {
                            path,
                            database: false,
                            discovered: None,
                            reader_ref: None,
                            is_reader: false,
                        }),
                );
            }
        }
        add_database_candidates(cli_key, sources, &mut files);
    }
    // Database records retain the same precedence as ordinary native sync.
    files.sort_by(|left, right| {
        left.database
            .cmp(&right.database)
            .then_with(|| left.path.cmp(&right.path))
    });
    files.dedup_by(|left, right| left.path == right.path && left.database == right.database);
    if files.is_empty() {
        return Ok(0);
    }
    let files = files
        .into_iter()
        .map(|file| {
            let (size, modified) = match file.discovered {
                Some(values) => values,
                None => {
                    let metadata = fs::metadata(&file.path).map_err(|error| error.to_string())?;
                    (metadata.len(), modified_nanos(&metadata))
                }
            };
            let source_id = if file.database {
                format!(
                    "{}:database:{:x}",
                    cli_key.as_str(),
                    Sha256::digest(file.path.to_string_lossy().as_bytes())
                )
            } else {
                format!(
                    "{}:{}",
                    cli_key.as_str(),
                    source_identity(cli_key, &file.path)
                )
            };
            let wal_stamp = if file.database {
                let mut wal_path = file.path.as_os_str().to_os_string();
                wal_path.push("-wal");
                fs::metadata(PathBuf::from(wal_path))
                    .ok()
                    .map(|metadata| (metadata.len(), modified_nanos(&metadata)))
            } else {
                None
            };
            Ok(SourceStamp {
                source_id,
                path: file.path,
                size,
                modified,
                database: file.database,
                wal_stamp,
                reader_ref: file.reader_ref,
                is_reader: file.is_reader,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;

    let loaded_prices: Vec<[String; 5]>;
    let (prices, prices_hash): (&[[String; 5]], [u8; 32]) = match shared_prices {
        Some((prices, hash)) => (prices, hash),
        None => {
            loaded_prices = super::load_model_prices(db)?;
            let hash = super::model_prices_hash(&loaded_prices)?;
            (&loaded_prices, hash)
        }
    };
    let reader_binding = active_reader_binding
        .map(|(plugin_id, reader_id)| (plugin_id.to_string(), reader_id.to_string()));
    let cache_meta = ledger.meta(&cache_id).cloned();
    let cached_fingerprint = cache_meta
        .as_ref()
        .and_then(|meta| meta.cost_reconciliation_fingerprint.clone());
    let old_relevant: BTreeSet<String> = cache_meta
        .as_ref()
        .map(|meta| meta.cost_reconciliation_sources.iter().cloned().collect())
        .unwrap_or_default();
    let gate_signature = CostGateSignature {
        epoch: ledger.epoch(),
        prices_hash,
        reader_binding: reader_binding.clone(),
        db_cost_fingerprint: cached_fingerprint.clone().unwrap_or_default(),
        files_and_relevant_hash: files_and_relevant_hash(&files, &old_relevant)?,
    };
    if cached_fingerprint.is_some()
        && !ledger.is_tool_dirty(&source_prefix)
        && cost_reconciliation_gate_matches(db.instance_id(), cli_key.as_str(), &gate_signature)
    {
        return Ok(0);
    }

    // The gate missed (or the tool changed in this pass): load the tool's
    // ledger states once and run the full fingerprint comparison.
    ledger.load_prefix(&source_prefix)?;
    let imported = ledger
        .loaded_states()
        .iter()
        .filter(|(id, _)| id.starts_with(&source_prefix) && id.as_str() != cache_id.as_str())
        .collect::<BTreeMap<_, _>>();
    if imported.values().all(|state| state.records.is_empty()) {
        return Ok(0);
    }
    let old_fingerprint = source_fingerprint(&files, &old_relevant, &imported, prices)?;
    if cached_fingerprint.as_deref() == Some(old_fingerprint.as_str()) {
        record_cost_reconciliation_gate(db.instance_id(), cli_key.as_str(), gate_signature);
        return Ok(0);
    }

    let mut record_ledger = BTreeMap::<&String, Vec<&super::ImportedRecord>>::new();
    for state in imported.values() {
        for (id, record) in &state.records {
            record_ledger.entry(id).or_default().push(record);
        }
    }
    if super::is_qoder_cli(cli_key) {
        qoder_labels.ensure_loaded(cli_key, reader.as_deref_mut());
        qoder_contexts.ensure_loaded(cli_key);
    }
    let dynamic_labels = if super::is_qoder_cli(cli_key) {
        qoder_labels.get(cli_key)
    } else {
        None
    };
    let qoder_context = qoder_contexts.get(cli_key);
    let mut relevant = BTreeSet::new();
    let mut price_matches = HashMap::new();
    let mut native = BTreeMap::new();
    for file in &files {
        let parsed = if file.database {
            let records = match cli_key {
                GatewayUsageTool::OpenCode | GatewayUsageTool::Mimocode => {
                    super::open_code::cost_records(cli_key, &file.path)?
                }
                GatewayUsageTool::Devin => super::devin::cost_records(&file.path)?,
                GatewayUsageTool::Minimax => super::minimax::cost_records(&file.path)?,
                GatewayUsageTool::QoderIde | GatewayUsageTool::QoderIdeCn => {
                    super::qoder_ide::cost_records(cli_key, &file.path)?
                }
                GatewayUsageTool::OpenClaw => super::open_claw::cost_records(&file.path)?,
                GatewayUsageTool::Antigravity => super::antigravity::cost_records(&file.path)?,
                _ => return Err("Unsupported native cost database".into()),
            };
            parsers::ParsedSession {
                records,
                ..Default::default()
            }
        } else if file.is_reader {
            // Reader-backed tool: reopen the transcript through its session.
            // A missing session is an error; host disk reads are never used.
            let session = reader.as_deref_mut().ok_or_else(|| {
                format!(
                    "Reader session is unavailable for {} pricing",
                    cli_key.as_str()
                )
            })?;
            let (root_id, rel_path) = file.reader_ref.as_ref().ok_or_else(|| {
                format!(
                    "Reader reference is missing for {} pricing",
                    file.path.display()
                )
            })?;
            let stream = session.open_read(root_id, rel_path).map_err(|error| {
                format!(
                    "Reader could not reopen {} for pricing: {error}",
                    file.path.display()
                )
            })?;
            parsers::parse_file_from_reader_with_qoder_context(
                cli_key,
                &file.path,
                stream.into_buf_read(),
                dynamic_labels,
                qoder_context,
                (file.modified / 1_000_000_000) as i64,
            )?
        } else {
            parsers::parse_file_with_qoder_context(
                cli_key,
                &file.path,
                dynamic_labels,
                qoder_context,
                (file.modified / 1_000_000_000) as i64,
            )?
        };
        // Desktop audit fallbacks intentionally remain pending to discover a
        // later transcript. Their final result records can still be priced.
        if parsed.pending && cli_key != GatewayUsageTool::ClaudeDesktop {
            return Ok(0);
        }
        let present = parsed
            .records
            .iter()
            .map(|record| record.request_id.as_str())
            .collect::<BTreeSet<_>>();
        if ledger
            .loaded_states()
            .get(&file.source_id)
            .is_some_and(|state| {
                state.records.iter().any(|(id, previous)| {
                    !previous.retired
                        && previous.matched_proxy_id.is_none()
                        && !present.contains(id.as_str())
                        && previous
                            .recorded_cost
                            .as_ref()
                            .is_none_or(|cost| cost.source == "unavailable")
                })
            })
        {
            relevant.insert(file.source_id.clone());
        }
        for record in parsed.records {
            if let Some(previous) = record_ledger.get(&record.request_id) {
                if previous.iter().any(|previous| {
                    !previous.retired
                        && previous.matched_proxy_id.is_none()
                        && previous
                            .recorded_cost
                            .as_ref()
                            .is_none_or(|cost| cost.source == "unavailable")
                }) {
                    if !price_matches.contains_key(&record.model) {
                        let matched = db.with_conn(|conn| {
                            Ok((
                                usage_stats::session_model_has_pricing(conn, &record.model),
                                usage_stats::session_model_needs_legacy_fallback(
                                    conn,
                                    &record.model,
                                ),
                            ))
                        })?;
                        price_matches.insert(record.model.clone(), matched);
                    }
                    let (has_price, legacy_missing) = price_matches[&record.model];
                    if previous.iter().any(|previous| {
                        previous.recorded_cost.as_ref().map_or(
                            legacy_missing && record.reported_cost_usd.is_none(),
                            |cost| cost.source == "unavailable" && has_price,
                        )
                    }) {
                        relevant.insert(file.source_id.clone());
                    }
                }
            }
            native.insert(record.request_id.clone(), record);
        }
    }
    let fingerprint = source_fingerprint(&files, &relevant, &imported, prices)?;
    let committed_files_hash = files_and_relevant_hash(&files, &relevant)?;
    let mut committed_states = Vec::<(String, SourceState)>::new();
    let mut repaired = HashMap::<String, (RecordedCost, CostRepair)>::new();
    db.with_conn_mut(|conn| {
        let transaction = conn.transaction().map_err(|error| error.to_string())?;
        let mut archives =
            BTreeMap::<(String, String, String, String), Vec<Candidate>>::new();
        for record in native.into_values() {
            let fingerprint = record.fingerprint();
            let legacy_fingerprint = record.legacy_fingerprint();
            let previous = record_ledger.get(&record.request_id).into_iter().flatten()
                .filter(|previous| !previous.retired && previous.matched_proxy_id.is_none()
                    && (previous.fingerprint == fingerprint || previous.fingerprint == legacy_fingerprint)
                    && (previous.envelope_id.is_none() || record.usage.envelope_id.is_none() || previous.envelope_id == record.usage.envelope_id))
                .max_by_key(|previous| previous.recorded_cost.is_some());
            let Some(previous) = previous else { continue; };
            if let Some(mut cost) = read_recorded_cost(&transaction, &record.request_id)? {
                if cost.source.is_empty() {
                    cost.source = previous.recorded_cost.as_ref().map(|known| known.source.clone()).unwrap_or_default();
                }
                if cost.source.is_empty() && record.reported_cost_usd.is_none()
                    && usage_stats::session_model_needs_legacy_fallback(&transaction, &record.model) {
                    cost.source = "unavailable".into();
                }
                if let Some(replacement) = replacement_cost(&transaction, &record, &cost) {
                    let pricing = usage_stats::calculate_session_costs_with_1h_and_tiers(&transaction, &record.model,
                        record.usage.input_tokens.unwrap_or(0), record.usage.output_tokens.unwrap_or(0),
                        record.usage.cache_read_tokens.unwrap_or(0), record.usage.cache_creation_tokens.unwrap_or(0),
                        record.usage.cache_creation_1h_tokens.unwrap_or(0),
                        record.applies_context_tiers());
                    let breakdown = pricing.cost;
                    let (pricing_model, pricing_tier) = if record.reported_cost_usd.is_some() {
                        (None, None)
                    } else {
                        (pricing.pricing_model, pricing.pricing_tier)
                    };
                    transaction.execute(
                        "UPDATE proxy_request_logs SET input_cost_usd=?2, output_cost_usd=?3,
                         cache_read_cost_usd=?4, cache_creation_cost_usd=?5, total_cost_usd=?6,
                         pricing_model=?7, pricing_tier=?8,
                         usage_metadata=jsonb_set(COALESCE(usage_metadata, jsonb('{}')), '$.cost_source', 'model_pricing')
                         WHERE request_id=?1 AND data_source='session'",
                        params![record.request_id, usage_stats::format_decimal_cost(breakdown.input_cost_usd),
                            usage_stats::format_decimal_cost(breakdown.output_cost_usd), usage_stats::format_decimal_cost(breakdown.cache_read_cost_usd),
                            usage_stats::format_decimal_cost(breakdown.cache_creation_cost_usd), replacement.total_usd,
                            pricing_model, pricing_tier],
                    ).map_err(|error| error.to_string())?;
                    repaired.insert(record.request_id, (replacement.clone(), CostRepair {
                        previous_total_usd: cost.total_usd, repaired_total_usd: replacement.total_usd,
                    }));
                }
                continue;
            }
            let cost = previous.recorded_cost.clone().or_else(|| {
                // Legacy ledgers have no price provenance. Limit inference to
                // the proven date/thinking aliases that the old resolver missed.
                (record.reported_cost_usd.is_none() && usage_stats::session_model_needs_legacy_fallback(&transaction, &record.model))
                    .then(|| RecordedCost { source: "unavailable".into(), total_usd: "0".into() })
            });
            let Some(cost) = cost else { continue; };
            let date = transaction.query_row("SELECT date(?1, 'unixepoch', 'localtime')", [record.created_at], |row| row.get::<_, String>(0)).map_err(|error| error.to_string())?;
            let replacement = replacement_cost(&transaction, &record, &cost);
            // The rollup is keyed by (date, app_type, provider_id, model,
            // project), so the archive repair must target the same project the
            // records belong to or it would rewrite another project's row.
            let project = record.project_path.clone().unwrap_or_default();
            archives.entry((record.app_type().to_string(), date, record.model.clone(), project)).or_default().push(Candidate { record, previous_cost: cost, replacement });
        }
        for ((tool, date, model, project), candidates) in archives {
            if !candidates.iter().any(|candidate| candidate.replacement.is_some()) { continue; }
            let rows = {
                let mut statement = transaction.prepare(
                    "SELECT request_model,pricing_model,pricing_tier,
                            request_count,input_tokens,output_tokens,cache_read_tokens,cache_creation_tokens,extra_tokens,total_cost_usd
                     FROM usage_daily_rollups WHERE date=?1 AND app_type=?3 AND provider_id='session' AND model=?2 AND project_path=?4",
                ).map_err(|error| error.to_string())?;
                let mapped = statement.query_map(params![date, model, tool, project], |row| {
                    Ok(ArchivedRollupRow {
                        request_model: row.get(0)?,
                        pricing_model: row.get(1)?,
                        pricing_tier: row.get(2)?,
                        counters: [row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?],
                        total_cost_usd: row.get(9)?,
                    })
                }).map_err(|error| error.to_string())?;
                mapped.collect::<Result<Vec<_>, _>>().map_err(|error| error.to_string())?
            };
            if rows.is_empty() { continue; }
            let update_rollup = |row: &ArchivedRollupRow, repaired_cost: Decimal| -> Result<(), String> {
                transaction.execute(
                    "UPDATE usage_daily_rollups SET total_cost_usd=?3
                     WHERE date=?1 AND app_type=?4 AND provider_id='session' AND model=?2 AND project_path=?5
                       AND request_model=?6 AND pricing_model=?7 AND pricing_tier=?8",
                    params![date, model, usage_stats::format_decimal_cost(repaired_cost), tool, project,
                        row.request_model, row.pricing_model, row.pricing_tier],
                ).map_err(|error| error.to_string())?;
                Ok(())
            };
            // Rollups archived by older builds aggregated the whole
            // (date, tool, model, project) bucket into one row with empty
            // request/pricing dimensions. Match that aggregate first.
            let all_candidates = candidates.iter().collect::<Vec<_>>();
            let (all_expected, all_expected_cost, all_repaired_cost) =
                summarize_candidates(&all_candidates)?;
            let legacy_match = rows.iter().find(|row| {
                row.counters == all_expected
                    && amount(&row.total_cost_usd)
                        .map(|value| value.round_dp(6) == all_expected_cost.round_dp(6))
                        .unwrap_or(false)
            });
            if let Some(row) = legacy_match {
                update_rollup(row, all_repaired_cost)?;
                insert_repairs(&mut repaired, &all_candidates);
                continue;
            }
            let mut groups = BTreeMap::<(String, String, String), Vec<&Candidate>>::new();
            for candidate in &candidates {
                let dims = archived_rollup_dims(&transaction, &candidate.record, &candidate.previous_cost)?;
                groups.entry(dims).or_default().push(candidate);
            }
            for ((request_model, pricing_model, pricing_tier), group) in groups {
                if !group.iter().any(|candidate| candidate.replacement.is_some()) { continue; }
                let (expected, expected_cost, repaired_cost) = summarize_candidates(&group)?;
                let Some(row) = rows.iter().find(|row| {
                    row.request_model == request_model
                        && row.pricing_model == pricing_model
                        && row.pricing_tier == pricing_tier
                        && row.counters == expected
                        && amount(&row.total_cost_usd)
                            .map(|value| value.round_dp(6) == expected_cost.round_dp(6))
                            .unwrap_or(false)
                }) else { continue; };
                update_rollup(row, repaired_cost)?;
                insert_repairs(&mut repaired, &group);
            }
        }
        for (source_id, state) in ledger
            .loaded_states()
            .iter()
            .filter(|(id, _)| id.starts_with(&source_prefix))
        {
            if !state.records.keys().any(|id| repaired.contains_key(id)) { continue; }
            let mut updated = state.clone();
            for (id, record) in &mut updated.records {
                if let Some((cost, repair)) = repaired.get(id) {
                    record.recorded_cost = Some(cost.clone());
                    record.cost_repair = Some(repair.clone());
                    if let Some(accounting) = &mut record.accounting { accounting.set_cost(&cost.total_usd); }
                }
            }
            save_state_unchecked(&transaction, source_id, &updated)?;
            committed_states.push((source_id.clone(), updated));
        }
        let cache = SourceState { cost_reconciliation_fingerprint: Some(fingerprint.clone()), cost_reconciliation_sources: relevant.into_iter().collect(), ..Default::default() };
        save_state_unchecked(&transaction, &cache_id, &cache)?;
        committed_states.push((cache_id.clone(), cache));
        transaction.commit().map_err(|error| error.to_string())
    })?;
    for (source_id, state) in committed_states {
        ledger.record_committed(&source_id, state);
    }
    record_cost_reconciliation_gate(
        db.instance_id(),
        cli_key.as_str(),
        CostGateSignature {
            epoch: ledger.epoch(),
            prices_hash,
            reader_binding,
            db_cost_fingerprint: fingerprint,
            files_and_relevant_hash: committed_files_hash,
        },
    );
    Ok(repaired.len() as u64)
}
