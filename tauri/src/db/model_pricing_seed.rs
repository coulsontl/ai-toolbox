use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::OnceLock;

use rusqlite::{params, Connection, OptionalExtension};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::coding::proxy_gateway::pricing::normalize_context_tiers;
use crate::coding::proxy_gateway::types::ModelPricingContextTier;
use crate::db::SqliteDbState;
use crate::http_client;

const CACHE_FILE_NAME: &str = "model_pricing_v2.json";
/// Legacy v1 cache file name from before the `model_pricing_v2.json` switch.
const LEGACY_CACHE_FILE_NAME: &str = "model_pricing.json";
const BUNDLED_MODEL_PRICING_JSON: &str = include_str!("../../resources/model_pricing_v2.json");
/// Standalone `settings` row recording which official models already had their
/// bundled `context_tiers` backfilled once. Clearing an official row's tiers
/// afterwards is a user choice and must never be undone by a later seed/sync.
const TIER_BACKFILL_SETTING_ID: &str = "model_pricing_tier_backfilled";

/// Remote sources for the official price list, tried in order.
///
/// The first entry is canonical; the second is a CDN mirror because
/// raw.githubusercontent.com is unreachable on some networks, where the sync
/// used to fail with nothing but a swallowed error (issue #390).
const MODEL_PRICING_REMOTE_URLS: [&str; 2] = [
    "https://raw.githubusercontent.com/coulsontl/ai-toolbox/main/tauri/resources/model_pricing_v2.json",
    "https://cdn.jsdelivr.net/gh/coulsontl/ai-toolbox@main/tauri/resources/model_pricing_v2.json",
];

static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Remote/bundled price rows may grow new optional fields in newer releases.
/// Never add `deny_unknown_fields` here: released clients must keep parsing a
/// newer `model_pricing_v2.json` so syncing official prices never starts failing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ModelPricingSeedItem {
    model_id: String,
    display_name: String,
    input_cost_per_million: String,
    output_cost_per_million: String,
    cache_read_cost_per_million: String,
    cache_creation_cost_per_million: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    context_tiers: Vec<ModelPricingContextTier>,
}

/// A bundled default whose price changed after release. The repair only fires
/// when all four stored costs still equal the outdated defaults, so rows the
/// user edited are left untouched.
struct PricingRepair {
    model_id: &'static str,
    old_input: &'static str,
    old_output: &'static str,
    old_cache_read: &'static str,
    old_cache_creation: &'static str,
    new_input: &'static str,
    new_output: &'static str,
    new_cache_read: &'static str,
    new_cache_creation: &'static str,
}

/// Must stay in sync with the changed rows in `resources/model_pricing_v2.json`;
/// `pricing_repairs_match_bundled_defaults` fails when the two drift apart.
const PRICING_REPAIRS: &[PricingRepair] = &[
    PricingRepair {
        model_id: "gpt-5.6-terra",
        old_input: "2.50",
        old_output: "15",
        old_cache_read: "0.25",
        old_cache_creation: "3.125",
        new_input: "2",
        new_output: "12",
        new_cache_read: "0.20",
        new_cache_creation: "2.50",
    },
    PricingRepair {
        model_id: "gpt-5.6-luna",
        old_input: "1",
        old_output: "6",
        old_cache_read: "0.10",
        old_cache_creation: "1.25",
        new_input: "0.20",
        new_output: "1.20",
        new_cache_read: "0.02",
        new_cache_creation: "0.25",
    },
    PricingRepair {
        model_id: "gemini-3.8-flash",
        old_input: "1.50",
        old_output: "7.50",
        old_cache_read: "0.15",
        old_cache_creation: "0",
        new_input: "0.75",
        new_output: "3.75",
        new_cache_read: "0.075",
        new_cache_creation: "0",
    },
    PricingRepair {
        model_id: "gemini-3.7-flash",
        old_input: "1.50",
        old_output: "7.50",
        old_cache_read: "0.15",
        old_cache_creation: "0",
        new_input: "0.75",
        new_output: "3.75",
        new_cache_read: "0.075",
        new_cache_creation: "0",
    },
    PricingRepair {
        model_id: "gemini-3.6-flash",
        old_input: "1.50",
        old_output: "7.50",
        old_cache_read: "0.15",
        old_cache_creation: "0",
        new_input: "0.75",
        new_output: "3.75",
        new_cache_read: "0.075",
        new_cache_creation: "0",
    },
    PricingRepair {
        model_id: "gemini-2.5-pro",
        old_input: "1.25",
        old_output: "10",
        old_cache_read: "0.125",
        old_cache_creation: "0",
        new_input: "0.75",
        new_output: "3.75",
        new_cache_read: "0.075",
        new_cache_creation: "0",
    },
    PricingRepair {
        model_id: "deepseek-chat",
        old_input: "0.27",
        old_output: "1.10",
        old_cache_read: "0.07",
        old_cache_creation: "0",
        new_input: "0.44",
        new_output: "1.32",
        new_cache_read: "0.014",
        new_cache_creation: "0",
    },
    PricingRepair {
        model_id: "deepseek-reasoner",
        old_input: "0.55",
        old_output: "2.19",
        old_cache_read: "0.14",
        old_cache_creation: "0",
        new_input: "0.44",
        new_output: "1.32",
        new_cache_read: "0.014",
        new_cache_creation: "0",
    },
    PricingRepair {
        model_id: "deepseek-v4.1-flash",
        old_input: "0.15",
        old_output: "0.60",
        old_cache_read: "0.003",
        old_cache_creation: "0",
        new_input: "0.3",
        new_output: "1.2",
        new_cache_read: "0.006",
        new_cache_creation: "0",
    },
    PricingRepair {
        model_id: "deepseek-v4-flash",
        old_input: "0.14",
        old_output: "0.28",
        old_cache_read: "0.0028",
        old_cache_creation: "0",
        new_input: "0.3",
        new_output: "1.2",
        new_cache_read: "0.006",
        new_cache_creation: "0",
    },
    PricingRepair {
        model_id: "deepseek-v4-pro",
        old_input: "0.435",
        old_output: "0.87",
        old_cache_read: "0.003625",
        old_cache_creation: "0",
        new_input: "1.32",
        new_output: "3.96",
        new_cache_read: "0.044",
        new_cache_creation: "0",
    },
    PricingRepair {
        model_id: "kimi-k3",
        old_input: "3.00",
        old_output: "15.00",
        old_cache_read: "0.30",
        old_cache_creation: "0",
        new_input: "3.00",
        new_output: "15.00",
        new_cache_read: "0.30",
        new_cache_creation: "3.00",
    },
    PricingRepair {
        model_id: "MiniMax-M2.1",
        old_input: "0.27",
        old_output: "0.95",
        old_cache_read: "0.03",
        old_cache_creation: "0",
        new_input: "0.30",
        new_output: "1.20",
        new_cache_read: "0.03",
        new_cache_creation: "0.375",
    },
    PricingRepair {
        model_id: "MiniMax-M2",
        old_input: "0.27",
        old_output: "0.95",
        old_cache_read: "0.03",
        old_cache_creation: "0",
        new_input: "0.30",
        new_output: "1.20",
        new_cache_read: "0.03",
        new_cache_creation: "0.375",
    },
    PricingRepair {
        model_id: "MiniMax-M2.5",
        old_input: "0.15",
        old_output: "0.95",
        old_cache_read: "0.03",
        old_cache_creation: "0",
        new_input: "0.30",
        new_output: "1.20",
        new_cache_read: "0.03",
        new_cache_creation: "0.375",
    },
    PricingRepair {
        model_id: "mimo-v2.5",
        old_input: "0.14",
        old_output: "0.29",
        old_cache_read: "0.0028",
        old_cache_creation: "0",
        new_input: "0.14",
        new_output: "0.28",
        new_cache_read: "0.0028",
        new_cache_creation: "0",
    },
    PricingRepair {
        model_id: "qwen3.8-max",
        old_input: "2",
        old_output: "6",
        old_cache_read: "0.25",
        old_cache_creation: "0",
        new_input: "2",
        new_output: "6",
        new_cache_read: "0.25",
        new_cache_creation: "2.50",
    },
    PricingRepair {
        model_id: "qwen3.8-flash",
        old_input: "0.16",
        old_output: "0.47",
        old_cache_read: "0.016",
        old_cache_creation: "0",
        new_input: "0.15",
        new_output: "0.47",
        new_cache_read: "0.016",
        new_cache_creation: "0.20",
    },
    PricingRepair {
        model_id: "grok-4.5",
        old_input: "2",
        old_output: "6",
        old_cache_read: "0.50",
        old_cache_creation: "0",
        new_input: "2",
        new_output: "6",
        new_cache_read: "0.30",
        new_cache_creation: "0",
    },
    PricingRepair {
        model_id: "o3-mini",
        old_input: "0.55",
        old_output: "2.20",
        old_cache_read: "0.55",
        old_cache_creation: "0",
        new_input: "1.10",
        new_output: "4.40",
        new_cache_read: "0.55",
        new_cache_creation: "0",
    },
];

