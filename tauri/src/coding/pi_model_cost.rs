//! Shared `models[].cost` normalization for Pi-family config schemas.
//!
//! Pi, OmO Native, Oh My Pi and OpenClaw validate `models[].cost` strictly:
//! when the `cost` object exists, `input` / `output` / `cacheRead` /
//! `cacheWrite` are all required. A missing rate (common in `models.dev.json`,
//! where many models omit `cache_write`) fails the whole config closed.
//!
//! Normalization only touches `provider.models` entries. Override maps such as
//! `modelOverrides` / `imageModelOverrides` / `classifierModelOverrides`
//! intentionally allow partial cost overrides and must stay untouched.

use serde_json::{json, Map, Value};

use crate::coding::preset_models::PresetModelCost;

/// Clone a JSON value only when it is a finite number, so existing
/// representations (integers vs floats) survive the rewrite.
fn finite_cost_value(value: Option<&Value>) -> Option<Value> {
    value
        .filter(|value| value.as_f64().is_some_and(|number| number.is_finite()))
        .cloned()
}

/// Normalize one `models[]` object's `cost` field in place.
///
/// - A non-object `cost` (null / scalar / array) is removed.
/// - `cache_read` / `cache_write` aliases fold into `cacheRead` /
///   `cacheWrite` (camelCase wins when both are present) and are removed.
/// - When none of the four rates is a finite number, `cost` is removed.
/// - Otherwise all four camelCase rates are written, missing ones as `0`;
///   unknown extension fields inside `cost` are preserved.
pub(crate) fn normalize_pi_model_cost_value(model: &mut Map<String, Value>) {
    let Some(cost) = model.get("cost") else {
        return;
    };
    let Some(cost_object) = cost.as_object() else {
        model.remove("cost");
        return;
    };

    let input = finite_cost_value(cost_object.get("input"));
    let output = finite_cost_value(cost_object.get("output"));
    let cache_read = finite_cost_value(cost_object.get("cacheRead"))
        .or_else(|| finite_cost_value(cost_object.get("cache_read")));
    let cache_write = finite_cost_value(cost_object.get("cacheWrite"))
        .or_else(|| finite_cost_value(cost_object.get("cache_write")));

    if input.is_none() && output.is_none() && cache_read.is_none() && cache_write.is_none() {
        model.remove("cost");
        return;
    }

    let mut normalized = cost_object.clone();
    normalized.remove("cache_read");
    normalized.remove("cache_write");
    normalized.insert("input".to_string(), input.unwrap_or_else(|| json!(0)));
    normalized.insert("output".to_string(), output.unwrap_or_else(|| json!(0)));
    normalized.insert(
        "cacheRead".to_string(),
        cache_read.unwrap_or_else(|| json!(0)),
    );
    normalized.insert(
        "cacheWrite".to_string(),
        cache_write.unwrap_or_else(|| json!(0)),
    );
    model.insert("cost".to_string(), Value::Object(normalized));
}

/// Normalize every object entry in `provider.models`; non-object entries are
/// ignored. Only `provider.models` is touched, never override maps.
pub(crate) fn normalize_pi_provider_models_cost(provider: &mut Value) {
    let Some(models) = provider.get_mut("models").and_then(Value::as_array_mut) else {
        return;
    };
    for model in models {
        if let Some(model_object) = model.as_object_mut() {
            normalize_pi_model_cost_value(model_object);
        }
    }
}

