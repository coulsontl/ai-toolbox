//! One-shot retry for optional sampling parameters rejected by Responses gateways.
//!
//! Some third-party Responses gateways reject `temperature` or `top_p` as an
//! unsupported parameter. The fix only reacts to a structured 400/422 error
//! that explicitly names the parameter as unsupported (never a value/range
//! error) and removes exactly that one field for a single same-provider retry.

use serde::Deserialize;
use serde_json::Value;
use std::borrow::Cow;

const MAX_OPTIONAL_PARAM_ERROR_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
struct OptionalParamErrorEnvelope<'a> {
    #[serde(borrow)]
    error: Option<OptionalParamErrorFields<'a>>,
}

#[derive(Deserialize)]
struct OptionalParamErrorFields<'a> {
    #[serde(borrow)]
    param: Option<Cow<'a, str>>,
    #[serde(borrow)]
    code: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "type")]
    error_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    message: Option<Cow<'a, str>>,
}

/// Returns `"temperature"` or `"top_p"` when a structured 400/422 error
/// explicitly rejects the parameter itself (never value errors such as
/// `invalid_value`/`unsupported_value`).
pub(in crate::coding::proxy_gateway::runtime) fn rejected_optional_sampling_param(
    status: u16,
    body: Option<&str>,
) -> Option<&'static str> {
    if !matches!(status, 400 | 422) {
        return None;
    }

    let body = body.filter(|text| text.len() <= MAX_OPTIONAL_PARAM_ERROR_BYTES)?;
    let error = serde_json::from_str::<OptionalParamErrorEnvelope<'_>>(body)
        .ok()?
        .error?;
    let param = match error.param.as_deref()? {
        "temperature" => "temperature",
        "top_p" => "top_p",
        _ => return None,
    };
    is_unsupported_parameter_error(&error).then_some(param)
}

fn is_unsupported_parameter_error(error: &OptionalParamErrorFields<'_>) -> bool {
    let code = error
        .code
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(
        code.as_str(),
        "invalid_value" | "invalid_parameter_value" | "invalid_enum_value" | "unsupported_value"
    ) {
        return false;
    }
    if matches!(
        code.as_str(),
        "unsupported_parameter" | "unknown_parameter" | "unrecognized_parameter"
    ) {
        return true;
    }

    let error_type = error
        .error_type
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if error_type.contains("unsupported")
        && error_type.contains("parameter")
        && !error_type.contains("value")
    {
        return true;
    }

    let message = error
        .message
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let has_value_qualifier = message
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| {
            matches!(
                word,
                "value" | "values" | "range" | "between" | "minimum" | "maximum" | "min" | "max"
            )
        })
        || message.contains("must be")
        || message.contains("only the default")
        || message.contains("only 1");
    !has_value_qualifier
        && (message.contains("unsupported parameter")
            || message.contains("unknown parameter")
            || message.contains("parameter is not supported")
            || message.contains("parameter not supported"))
}

/// Remove the single rejected top-level sampling field from a JSON request
/// body. Returns `None` when the body cannot be parsed as an object or the
/// field is not present.
pub(in crate::coding::proxy_gateway::runtime) fn strip_optional_sampling_param(
    body: &[u8],
    param: &str,
) -> Option<Vec<u8>> {
    if !matches!(param, "temperature" | "top_p") {
        return None;
    }
    let mut value = serde_json::from_slice::<Value>(body).ok()?;
    let object = value.as_object_mut()?;
    object.remove(param)?;
    serde_json::to_vec(&value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_explicit_unsupported_parameter_codes_and_messages() {
        assert_eq!(
            rejected_optional_sampling_param(
                400,
                Some(r#"{"error":{"param":"temperature","code":"unsupported_parameter","message":"Unsupported parameter: temperature"}}"#)
            ),
            Some("temperature")
        );
        assert_eq!(
            rejected_optional_sampling_param(
                422,
                Some(r#"{"error":{"param":"top_p","type":"unsupported_parameter_error","message":"Parameter not supported"}}"#)
            ),
            Some("top_p")
        );
        assert_eq!(
            rejected_optional_sampling_param(
                400,
                Some(r#"{"error":{"param":"temperature","message":"Unknown parameter: temperature"}}"#)
            ),
            Some("temperature")
        );
    }

    #[test]
    fn rejects_value_range_and_unrelated_errors() {
        for error in [
            r#"{"error":{"param":"temperature","code":"invalid_value","message":"Unsupported parameter: temperature"}}"#,
            r#"{"error":{"param":"temperature","code":"unsupported_value","message":"Unsupported parameter: temperature"}}"#,
            r#"{"error":{"param":"temperature","message":"temperature must be between 0 and 1"}}"#,
            r#"{"error":{"param":"temperature","message":"Unsupported parameter: temperature range is 0..1"}}"#,
            r#"{"error":{"param":"temperature","message":"temperature minimum is 0"}}"#,
            r#"{"error":{"param":"max_tokens","code":"unsupported_parameter","message":"Unsupported parameter"}}"#,
            r#"{"error":{"param":"temperature","code":"invalid_request_error","message":"invalid request"}}"#,
        ] {
            assert_eq!(
                rejected_optional_sampling_param(400, Some(error)),
                None,
                "{error}"
            );
        }
        assert_eq!(rejected_optional_sampling_param(500, Some("{}")), None);
        let oversized = format!(
            r#"{{"error":{{"param":"temperature","code":"unsupported_parameter","message":"Unsupported parameter {}"}}}}"#,
            "x".repeat(MAX_OPTIONAL_PARAM_ERROR_BYTES)
        );
        assert_eq!(rejected_optional_sampling_param(400, Some(&oversized)), None);
    }

    #[test]
    fn strips_only_the_rejected_top_level_field() {
        let body = br#"{"model":"m","temperature":0.2,"top_p":0.9,"input":[]}"#;
        let stripped = strip_optional_sampling_param(body, "temperature").unwrap();
        let value: Value = serde_json::from_slice(&stripped).unwrap();
        assert!(value.get("temperature").is_none());
        assert_eq!(value["top_p"], 0.9);
        assert_eq!(value["model"], "m");
        assert!(strip_optional_sampling_param(body, "max_tokens").is_none());
        assert!(strip_optional_sampling_param(body, "top_p").is_some());
        assert!(strip_optional_sampling_param(b"[]", "temperature").is_none());
    }
}