/// One remote source the sync touched, in attempt order. `error` is `None` for
/// the source that succeeded, so the caller can tell a primary-source success
/// (`attempts.len() == 1`) from a mirror fallback.
#[derive(Debug, Clone, Serialize)]
pub struct ModelPricingSyncAttempt {
    pub url: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelPricingSyncResult {
    pub inserted_count: usize,
    /// Source that produced the rows, i.e. the last entry of `attempts`.
    pub source_url: String,
    pub attempts: Vec<ModelPricingSyncAttempt>,
}

pub fn set_cache_dir(dir: PathBuf) {
    let _ = CACHE_DIR.set(dir);
}

fn get_cache_file_path() -> Option<PathBuf> {
    CACHE_DIR.get().map(|dir| dir.join(CACHE_FILE_NAME))
}

pub fn get_model_pricing_cache_path() -> Option<PathBuf> {
    get_cache_file_path()
}

/// Removes the obsolete v1 `model_pricing.json` left in app data by older
/// releases. It is only a stale cache of official defaults, so it is deleted
/// rather than migrated; failures are logged and never block startup.
pub fn cleanup_legacy_cache_file(dir: &std::path::Path) {
    let legacy_path = dir.join(LEGACY_CACHE_FILE_NAME);
    if !legacy_path.exists() {
        return;
    }
    match fs::remove_file(&legacy_path) {
        Ok(()) => log::info!(
            "[ModelPricing] Removed legacy v1 pricing cache: {}",
            legacy_path.display()
        ),
        Err(error) => log::warn!(
            "[ModelPricing] Failed to remove legacy v1 pricing cache {}: {}",
            legacy_path.display(),
            error
        ),
    }
}

pub fn ensure_seeded_from_cache(conn: &Connection) -> Result<usize, String> {
    let Some(path) = get_cache_file_path() else {
        return Ok(0);
    };
    if !path.exists() {
        return Ok(0);
    }

    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) => {
            log::warn!("[ModelPricing] Ignoring unreadable cache: {}", error);
            return Ok(0);
        }
    };
    match seed_from_json_str(conn, &content, "cached model pricing") {
        Ok(inserted_count) => Ok(inserted_count),
        Err(error) => {
            log::warn!("[ModelPricing] Ignoring invalid cache: {}", error);
            Ok(0)
        }
    }
}

pub fn ensure_seeded_from_bundled(conn: &Connection) -> Result<usize, String> {
    seed_from_json_str(conn, BUNDLED_MODEL_PRICING_JSON, "bundled model pricing")
}

pub fn ensure_seeded(conn: &Connection) -> Result<usize, String> {
    // Repair outdated official base prices before seeding/backfilling tiers: the
    // tier backfill only fires while all four stored costs still equal the
    // current official defaults, and it records each processed model id once.
    let mut repaired_count = repair_known_outdated_pricing(conn)?;
    let cache_inserted_count = ensure_seeded_from_cache(conn)?;
    let bundled_inserted_count = ensure_seeded_from_bundled(conn)?;
    // A stale cache file can insert outdated default prices after the first
    // repair, so run the repair once more as a fallback.
    repaired_count += repair_known_outdated_pricing(conn)?;
    if repaired_count > 0 {
        log::info!(
            "[ModelPricing] Repaired {} outdated default price rows",
            repaired_count
        );
    }
    // The count keeps meaning "newly inserted rows"; repairs and empty-tier
    // fills are logged only.
    Ok(cache_inserted_count + bundled_inserted_count)
}

/// Corrects bundled default prices that changed after release, but only while
/// all four columns still match the outdated defaults. Inserts stay
/// `INSERT OR IGNORE`; this is the single deliberate exception to that rule.
pub fn repair_known_outdated_pricing(conn: &Connection) -> Result<usize, String> {
    let mut statement = conn
        .prepare(
            "UPDATE model_pricing SET
                input_cost_per_million = ?2,
                output_cost_per_million = ?3,
                cache_read_cost_per_million = ?4,
                cache_creation_cost_per_million = ?5
             WHERE model_id = ?1
                AND input_cost_per_million = ?6
                AND output_cost_per_million = ?7
                AND cache_read_cost_per_million = ?8
                AND cache_creation_cost_per_million = ?9",
        )
        .map_err(|error| format!("Failed to prepare model pricing repair statement: {error}"))?;

    let mut updated_count = 0;
    for repair in PRICING_REPAIRS {
        updated_count += statement
            .execute(params![
                repair.model_id,
                repair.new_input,
                repair.new_output,
                repair.new_cache_read,
                repair.new_cache_creation,
                repair.old_input,
                repair.old_output,
                repair.old_cache_read,
                repair.old_cache_creation,
            ])
            .map_err(|error| {
                format!("Failed to repair model pricing {}: {error}", repair.model_id)
            })?;
    }

    Ok(updated_count)
}