/// Build a complete `{ input, output, cacheRead, cacheWrite }` cost object
/// from preset pricing, filling missing rates with `0`. Returns `None` when
/// none of the four rates is a finite number.
pub(crate) fn pi_cost_value_from_preset(cost: &PresetModelCost) -> Option<Value> {
    let finite = |value: Option<f64>| value.filter(|value| value.is_finite());
    let input = finite(cost.input);
    let output = finite(cost.output);
    let cache_read = finite(cost.cache_read);
    let cache_write = finite(cost.cache_write);
    if input.is_none() && output.is_none() && cache_read.is_none() && cache_write.is_none() {
        return None;
    }

    let number_or_zero = |value: Option<f64>| match value {
        Some(number) => json!(number),
        None => json!(0),
    };
    let mut value = Map::new();
    value.insert("input".to_string(), number_or_zero(input));
    value.insert("output".to_string(), number_or_zero(output));
    value.insert("cacheRead".to_string(), number_or_zero(cache_read));
    value.insert("cacheWrite".to_string(), number_or_zero(cache_write));
    Some(Value::Object(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_with_cost(cost: Value) -> Map<String, Value> {
        json!({ "id": "demo", "cost": cost })
            .as_object()
            .expect("model object")
            .clone()
    }

    #[test]
    fn model_cost_fills_missing_rates_with_zero() {
        let mut model = model_with_cost(json!({ "input": 1.5 }));
        normalize_pi_model_cost_value(&mut model);
        assert_eq!(
            model["cost"],
            json!({ "input": 1.5, "output": 0, "cacheRead": 0, "cacheWrite": 0 })
        );
    }

    #[test]
    fn model_cost_keeps_complete_rates_untouched() {
        let cost = json!({
            "input": 1.5,
            "output": 6.0,
            "cacheRead": 0.15,
            "cacheWrite": 1.875,
        });
        let mut model = model_with_cost(cost.clone());
        normalize_pi_model_cost_value(&mut model);
        assert_eq!(model["cost"], cost);
    }

    #[test]
    fn model_cost_migrates_snake_case_aliases() {
        let mut model = model_with_cost(json!({
            "input": 1,
            "output": 2,
            "cache_read": 0.5,
            "cache_write": 0.25,
        }));
        normalize_pi_model_cost_value(&mut model);
        let cost = model["cost"].as_object().expect("cost object");
        assert_eq!(cost.get("cacheRead"), Some(&json!(0.5)));
        assert_eq!(cost.get("cacheWrite"), Some(&json!(0.25)));
        assert!(!cost.contains_key("cache_read"));
        assert!(!cost.contains_key("cache_write"));
    }

    #[test]
    fn model_cost_prefers_camel_case_over_snake_case() {
        let mut model = model_with_cost(json!({
            "cacheRead": 0.3,
            "cache_read": 0.5,
            "cacheWrite": 0.4,
            "cache_write": 0.6,
        }));
        normalize_pi_model_cost_value(&mut model);
        assert_eq!(
            model["cost"],
            json!({ "input": 0, "output": 0, "cacheRead": 0.3, "cacheWrite": 0.4 })
        );
    }

    #[test]
    fn model_cost_preserves_extension_fields() {
        let mut model = model_with_cost(json!({
            "input": 1,
            "output": 2,
            "imageOutput": 3,
            "tiers": [{ "context": 200000, "input": 2 }],
        }));
        normalize_pi_model_cost_value(&mut model);
        let cost = model["cost"].as_object().expect("cost object");
        assert_eq!(cost.get("imageOutput"), Some(&json!(3)));
        assert_eq!(
            cost.get("tiers"),
            Some(&json!([{ "context": 200000, "input": 2 }]))
        );
        assert_eq!(cost.get("cacheRead"), Some(&json!(0)));
        assert_eq!(cost.get("cacheWrite"), Some(&json!(0)));
    }

    #[test]
    fn model_cost_removes_non_object_and_empty_costs() {
        for cost in [
            json!(null),
            json!("free"),
            json!(0),
            json!([1, 2]),
            json!({}),
            json!({ "input": "1", "output": null }),
        ] {
            let mut model = model_with_cost(cost);
            normalize_pi_model_cost_value(&mut model);
            assert!(model.get("cost").is_none(), "cost should be removed");
        }
    }

    #[test]
    fn model_cost_ignores_models_without_cost() {
        let mut model = json!({ "id": "demo" })
            .as_object()
            .expect("model object")
            .clone();
        normalize_pi_model_cost_value(&mut model);
        assert_eq!(model, json!({ "id": "demo" }).as_object().unwrap().clone());
    }

    #[test]
    fn normalize_is_idempotent() {
        let mut model = model_with_cost(json!({
            "input": 1.5,
            "cache_write": 0.25,
            "imageOutput": 3,
        }));
        normalize_pi_model_cost_value(&mut model);
        let once = model.clone();
        normalize_pi_model_cost_value(&mut model);
        assert_eq!(model, once);
    }

    #[test]
    fn provider_normalization_skips_non_objects_and_overrides() {
        let mut provider = json!({
            "models": [
                "not-an-object",
                { "id": "a", "cost": { "input": 1 } }
            ],
            "modelOverrides": {
                "a": { "cost": { "input": 9 } }
            },
            "imageModelOverrides": {
                "img": { "cost": { "input": 8 } }
            },
            "classifierModelOverrides": {
                "cls": { "cost": { "cacheWrite": 7 } }
            }
        });
        normalize_pi_provider_models_cost(&mut provider);

        assert_eq!(provider["models"][0], json!("not-an-object"));
        assert_eq!(
            provider["models"][1]["cost"],
            json!({ "input": 1, "output": 0, "cacheRead": 0, "cacheWrite": 0 })
        );
        assert_eq!(
            provider["modelOverrides"]["a"]["cost"],
            json!({ "input": 9 })
        );
        assert_eq!(
            provider["imageModelOverrides"]["img"]["cost"],
            json!({ "input": 8 })
        );
        assert_eq!(
            provider["classifierModelOverrides"]["cls"]["cost"],
            json!({ "cacheWrite": 7 })
        );
    }

    #[test]
    fn provider_normalization_ignores_non_array_models() {
        let mut provider = json!({ "models": { "a": { "cost": { "input": 1 } } } });
        let original = provider.clone();
        normalize_pi_provider_models_cost(&mut provider);
        assert_eq!(provider, original);
    }

    #[test]
    fn preset_cost_fills_missing_rates_with_zero() {
        let cost = PresetModelCost {
            input: Some(1.5),
            output: Some(6.0),
            cache_read: Some(0.15),
            cache_write: None,
        };
        assert_eq!(
            pi_cost_value_from_preset(&cost),
            Some(json!({
                "input": 1.5,
                "output": 6.0,
                "cacheRead": 0.15,
                "cacheWrite": 0,
            }))
        );

        let only_cache_write = PresetModelCost {
            cache_write: Some(0.25),
            ..PresetModelCost::default()
        };
        assert_eq!(
            pi_cost_value_from_preset(&only_cache_write),
            Some(json!({
                "input": 0,
                "output": 0,
                "cacheRead": 0,
                "cacheWrite": 0.25,
            }))
        );
    }

    #[test]
    fn preset_cost_returns_none_when_all_rates_are_missing_or_non_finite() {
        assert_eq!(
            pi_cost_value_from_preset(&PresetModelCost::default()),
            None
        );
        let non_finite = PresetModelCost {
            input: Some(f64::NAN),
            output: Some(f64::INFINITY),
            cache_read: None,
            cache_write: None,
        };
        assert_eq!(pi_cost_value_from_preset(&non_finite), None);
    }
}
