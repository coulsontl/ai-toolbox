use super::types::{ModelPricing, ModelPricingContextTier};
use crate::db::SqliteDbState;
use rusqlite::params;
use rust_decimal::Decimal;
use std::collections::BTreeSet;
use std::str::FromStr;

pub fn get_model_pricing_list(db_state: &SqliteDbState) -> Result<Vec<ModelPricing>, String> {
    db_state.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT model_id, display_name, input_cost_per_million, output_cost_per_million,
                        cache_read_cost_per_million, cache_creation_cost_per_million,
                        context_tiers
                 FROM model_pricing
                 ORDER BY LOWER(display_name), LOWER(model_id)",
            )
            .map_err(|error| format!("Failed to prepare model pricing query: {error}"))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    ModelPricing {
                        model_id: row.get(0)?,
                        display_name: row.get(1)?,
                        input_cost_per_million: row.get(2)?,
                        output_cost_per_million: row.get(3)?,
                        cache_read_cost_per_million: row.get(4)?,
                        cache_creation_cost_per_million: row.get(5)?,
                        context_tiers: Vec::new(),
                    },
                    row.get::<_, Option<String>>(6)?,
                ))
            })
            .map_err(|error| format!("Failed to query model pricing list: {error}"))?;

        let mut pricing_list = Vec::new();
        for row in rows {
            let (mut pricing, raw_context_tiers) =
                row.map_err(|error| format!("Failed to read model pricing row: {error}"))?;
            pricing.context_tiers = match raw_context_tiers {
                Some(raw) => match parse_context_tiers_json(&raw) {
                    Ok(tiers) => tiers,
                    Err(error) => {
                        log::warn!(
                            "[ModelPricing] Ignoring invalid context_tiers for {}: {}",
                            pricing.model_id,
                            error
                        );
                        Vec::new()
                    }
                },
                None => Vec::new(),
            };
            pricing_list.push(pricing);
        }
        Ok(pricing_list)
    })
}

pub fn upsert_model_pricing(
    db_state: &SqliteDbState,
    pricing: ModelPricing,
) -> Result<ModelPricing, String> {
    let normalized_pricing = normalize_model_pricing(pricing)?;
    let context_tiers_json = serde_json::to_string(&normalized_pricing.context_tiers)
        .map_err(|error| format!("Failed to serialize context_tiers: {error}"))?;
    db_state.with_conn(|conn| {
        conn.execute(
            "INSERT INTO model_pricing (
                model_id, display_name, input_cost_per_million, output_cost_per_million,
                cache_read_cost_per_million, cache_creation_cost_per_million, context_tiers
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(model_id) DO UPDATE SET
                display_name = excluded.display_name,
                input_cost_per_million = excluded.input_cost_per_million,
                output_cost_per_million = excluded.output_cost_per_million,
                cache_read_cost_per_million = excluded.cache_read_cost_per_million,
                cache_creation_cost_per_million = excluded.cache_creation_cost_per_million,
                context_tiers = excluded.context_tiers",
            params![
                normalized_pricing.model_id,
                normalized_pricing.display_name,
                normalized_pricing.input_cost_per_million,
                normalized_pricing.output_cost_per_million,
                normalized_pricing.cache_read_cost_per_million,
                normalized_pricing.cache_creation_cost_per_million,
                context_tiers_json,
            ],
        )
        .map_err(|error| format!("Failed to upsert model pricing: {error}"))?;
        Ok(())
    })?;
    Ok(normalized_pricing)
}

pub fn delete_model_pricing(db_state: &SqliteDbState, model_id: String) -> Result<(), String> {
    let model_id = model_id.trim().to_string();
    if model_id.is_empty() {
        return Err("Model ID is required".to_string());
    }

    db_state.with_conn(|conn| {
        conn.execute(
            "DELETE FROM model_pricing WHERE model_id = ?1",
            params![model_id],
        )
        .map_err(|error| format!("Failed to delete model pricing: {error}"))?;
        Ok(())
    })
}

fn normalize_model_pricing(pricing: ModelPricing) -> Result<ModelPricing, String> {
    let model_id = pricing.model_id.trim().to_string();
    if model_id.is_empty() {
        return Err("Model ID is required".to_string());
    }

    let display_name = pricing.display_name.trim().to_string();
    if display_name.is_empty() {
        return Err("Display name is required".to_string());
    }

    Ok(ModelPricing {
        model_id,
        display_name,
        input_cost_per_million: validate_non_negative_decimal(
            "input_cost_per_million",
            &pricing.input_cost_per_million,
        )?,
        output_cost_per_million: validate_non_negative_decimal(
            "output_cost_per_million",
            &pricing.output_cost_per_million,
        )?,
        cache_read_cost_per_million: validate_non_negative_decimal(
            "cache_read_cost_per_million",
            &pricing.cache_read_cost_per_million,
        )?,
        cache_creation_cost_per_million: validate_non_negative_decimal(
            "cache_creation_cost_per_million",
            &pricing.cache_creation_cost_per_million,
        )?,
        context_tiers: normalize_context_tiers(pricing.context_tiers)?,
    })
}