pub async fn fetch_remote_model_pricing(
    db_state: &SqliteDbState,
) -> Result<ModelPricingSyncResult, String> {
    let client = http_client::client_with_timeout(db_state, 30).await?;
    let mut attempts = Vec::with_capacity(MODEL_PRICING_REMOTE_URLS.len());

    for url in MODEL_PRICING_REMOTE_URLS {
        match fetch_one_source(&client, db_state, url).await {
            Ok(inserted_count) => {
                if !attempts.is_empty() {
                    log::info!(
                        "[ModelPricing] Synced remote pricing from fallback source {}",
                        url
                    );
                }
                attempts.push(ModelPricingSyncAttempt {
                    url: url.to_string(),
                    error: None,
                });
                return Ok(ModelPricingSyncResult {
                    inserted_count,
                    source_url: url.to_string(),
                    attempts,
                });
            }
            Err(error) => {
                log::warn!(
                    "[ModelPricing] Failed to fetch remote pricing from {}: {}",
                    url,
                    error
                );
                attempts.push(ModelPricingSyncAttempt {
                    url: url.to_string(),
                    error: Some(error),
                });
            }
        }
    }

    Err(format!(
        "All remote model pricing sources failed: {}",
        describe_attempts(&attempts)
    ))
}

fn describe_attempts(attempts: &[ModelPricingSyncAttempt]) -> String {
    attempts
        .iter()
        .map(|attempt| {
            format!(
                "{} ({})",
                attempt.url,
                attempt.error.as_deref().unwrap_or("no error recorded")
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

async fn fetch_one_source(
    client: &reqwest::Client,
    db_state: &SqliteDbState,
    url: &str,
) -> Result<usize, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("Failed to fetch remote model pricing: {error}"))?;

    if !response.status().is_success() {
        return Err(format!(
            "Remote model pricing request failed: {}",
            response.status()
        ));
    }

    let content = response
        .text()
        .await
        .map_err(|error| format!("Failed to read remote model pricing response: {error}"))?;
    let pricing_items = parse_pricing_items(&content, "remote model pricing")?;

    if let Err(error) = write_cache_file(&pricing_items) {
        log::warn!("[ModelPricing] Failed to write cache: {}", error);
    }

    let inserted_count =
        db_state.with_conn(|conn| insert_pricing_items(conn, &pricing_items, "remote model pricing"))?;
    Ok(inserted_count)
}

fn seed_from_json_str(
    conn: &Connection,
    json_content: &str,
    source_label: &str,
) -> Result<usize, String> {
    let pricing_items = parse_pricing_items(json_content, source_label)?;
    insert_pricing_items(conn, &pricing_items, source_label)
}

fn parse_pricing_items(
    json_content: &str,
    source_label: &str,
) -> Result<Vec<ModelPricingSeedItem>, String> {
    let mut pricing_items: Vec<ModelPricingSeedItem> = serde_json::from_str(json_content)
        .map_err(|error| format!("Failed to parse {source_label} JSON: {error}"))?;
    if pricing_items.is_empty() {
        return Err(format!(
            "{source_label} JSON must contain at least one pricing item"
        ));
    }

    let mut seen_model_ids = HashSet::new();
    for item in &mut pricing_items {
        item.model_id = item.model_id.trim().to_string();
        if item.model_id.is_empty() {
            return Err(format!("{source_label} contains an empty model_id"));
        }

        if !seen_model_ids.insert(item.model_id.clone()) {
            return Err(format!(
                "{source_label} contains duplicate model_id {}",
                item.model_id
            ));
        }

        item.display_name = item.display_name.trim().to_string();
        if item.display_name.is_empty() {
            return Err(format!(
                "{source_label} contains empty display_name for {}",
                item.model_id
            ));
        }

        item.input_cost_per_million = validate_cost(
            source_label,
            &item.model_id,
            "input_cost_per_million",
            &item.input_cost_per_million,
        )?;
        item.output_cost_per_million = validate_cost(
            source_label,
            &item.model_id,
            "output_cost_per_million",
            &item.output_cost_per_million,
        )?;
        item.cache_read_cost_per_million = validate_cost(
            source_label,
            &item.model_id,
            "cache_read_cost_per_million",
            &item.cache_read_cost_per_million,
        )?;
        item.cache_creation_cost_per_million = validate_cost(
            source_label,
            &item.model_id,
            "cache_creation_cost_per_million",
            &item.cache_creation_cost_per_million,
        )?;
        item.context_tiers = normalize_context_tiers(std::mem::take(&mut item.context_tiers))
            .map_err(|error| {
                format!(
                    "{source_label} has invalid context_tiers for {}: {error}",
                    item.model_id
                )
            })?;
    }

    Ok(pricing_items)
}

fn validate_cost(
    source_label: &str,
    model_id: &str,
    field_name: &str,
    value: &str,
) -> Result<String, String> {
    let trimmed_value = value.trim();
    if trimmed_value.is_empty() {
        return Err(format!(
            "{source_label} has empty {field_name} for {model_id}"
        ));
    }

    let parsed = Decimal::from_str(trimmed_value).map_err(|error| {
        format!("{source_label} has invalid {field_name} for {model_id}: {error}")
    })?;
    if parsed < Decimal::ZERO {
        return Err(format!(
            "{source_label} has negative {field_name} for {model_id}"
        ));
    }

    Ok(trimmed_value.to_string())
}

fn settings_table_exists(conn: &Connection) -> Result<bool, String> {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'settings'",
        [],
        |_| Ok(()),
    )
    .optional()
    .map(|row| row.is_some())
    .map_err(|error| format!("Failed to inspect settings table: {error}"))
}

fn load_tier_backfilled_model_ids(conn: &Connection) -> Result<HashSet<String>, String> {
    if !settings_table_exists(conn)? {
        return Ok(HashSet::new());
    }
    let raw: Option<String> = conn
        .query_row(
            "SELECT CAST(json_extract(data, '$.model_ids') AS TEXT)
             FROM settings WHERE id = ?1",
            params![TIER_BACKFILL_SETTING_ID],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| format!("Failed to read model pricing tier backfill state: {error}"))?;
    Ok(raw
        .and_then(|value| serde_json::from_str::<Vec<String>>(&value).ok())
        .map(|model_ids| model_ids.into_iter().collect())
        .unwrap_or_default())
}

fn save_tier_backfilled_model_ids(
    conn: &Connection,
    model_ids: &HashSet<String>,
) -> Result<(), String> {
    if !settings_table_exists(conn)? {
        return Ok(());
    }
    let mut sorted_model_ids = model_ids.iter().cloned().collect::<Vec<_>>();
    sorted_model_ids.sort();
    let data = serde_json::json!({ "model_ids": sorted_model_ids }).to_string();
    let timestamp = chrono::Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO settings (id, data, created_at, updated_at)
         VALUES (?1, jsonb(?2), ?3, ?3)
         ON CONFLICT(id) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
        params![TIER_BACKFILL_SETTING_ID, data, timestamp],
    )
    .map_err(|error| format!("Failed to save model pricing tier backfill state: {error}"))?;
    Ok(())
}

fn insert_pricing_items(
    conn: &Connection,
    pricing_items: &[ModelPricingSeedItem],
    source_label: &str,
) -> Result<usize, String> {
    let mut insert_statement = conn
        .prepare(
            "INSERT OR IGNORE INTO model_pricing (
                model_id, display_name, input_cost_per_million, output_cost_per_million,
                cache_read_cost_per_million, cache_creation_cost_per_million, context_tiers
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .map_err(|error| format!("Failed to prepare {source_label} seed statement: {error}"))?;
    // Existing rows keep their prices; only legacy rows that never configured
    // tiers (`'[]'`), still carry all four official base prices, and have not
    // been backfilled before accept the bundled/remote tier defaults.
    let mut fill_tiers_statement = conn
        .prepare(
            "UPDATE model_pricing SET context_tiers = ?2
             WHERE model_id = ?1
               AND context_tiers = '[]'
               AND input_cost_per_million = ?3
               AND output_cost_per_million = ?4
               AND cache_read_cost_per_million = ?5
               AND cache_creation_cost_per_million = ?6",
        )
        .map_err(|error| format!("Failed to prepare {source_label} tier statement: {error}"))?;

    let backfilled_model_ids = load_tier_backfilled_model_ids(conn)?;
    let mut tiered_model_ids = Vec::new();
    let mut inserted_count = 0;
    for item in pricing_items {
        let context_tiers_json = if item.context_tiers.is_empty() {
            "[]".to_string()
        } else {
            serde_json::to_string(&item.context_tiers).map_err(|error| {
                format!(
                    "Failed to serialize context_tiers for {} from {source_label}: {error}",
                    item.model_id
                )
            })?
        };
        inserted_count += insert_statement
            .execute(params![
                item.model_id,
                item.display_name,
                item.input_cost_per_million,
                item.output_cost_per_million,
                item.cache_read_cost_per_million,
                item.cache_creation_cost_per_million,
                context_tiers_json,
            ])
            .map_err(|error| {
                format!(
                    "Failed to seed model pricing {} from {source_label}: {error}",
                    item.model_id
                )
            })?;
        if !item.context_tiers.is_empty() {
            tiered_model_ids.push(item.model_id.clone());
            if !backfilled_model_ids.contains(&item.model_id) {
                fill_tiers_statement
                    .execute(params![
                        item.model_id,
                        context_tiers_json,
                        item.input_cost_per_million,
                        item.output_cost_per_million,
                        item.cache_read_cost_per_million,
                        item.cache_creation_cost_per_million,
                    ])
                    .map_err(|error| {
                        format!(
                            "Failed to fill context tiers for {} from {source_label}: {error}",
                            item.model_id
                        )
                    })?;
            }
        }
    }

    if !tiered_model_ids.is_empty() {
        let mut merged_model_ids = backfilled_model_ids;
        merged_model_ids.extend(tiered_model_ids);
        save_tier_backfilled_model_ids(conn, &merged_model_ids)?;
    }

    Ok(inserted_count)
}

fn write_cache_file(pricing_items: &[ModelPricingSeedItem]) -> Result<(), String> {
    let path = get_cache_file_path()
        .ok_or_else(|| "Model pricing cache directory not initialized".to_string())?;
    write_cache_file_to(&path, pricing_items)
}

fn write_cache_file_to(
    path: &std::path::Path,
    pricing_items: &[ModelPricingSeedItem],
) -> Result<(), String> {
    let json = serde_json::to_string_pretty(pricing_items)
        .map_err(|error| format!("Failed to serialize model pricing cache: {error}"))?;
    write_json_cache_file(path, &json, "model pricing")
}

fn write_json_cache_file(path: &std::path::Path, json: &str, label: &str) -> Result<(), String> {
    let tmp_path = path.with_extension("json.tmp");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {label} cache directory: {error}"))?;
    }

    fs::write(&tmp_path, json)
        .map_err(|error| format!("Failed to write {label} tmp cache: {error}"))?;
    fs::rename(&tmp_path, path)
        .map_err(|error| format!("Failed to rename {label} tmp cache: {error}"))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_table(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE model_pricing (
                model_id TEXT PRIMARY KEY NOT NULL,
                display_name TEXT NOT NULL,
                input_cost_per_million TEXT NOT NULL DEFAULT '0',
                output_cost_per_million TEXT NOT NULL DEFAULT '0',
                cache_read_cost_per_million TEXT NOT NULL DEFAULT '0',
                cache_creation_cost_per_million TEXT NOT NULL DEFAULT '0',
                context_tiers TEXT NOT NULL DEFAULT '[]'
            );",
        )
        .expect("create model_pricing table");
    }

    fn create_test_settings_table(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE settings (
                id TEXT PRIMARY KEY NOT NULL,
                data BLOB NOT NULL CHECK (json_valid(data, 4)),
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );",
        )
        .expect("create settings table");
    }

    #[test]
    fn remote_pricing_sources_mirror_the_bundled_price_list() {
        // A single source is what let issue #390 go unnoticed: when the only host
        // is unreachable the sync fails with nothing but a swallowable error.
        assert!(MODEL_PRICING_REMOTE_URLS.len() >= 2);
        for url in MODEL_PRICING_REMOTE_URLS {
            assert!(
                url.starts_with("https://"),
                "{url} must be served over https"
            );
            assert!(
                url.ends_with("/tauri/resources/model_pricing_v2.json"),
                "{url} must mirror the bundled price list path"
            );
        }
        // Canonical host first, CDN mirror second: callers read "more than one
        // attempt" as "the primary source failed".
        assert!(MODEL_PRICING_REMOTE_URLS[0].contains("raw.githubusercontent.com"));
        assert!(MODEL_PRICING_REMOTE_URLS[1].contains("cdn.jsdelivr.net"));
    }

    #[test]
    fn bundled_model_pricing_json_is_valid() {
        let pricing_items =
            parse_pricing_items(BUNDLED_MODEL_PRICING_JSON, "bundled model pricing")
                .expect("bundled pricing");
        assert!(!pricing_items.is_empty());
    }

    #[test]
    fn bundled_model_pricing_includes_gpt_5_6_and_grok_4_5() {
        let pricing_items =
            parse_pricing_items(BUNDLED_MODEL_PRICING_JSON, "bundled model pricing")
                .expect("bundled pricing");

        for (model_id, input, output, cache_read, cache_creation) in [
            ("gpt-6.3-astra", "8", "40", "0.40", "10"),
            ("gpt-6-astra", "10", "50", "1", "12.5"),
            ("gpt-6.1-sol", "2", "10", "0.10", "2.5"),
            // Sonnet 5.5 ships at Sonnet 5's permanent $2/$10 rate; Anthropic
            // cancelled the $3/$15 increase, so both rows stay at $2/$10.
            // Cache reads diverged on 2026-10-07: the Haiku 5.5 launch halved
            // Sonnet 5.5's to $0.10 while Sonnet 5 stays at $0.20.
            ("claude-sonnet-5-5", "2", "10", "0.10", "2.50"),
            ("claude-sonnet-5", "2", "10", "0.20", "2.50"),
            // Mythos 5.2 matches Fable 5.2's spec and price and is priced
            // without a preset entry because it is invite-only.
            ("claude-mythos-5-2", "8", "40", "0.20", "10"),
            ("gpt-5.6", "5", "30", "0.50", "6.25"),
            ("gpt-5.6-sol", "5", "30", "0.50", "6.25"),
            ("gpt-5.6-terra", "2", "12", "0.20", "2.50"),
            ("gpt-5.6-luna", "0.20", "1.20", "0.02", "0.25"),
            ("grok-4.5", "2", "6", "0.30", "0"),
            ("grok-4.5-latest", "2", "6", "0.50", "0"),
            ("grok-build-latest", "2", "6", "0.50", "0"),
            // Published models that had no price at all before issue #390: a
            // missing row means native session rows for them cost `0` with
            // `cost_source = "unavailable"`. Values mirror the vendor entries in
            // `resources/models.dev.json`.
            ("gpt-5.3-codex-spark", "1.75", "14", "0.175", "0"),
            ("gpt-5.4-pro", "30", "180", "0", "0"),
            ("glm-5-turbo", "1.2", "4", "0.24", "0"),
            ("gemini-2.0-flash-lite", "0.075", "0.3", "0", "0"),
            ("claude-sonnet-4-0", "3", "15", "0.30", "3.75"),
            ("claude-3-7-sonnet-latest", "3", "15", "0.30", "3.75"),
            // Newly published presets must not silently fall back to
            // `cost_source = "unavailable"` because their price row was missed.
            ("glm-5.4", "1.4", "4.4", "0.26", "0"),
            ("MiniMax-M4", "0.80", "3.10", "0.05", "0"),
            ("step-5", "1.00", "2.70", "0.10", "0"),
            ("qwen4-35b-a3b", "0.06", "0.36", "0.003", "0.075"),
            ("deepseek-v4.1-flash-1017", "0.3", "1.2", "0.006", "0"),
            ("deepseek-v4.1-flash-1214", "0.3", "1.2", "0.006", "0"),
            ("gemini-4-carbon", "4", "20", "0.20", "0"),
            ("gemini-4-neon", "3", "15", "0.15", "0"),
            ("gemini-4-hydrogen", "1.50", "7.50", "0.075", "0"),
            ("gemini-4-argon", "4", "20", "0.20", "0"),
            // Claude 5.6 keeps 5.5's pricing and inherits its halved cache read
            // (Opus 5.6 $0.20, Sonnet 5.6 $0.10) with no long-context surcharge.
            ("claude-opus-5-6", "4", "20", "0.20", "5"),
            ("claude-sonnet-5-6", "2", "10", "0.10", "2.50"),
            ("kimi-k3.2-flash", "0.30", "1.20", "0.006", "0.30"),
            ("k3.2-flash", "0.30", "1.20", "0.006", "0.30"),
            // GPT-6.2 Cyber is limited-access (Daybreak Red), so it is priced
            // without a preset entry, like Mythos and gpt-5.6-cyber.
            ("gpt-6.2-cyber", "40", "200", "2", "50"),
        ] {
            let pricing = pricing_items
                .iter()
                .find(|pricing| pricing.model_id == model_id)
                .unwrap_or_else(|| panic!("bundled pricing should include {model_id}"));

            assert_eq!(pricing.input_cost_per_million, input);
            assert_eq!(pricing.output_cost_per_million, output);
            assert_eq!(pricing.cache_read_cost_per_million, cache_read);
            assert_eq!(pricing.cache_creation_cost_per_million, cache_creation);
        }
    }

    #[test]
    fn bundled_model_pricing_includes_mistral_5_muse_hy4_and_doubao_seed_2_2() {
        let pricing_items =
            parse_pricing_items(BUNDLED_MODEL_PRICING_JSON, "bundled model pricing")
                .expect("bundled pricing");

        for (model_id, input, output, cache_read, cache_creation) in [
            ("mistral-5-flash", "0.21", "0.60", "0.025", "0"),
            ("mistral-5-0-flash", "0.21", "0.60", "0.025", "0"),
            ("mistral-5-nano", "0.105", "0.30", "0.0125", "0"),
            ("mistral-5-0-nano", "0.105", "0.30", "0.0125", "0"),
            ("muse-wonder-1.0", "4", "20", "0.20", "0"),
            ("muse-spark-1.3", "1.25", "4.25", "0.15", "0"),
            ("hy4", "0.834", "2.501", "0.042", "0"),
            ("hy4-flash", "0.07", "0.281", "0.003", "0"),
            ("hy4.1-flash", "0.07", "0.281", "0.003", "0"),
            ("doubao-seed-2.2-turbo", "0.42", "2.1", "0.021", "0"),
            ("doubao-seed-2-2-turbo", "0.42", "2.1", "0.021", "0"),
        ] {
            let pricing = pricing_items
                .iter()
                .find(|pricing| pricing.model_id == model_id)
                .unwrap_or_else(|| panic!("bundled pricing should include {model_id}"));

            assert_eq!(pricing.input_cost_per_million, input);
            assert_eq!(pricing.output_cost_per_million, output);
            assert_eq!(pricing.cache_read_cost_per_million, cache_read);
            assert_eq!(pricing.cache_creation_cost_per_million, cache_creation);
        }
    }

    #[test]
    fn seed_inserts_missing_rows_and_preserves_existing_rows() {
        let conn = Connection::open_in_memory().expect("sqlite");
        create_test_table(&conn);

        let json = r#"[
          {
            "model_id": "seed-model-a",
            "display_name": "Seed Model A",
            "input_cost_per_million": "1",
            "output_cost_per_million": "2",
            "cache_read_cost_per_million": "0.1",
            "cache_creation_cost_per_million": "0.2"
          },
          {
            "model_id": "seed-model-b",
            "display_name": "Seed Model B",
            "input_cost_per_million": "3",
            "output_cost_per_million": "4",
            "cache_read_cost_per_million": "0.3",
            "cache_creation_cost_per_million": "0.4"
          }
        ]"#;

        assert_eq!(seed_from_json_str(&conn, json, "test pricing").unwrap(), 2);
        conn.execute(
            "UPDATE model_pricing SET input_cost_per_million = ?1 WHERE model_id = ?2",
            params!["9", "seed-model-a"],
        )
        .expect("update custom price");

        assert_eq!(seed_from_json_str(&conn, json, "test pricing").unwrap(), 0);
        let preserved_input: String = conn
            .query_row(
                "SELECT input_cost_per_million FROM model_pricing WHERE model_id = ?1",
                params!["seed-model-a"],
                |row| row.get(0),
            )
            .expect("query preserved price");
        assert_eq!(preserved_input, "9");
    }

    #[test]
    fn seed_rejects_duplicate_model_ids() {
        let json = r#"[
          {
            "model_id": "duplicate-model",
            "display_name": "Duplicate Model",
            "input_cost_per_million": "1",
            "output_cost_per_million": "2",
            "cache_read_cost_per_million": "0.1",
            "cache_creation_cost_per_million": "0.2"
          },
          {
            "model_id": "duplicate-model",
            "display_name": "Duplicate Model Again",
            "input_cost_per_million": "3",
            "output_cost_per_million": "4",
            "cache_read_cost_per_million": "0.3",
            "cache_creation_cost_per_million": "0.4"
          }
        ]"#;

        let error = parse_pricing_items(json, "test pricing").expect_err("duplicate rejected");
        assert!(error.contains("duplicate model_id duplicate-model"));
    }

    #[test]
    fn seed_pricing_json_ignores_unknown_fields_for_forward_compatibility() {
        let json = r#"[
          {
            "model_id": "future-model",
            "display_name": "Future Model",
            "input_cost_per_million": "1",
            "output_cost_per_million": "2",
            "cache_read_cost_per_million": "0.1",
            "cache_creation_cost_per_million": "0.2",
            "input_cost_per_million_over_200k": "2",
            "some_future_field": {"nested": true}
          }
        ]"#;

        let items = parse_pricing_items(json, "future pricing").expect("unknown fields tolerated");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].model_id, "future-model");
        assert!(items[0].context_tiers.is_empty());
    }

    #[test]
    fn bundled_model_pricing_v2_includes_context_tiers() {
        let pricing_items =
            parse_pricing_items(BUNDLED_MODEL_PRICING_JSON, "bundled model pricing")
                .expect("bundled pricing");
        assert!(pricing_items
            .iter()
            .any(|item| !item.context_tiers.is_empty()));

        let tier_for = |model_id: &str| {
            pricing_items
                .iter()
                .find(|item| item.model_id == model_id)
                .unwrap_or_else(|| panic!("missing bundled pricing for {model_id}"))
        };
        let gpt = tier_for("gpt-6.3-astra");
        assert_eq!(gpt.context_tiers[0].over_tokens, 272_000);
        assert_eq!(gpt.context_tiers[0].input_cost_per_million.as_deref(), Some("16"));
        assert_eq!(gpt.context_tiers[0].output_cost_per_million.as_deref(), Some("60"));
        assert_eq!(
            gpt.context_tiers[0].cache_read_cost_per_million.as_deref(),
            Some("0.80")
        );
        assert_eq!(
            gpt.context_tiers[0].cache_creation_cost_per_million.as_deref(),
            Some("20")
        );

        let haiku = tier_for("claude-haiku-5-5");
        assert_eq!(haiku.context_tiers[0].over_tokens, 100_000);
        assert_eq!(
            haiku.context_tiers[0].input_cost_per_million.as_deref(),
            Some("0.50")
        );
        assert_eq!(
            haiku.context_tiers[0].output_cost_per_million.as_deref(),
            Some("2.50")
        );

        let gemini = tier_for("gemini-3.1-pro-preview");
        assert_eq!(gemini.context_tiers[0].over_tokens, 200_000);
        assert_eq!(gemini.context_tiers[0].output_cost_per_million.as_deref(), Some("18"));
        assert_eq!(gemini.context_tiers[0].cache_creation_cost_per_million, None);

        let minimax = tier_for("MiniMax-M3");
        assert_eq!(minimax.context_tiers[0].over_tokens, 512_000);
        assert_eq!(
            minimax.context_tiers[0].input_cost_per_million.as_deref(),
            Some("0.60")
        );

        let cyber = tier_for("gpt-6.2-cyber");
        assert_eq!(cyber.context_tiers[0].over_tokens, 272_000);
        assert_eq!(
            cyber.context_tiers[0].input_cost_per_million.as_deref(),
            Some("80")
        );
        assert_eq!(
            cyber.context_tiers[0].output_cost_per_million.as_deref(),
            Some("300")
        );
        assert_eq!(
            cyber.context_tiers[0].cache_read_cost_per_million.as_deref(),
            Some("4")
        );
        assert_eq!(
            cyber.context_tiers[0].cache_creation_cost_per_million.as_deref(),
            Some("100")
        );
    }

    #[test]
    fn seed_from_json_fills_tiers_only_on_rows_without_configured_tiers() {
        let conn = Connection::open_in_memory().expect("sqlite");
        create_test_table(&conn);
        conn.execute_batch(
            "INSERT INTO model_pricing (
                model_id, display_name, input_cost_per_million, output_cost_per_million,
                cache_read_cost_per_million, cache_creation_cost_per_million, context_tiers
             ) VALUES
                ('tier-empty-row', 'Empty', '8', '40', '0.4', '10', '[]'),
                ('tier-custom-row', 'Custom', '8', '40', '0.4', '10',
                 '[{\"over_tokens\":500000,\"input_cost_per_million\":\"99\"}]'),
                ('tier-user-price-row', 'User Price', '9', '40', '0.4', '10', '[]');",
        )
        .expect("insert rows");
        let pricing_json = r#"[
          {
            "model_id": "tier-empty-row",
            "display_name": "Empty Official",
            "input_cost_per_million": "8",
            "output_cost_per_million": "40",
            "cache_read_cost_per_million": "0.4",
            "cache_creation_cost_per_million": "10",
            "context_tiers": [
              {
                "over_tokens": 272000,
                "input_cost_per_million": "16",
                "output_cost_per_million": "60",
                "cache_read_cost_per_million": "0.80",
                "cache_creation_cost_per_million": "20"
              }
            ]
          },
          {
            "model_id": "tier-custom-row",
            "display_name": "Custom Official",
            "input_cost_per_million": "8",
            "output_cost_per_million": "40",
            "cache_read_cost_per_million": "0.4",
            "cache_creation_cost_per_million": "10",
            "context_tiers": [
              {
                "over_tokens": 272000,
                "input_cost_per_million": "16"
              }
            ]
          },
          {
            "model_id": "tier-user-price-row",
            "display_name": "User Price Official",
            "input_cost_per_million": "8",
            "output_cost_per_million": "40",
            "cache_read_cost_per_million": "0.4",
            "cache_creation_cost_per_million": "10",
            "context_tiers": [
              {
                "over_tokens": 272000,
                "input_cost_per_million": "16"
              }
            ]
          },
          {
            "model_id": "tier-missing-row",
            "display_name": "Missing",
            "input_cost_per_million": "1",
            "output_cost_per_million": "2",
            "cache_read_cost_per_million": "0.1",
            "cache_creation_cost_per_million": "0.2",
            "context_tiers": [
              {
                "over_tokens": 272000,
                "input_cost_per_million": "3"
              }
            ]
          }
        ]"#;

        assert_eq!(
            seed_from_json_str(&conn, pricing_json, "test pricing").unwrap(),
            1,
            "only the missing row is inserted"
        );

        let (empty_input, filled): (String, String) = conn
            .query_row(
                "SELECT input_cost_per_million, context_tiers FROM model_pricing WHERE model_id = 'tier-empty-row'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("query filled row");
        assert_eq!(empty_input, "8", "existing user price must not be overwritten");
        assert!(filled.contains("\"over_tokens\":272000"));
        assert!(filled.contains("\"input_cost_per_million\":\"16\""));

        let preserved: String = conn
            .query_row(
                "SELECT context_tiers FROM model_pricing WHERE model_id = 'tier-custom-row'",
                [],
                |row| row.get(0),
            )
            .expect("query custom row");
        assert_eq!(
            preserved,
            r#"[{"over_tokens":500000,"input_cost_per_million":"99"}]"#
        );

        let (user_price_input, user_price_tiers): (String, String) = conn
            .query_row(
                "SELECT input_cost_per_million, context_tiers FROM model_pricing WHERE model_id = 'tier-user-price-row'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("query user-priced row");
        assert_eq!(user_price_input, "9");
        assert_eq!(
            user_price_tiers, "[]",
            "a row whose base price differs from the official default must not be backfilled"
        );

        let inserted: String = conn
            .query_row(
                "SELECT context_tiers FROM model_pricing WHERE model_id = 'tier-missing-row'",
                [],
                |row| row.get(0),
            )
            .expect("query inserted row");
        assert!(inserted.contains("\"input_cost_per_million\":\"3\""));

        // Reapplying the same document is a no-op for inserts and tiers.
        assert_eq!(
            seed_from_json_str(&conn, pricing_json, "test pricing").unwrap(),
            0
        );
        let still_filled: String = conn
            .query_row(
                "SELECT context_tiers FROM model_pricing WHERE model_id = 'tier-empty-row'",
                [],
                |row| row.get(0),
            )
            .expect("query filled row again");
        assert_eq!(still_filled, filled);
    }

    #[test]
    fn seed_records_backfill_state_and_never_refills_user_cleared_tiers() {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        db.with_conn(|conn| {
            // The initial open already backfilled the bundled official tiers.
            let initial_tiers: String = conn
                .query_row(
                    "SELECT context_tiers FROM model_pricing WHERE model_id = 'gpt-6.3-astra'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())?;
            assert!(
                initial_tiers.contains("\"over_tokens\":272000"),
                "bundled tier row should be seeded: {initial_tiers}"
            );

            // The user deliberately clears the tiers and saves.
            conn.execute(
                "UPDATE model_pricing SET context_tiers = '[]' WHERE model_id = 'gpt-6.3-astra'",
                [],
            )
            .map_err(|error| error.to_string())?;

            // Restart / remote sync re-runs the same seed and must keep `[]`.
            ensure_seeded_from_bundled(conn)?;
            let cleared_tiers: String = conn
                .query_row(
                    "SELECT context_tiers FROM model_pricing WHERE model_id = 'gpt-6.3-astra'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())?;
            assert_eq!(cleared_tiers, "[]");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn ensure_seeded_repairs_outdated_base_prices_before_backfilling_tiers() {
        let conn = Connection::open_in_memory().expect("sqlite");
        create_test_table(&conn);
        create_test_settings_table(&conn);
        conn.execute(
            "INSERT INTO model_pricing (
                model_id, display_name, input_cost_per_million, output_cost_per_million,
                cache_read_cost_per_million, cache_creation_cost_per_million, context_tiers
             ) VALUES ('gpt-5.6-terra', 'GPT-5.6 Terra', '2.50', '15', '0.25', '3.125', '[]')",
            [],
        )
        .expect("insert outdated official row");

        // The remaining bundled models are inserted as missing rows; the
        // outdated row itself keeps its place and must be repaired + backfilled.
        assert!(ensure_seeded(&conn).unwrap() > 0);

        let (repaired, tiers): (String, String) = conn
            .query_row(
                "SELECT input_cost_per_million || ' / ' || output_cost_per_million || ' / '
                        || cache_read_cost_per_million || ' / ' || cache_creation_cost_per_million,
                        context_tiers
                 FROM model_pricing WHERE model_id = 'gpt-5.6-terra'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("query repaired row");
        assert_eq!(repaired, "2 / 12 / 0.20 / 2.50");
        assert_eq!(
            tiers,
            r#"[{"over_tokens":272000,"input_cost_per_million":"4","output_cost_per_million":"18","cache_read_cost_per_million":"0.40","cache_creation_cost_per_million":"5"}]"#,
            "repaired official base prices must still receive the bundled context tiers"
        );

        // Clearing tiers afterwards is a user choice and must survive a re-seed.
        conn.execute(
            "UPDATE model_pricing SET context_tiers = '[]' WHERE model_id = 'gpt-5.6-terra'",
            [],
        )
        .expect("clear tiers");
        ensure_seeded(&conn).expect("second seed");
        let cleared_tiers: String = conn
            .query_row(
                "SELECT context_tiers FROM model_pricing WHERE model_id = 'gpt-5.6-terra'",
                [],
                |row| row.get(0),
            )
            .expect("query cleared tiers");
        assert_eq!(cleared_tiers, "[]");
    }

    #[test]
    fn seed_does_not_backfill_tiers_for_edited_base_price_with_settings_table() {
        let conn = Connection::open_in_memory().expect("sqlite");
        create_test_table(&conn);
        create_test_settings_table(&conn);
        conn.execute(
            "INSERT INTO model_pricing (
                model_id, display_name, input_cost_per_million, output_cost_per_million,
                cache_read_cost_per_million, cache_creation_cost_per_million, context_tiers
             ) VALUES ('edited-official-model', 'Edited', '9', '40', '0.4', '10', '[]')",
            [],
        )
        .expect("insert edited row");
        let pricing_json = r#"[
          {
            "model_id": "edited-official-model",
            "display_name": "Official",
            "input_cost_per_million": "8",
            "output_cost_per_million": "40",
            "cache_read_cost_per_million": "0.4",
            "cache_creation_cost_per_million": "10",
            "context_tiers": [
              {
                "over_tokens": 272000,
                "input_cost_per_million": "16"
              }
            ]
          }
        ]"#;

        assert_eq!(
            seed_from_json_str(&conn, pricing_json, "test pricing").unwrap(),
            0
        );
        let (input, tiers): (String, String) = conn
            .query_row(
                "SELECT input_cost_per_million, context_tiers FROM model_pricing
                 WHERE model_id = 'edited-official-model'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("query edited row");
        assert_eq!(input, "9");
        assert_eq!(tiers, "[]");

        // The processed model id is still recorded so future syncs skip it.
        let recorded = load_tier_backfilled_model_ids(&conn).expect("load backfill state");
        assert!(recorded.contains("edited-official-model"));
    }

    #[test]
    fn seed_rejects_invalid_context_tier_definitions() {
        let invalid_tiers = [
            r#"[{"over_tokens":0,"input_cost_per_million":"1"}]"#,
            r#"[{"over_tokens":10}]"#,
            r#"[{"over_tokens":10,"input_cost_per_million":"-1"}]"#,
            r#"[{"over_tokens":10,"input_cost_per_million":"1"},{"over_tokens":10,"output_cost_per_million":"2"}]"#,
        ];
        for tiers in invalid_tiers {
            let json = format!(
                r#"[{{
                    "model_id": "invalid-tier-model",
                    "display_name": "Invalid Tier",
                    "input_cost_per_million": "1",
                    "output_cost_per_million": "2",
                    "cache_read_cost_per_million": "0.1",
                    "cache_creation_cost_per_million": "0.2",
                    "context_tiers": {tiers}
                }}]"#
            );
            assert!(
                parse_pricing_items(&json, "test pricing").is_err(),
                "invalid context_tiers must be rejected: {tiers}"
            );
        }
        assert!(parse_pricing_items("[]", "test pricing").is_err());
    }

    #[test]
    fn pricing_v2_cache_round_trips_base_prices_and_tiers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache_path = dir.path().join(CACHE_FILE_NAME);
        assert_eq!(CACHE_FILE_NAME, "model_pricing_v2.json");
        let source = parse_pricing_items(
            r#"[
              {
                "model_id": "cache-base-model",
                "display_name": "Cache Base",
                "input_cost_per_million": "1",
                "output_cost_per_million": "2",
                "cache_read_cost_per_million": "0.1",
                "cache_creation_cost_per_million": "0.2"
              },
              {
                "model_id": "cache-tier-model",
                "display_name": "Cache Tier",
                "input_cost_per_million": "8",
                "output_cost_per_million": "40",
                "cache_read_cost_per_million": "0.4",
                "cache_creation_cost_per_million": "10",
                "context_tiers": [
                  {
                    "over_tokens": 272000,
                    "input_cost_per_million": "16",
                    "output_cost_per_million": "60"
                  }
                ]
              }
            ]"#,
            "cache source",
        )
        .expect("parse cache source");

        write_cache_file_to(&cache_path, &source).expect("write v2 cache");
        let written = fs::read_to_string(&cache_path).expect("read v2 cache");
        assert!(written.contains("\"model_id\": \"cache-tier-model\""));
        assert!(written.contains("\"context_tiers\""));
        assert_eq!(
            written.matches("\"context_tiers\"").count(),
            1,
            "empty tiers are omitted from the cache JSON"
        );

        let conn = Connection::open_in_memory().expect("sqlite");
        create_test_table(&conn);
        assert_eq!(
            seed_from_json_str(&conn, &written, "cached model pricing").unwrap(),
            2
        );
        let tiers: String = conn
            .query_row(
                "SELECT context_tiers FROM model_pricing WHERE model_id = 'cache-tier-model'",
                [],
                |row| row.get(0),
            )
            .expect("query cached tiers");
        assert!(tiers.contains("\"over_tokens\":272000"));
        assert!(tiers.contains("\"input_cost_per_million\":\"16\""));
    }

    #[test]
    fn cleanup_legacy_cache_file_removes_only_v1_cache() {
        let dir = tempfile::tempdir().expect("tempdir");
        let legacy_path = dir.path().join(LEGACY_CACHE_FILE_NAME);
        let current_path = dir.path().join(CACHE_FILE_NAME);
        assert_eq!(LEGACY_CACHE_FILE_NAME, "model_pricing.json");
        let legacy_content = r#"[{"model_id":"legacy-model"}]"#;
        let current_content = r#"[{"model_id":"current-model","context_tiers":[]}]"#;
        fs::write(&legacy_path, legacy_content).expect("write legacy v1 cache");
        fs::write(&current_path, current_content).expect("write v2 cache");

        cleanup_legacy_cache_file(dir.path());

        assert!(!legacy_path.exists(), "legacy v1 cache must be removed");
        assert_eq!(
            fs::read_to_string(&current_path).expect("read v2 cache"),
            current_content,
            "v2 cache must remain untouched"
        );

        // Idempotent: running again on an already-cleaned directory is a no-op.
        cleanup_legacy_cache_file(dir.path());
        assert!(!legacy_path.exists());
    }

    #[test]
    fn repair_known_outdated_pricing_updates_only_matching_rows() {
        let conn = Connection::open_in_memory().expect("sqlite");
        create_test_table(&conn);
        conn.execute_batch(
            "INSERT INTO model_pricing (
                model_id, display_name, input_cost_per_million, output_cost_per_million,
                cache_read_cost_per_million, cache_creation_cost_per_million
             ) VALUES
                ('gpt-5.6-terra', 'GPT-5.6 Terra', '2.50', '15', '0.25', '3.125'),
                ('gpt-5.6-luna', 'GPT-5.6 Luna', '1', '7', '0.10', '1.25');",
        )
        .expect("insert pricing rows");

        assert_eq!(repair_known_outdated_pricing(&conn).unwrap(), 1);

        let repaired: (String, String, String, String) = conn
            .query_row(
                "SELECT input_cost_per_million, output_cost_per_million,
                        cache_read_cost_per_million, cache_creation_cost_per_million
                 FROM model_pricing WHERE model_id = 'gpt-5.6-terra'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .expect("query repaired row");
        assert_eq!(repaired, ("2".into(), "12".into(), "0.20".into(), "2.50".into()));

        // The user had edited one column, so the four-column guard must skip it.
        let untouched: (String, String, String, String) = conn
            .query_row(
                "SELECT input_cost_per_million, output_cost_per_million,
                        cache_read_cost_per_million, cache_creation_cost_per_million
                 FROM model_pricing WHERE model_id = 'gpt-5.6-luna'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .expect("query untouched row");
        assert_eq!(untouched, ("1".into(), "7".into(), "0.10".into(), "1.25".into()));
    }

    #[test]
    fn repair_known_outdated_pricing_is_idempotent() {
        let conn = Connection::open_in_memory().expect("sqlite");
        create_test_table(&conn);
        conn.execute(
            "INSERT INTO model_pricing (
                model_id, display_name, input_cost_per_million, output_cost_per_million,
                cache_read_cost_per_million, cache_creation_cost_per_million
             ) VALUES ('gemini-3.8-flash', 'Gemini 3.8 Flash', '1.50', '7.50', '0.15', '0')",
            [],
        )
        .expect("insert outdated row");

        assert!(repair_known_outdated_pricing(&conn).unwrap() > 0);
        assert_eq!(repair_known_outdated_pricing(&conn).unwrap(), 0);
    }

    #[test]
    fn pricing_repairs_match_bundled_defaults() {
        let pricing_items =
            parse_pricing_items(BUNDLED_MODEL_PRICING_JSON, "bundled model pricing")
                .expect("bundled pricing");

        for repair in PRICING_REPAIRS {
            let pricing = pricing_items
                .iter()
                .find(|pricing| pricing.model_id == repair.model_id)
                .unwrap_or_else(|| {
                    panic!("bundled pricing should include repair target {}", repair.model_id)
                });

            assert_eq!(
                pricing.input_cost_per_million, repair.new_input,
                "{} input price drifted from the repair table",
                repair.model_id
            );
            assert_eq!(
                pricing.output_cost_per_million, repair.new_output,
                "{} output price drifted from the repair table",
                repair.model_id
            );
            assert_eq!(
                pricing.cache_read_cost_per_million, repair.new_cache_read,
                "{} cache read price drifted from the repair table",
                repair.model_id
            );
            assert_eq!(
                pricing.cache_creation_cost_per_million, repair.new_cache_creation,
                "{} cache creation price drifted from the repair table",
                repair.model_id
            );
            assert!(
                repair.old_input != repair.new_input
                    || repair.old_output != repair.new_output
                    || repair.old_cache_read != repair.new_cache_read
                    || repair.old_cache_creation != repair.new_cache_creation,
                "{} repair must change at least one column",
                repair.model_id
            );
        }
    }
}