/// Parse and normalize the JSON array stored in `model_pricing.context_tiers`.
pub(crate) fn parse_context_tiers_json(
    raw: &str,
) -> Result<Vec<ModelPricingContextTier>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let tiers: Vec<ModelPricingContextTier> = serde_json::from_str(trimmed)
        .map_err(|error| format!("context_tiers must be a JSON array: {error}"))?;
    normalize_context_tiers(tiers)
}

/// Validate and normalize context tiers: `over_tokens > 0`, unique thresholds,
/// at least one non-empty price per tier, non-negative decimal prices (blank
/// strings become `None`), sorted ascending by `over_tokens`.
pub(crate) fn normalize_context_tiers(
    tiers: Vec<ModelPricingContextTier>,
) -> Result<Vec<ModelPricingContextTier>, String> {
    let mut normalized = Vec::with_capacity(tiers.len());
    let mut seen_over_tokens = BTreeSet::new();
    for tier in tiers {
        if tier.over_tokens == 0 {
            return Err("context_tiers over_tokens must be greater than 0".to_string());
        }
        if !seen_over_tokens.insert(tier.over_tokens) {
            return Err(format!(
                "context_tiers contains duplicate over_tokens {}",
                tier.over_tokens
            ));
        }
        let input_cost_per_million = normalize_optional_non_negative_decimal(
            "context_tiers input_cost_per_million",
            tier.input_cost_per_million,
        )?;
        let output_cost_per_million = normalize_optional_non_negative_decimal(
            "context_tiers output_cost_per_million",
            tier.output_cost_per_million,
        )?;
        let cache_read_cost_per_million = normalize_optional_non_negative_decimal(
            "context_tiers cache_read_cost_per_million",
            tier.cache_read_cost_per_million,
        )?;
        let cache_creation_cost_per_million = normalize_optional_non_negative_decimal(
            "context_tiers cache_creation_cost_per_million",
            tier.cache_creation_cost_per_million,
        )?;
        if input_cost_per_million.is_none()
            && output_cost_per_million.is_none()
            && cache_read_cost_per_million.is_none()
            && cache_creation_cost_per_million.is_none()
        {
            return Err(format!(
                "context_tiers entry for over_tokens {} must set at least one price",
                tier.over_tokens
            ));
        }
        normalized.push(ModelPricingContextTier {
            over_tokens: tier.over_tokens,
            input_cost_per_million,
            output_cost_per_million,
            cache_read_cost_per_million,
            cache_creation_cost_per_million,
        });
    }
    normalized.sort_by_key(|tier| tier.over_tokens);
    Ok(normalized)
}

fn normalize_optional_non_negative_decimal(
    label: &str,
    value: Option<String>,
) -> Result<Option<String>, String> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = Decimal::from_str(trimmed)
        .map_err(|error| format!("{label} must be a non-negative decimal: {error}"))?;
    if parsed < Decimal::ZERO {
        return Err(format!("{label} must be non-negative"));
    }
    Ok(Some(trimmed.to_string()))
}

fn validate_non_negative_decimal(label: &str, value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} is required"));
    }
    let parsed = Decimal::from_str(trimmed)
        .map_err(|error| format!("{label} must be a non-negative decimal: {error}"))?;
    if parsed < Decimal::ZERO {
        return Err(format!("{label} must be non-negative"));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pricing() -> ModelPricing {
        ModelPricing {
            model_id: "test-model-pricing-crud".to_string(),
            display_name: "Test Model Pricing".to_string(),
            input_cost_per_million: "1.25".to_string(),
            output_cost_per_million: "2.5".to_string(),
            cache_read_cost_per_million: "0.125".to_string(),
            cache_creation_cost_per_million: "0.75".to_string(),
            context_tiers: Vec::new(),
        }
    }

    #[test]
    fn model_pricing_upsert_list_and_delete_round_trip() {
        let db_state = SqliteDbState::in_memory_for_test().expect("sqlite");

        let saved = upsert_model_pricing(&db_state, sample_pricing()).expect("upsert");
        assert_eq!(saved.model_id, "test-model-pricing-crud");

        let list = get_model_pricing_list(&db_state).expect("list");
        assert!(list
            .iter()
            .any(|pricing| pricing.model_id == "test-model-pricing-crud"
                && pricing.input_cost_per_million == "1.25"));

        delete_model_pricing(&db_state, "test-model-pricing-crud".to_string()).expect("delete");
        let list = get_model_pricing_list(&db_state).expect("list after delete");
        assert!(!list
            .iter()
            .any(|pricing| pricing.model_id == "test-model-pricing-crud"));
    }

    #[test]
    fn model_pricing_rejects_negative_cost() {
        let db_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        let mut pricing = sample_pricing();
        pricing.input_cost_per_million = "-1".to_string();

        assert!(upsert_model_pricing(&db_state, pricing).is_err());
    }

    #[test]
    fn model_pricing_context_tiers_round_trip_sorted_and_trimmed() {
        let db_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        let mut pricing = sample_pricing();
        pricing.context_tiers = vec![
            ModelPricingContextTier {
                over_tokens: 200_000,
                input_cost_per_million: Some(" 10 ".to_string()),
                output_cost_per_million: Some("37.5".to_string()),
                cache_read_cost_per_million: Some("".to_string()),
                cache_creation_cost_per_million: None,
            },
            ModelPricingContextTier {
                over_tokens: 100_000,
                input_cost_per_million: None,
                output_cost_per_million: None,
                cache_read_cost_per_million: Some("1".to_string()),
                cache_creation_cost_per_million: None,
            },
        ];

        let saved = upsert_model_pricing(&db_state, pricing).expect("upsert with tiers");
        assert_eq!(saved.context_tiers.len(), 2);
        assert_eq!(saved.context_tiers[0].over_tokens, 100_000);
        assert_eq!(saved.context_tiers[1].over_tokens, 200_000);
        assert_eq!(saved.context_tiers[1].input_cost_per_million.as_deref(), Some("10"));
        assert_eq!(saved.context_tiers[1].cache_read_cost_per_million, None);

        let list = get_model_pricing_list(&db_state).expect("list");
        let loaded = list
            .iter()
            .find(|row| row.model_id == "test-model-pricing-crud")
            .expect("saved row");
        assert_eq!(loaded.context_tiers, saved.context_tiers);
    }

    #[test]
    fn model_pricing_context_tiers_reject_invalid_definitions() {
        let db_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        let invalid_tiers = [
            vec![ModelPricingContextTier {
                over_tokens: 0,
                input_cost_per_million: Some("1".to_string()),
                output_cost_per_million: None,
                cache_read_cost_per_million: None,
                cache_creation_cost_per_million: None,
            }],
            vec![
                ModelPricingContextTier {
                    over_tokens: 1000,
                    input_cost_per_million: Some("1".to_string()),
                    output_cost_per_million: None,
                    cache_read_cost_per_million: None,
                    cache_creation_cost_per_million: None,
                },
                ModelPricingContextTier {
                    over_tokens: 1000,
                    input_cost_per_million: Some("2".to_string()),
                    output_cost_per_million: None,
                    cache_read_cost_per_million: None,
                    cache_creation_cost_per_million: None,
                },
            ],
            vec![ModelPricingContextTier {
                over_tokens: 1000,
                input_cost_per_million: None,
                output_cost_per_million: None,
                cache_read_cost_per_million: Some("   ".to_string()),
                cache_creation_cost_per_million: None,
            }],
            vec![ModelPricingContextTier {
                over_tokens: 1000,
                input_cost_per_million: Some("-1".to_string()),
                output_cost_per_million: None,
                cache_read_cost_per_million: None,
                cache_creation_cost_per_million: None,
            }],
            vec![ModelPricingContextTier {
                over_tokens: 1000,
                input_cost_per_million: Some("abc".to_string()),
                output_cost_per_million: None,
                cache_read_cost_per_million: None,
                cache_creation_cost_per_million: None,
            }],
        ];

        for tiers in invalid_tiers {
            let mut pricing = sample_pricing();
            pricing.context_tiers = tiers;
            assert!(
                upsert_model_pricing(&db_state, pricing).is_err(),
                "invalid context tiers must be rejected"
            );
        }
    }

    #[test]
    fn get_model_pricing_list_degrades_invalid_stored_tiers_to_empty() {
        let db_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        upsert_model_pricing(&db_state, sample_pricing()).expect("upsert base row");
        db_state
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE model_pricing SET context_tiers = ?1 WHERE model_id = ?2",
                    params![r#"[{"over_tokens":0,"input_cost_per_million":"1"}]"#, "test-model-pricing-crud"],
                )
                .map(|_| ())
                .map_err(|error| error.to_string())
            })
            .expect("store invalid tiers");

        let list = get_model_pricing_list(&db_state).expect("list stays available");
        let loaded = list
            .iter()
            .find(|row| row.model_id == "test-model-pricing-crud")
            .expect("saved row");
        assert!(loaded.context_tiers.is_empty());
        assert_eq!(loaded.input_cost_per_million, "1.25");
    }
}
