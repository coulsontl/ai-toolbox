//! User-facing notification when a request masked or warned on sensitive values.
//!
//! The body only carries counts and kinds: never the original value, the
//! preview, or a rule id. Notifications are best-effort; a failure is logged and
//! never changes the request result.

use crate::coding::proxy_gateway::privacy::PrivacyDetail;

const NOTIFICATION_TITLE: &str = "AI Toolbox · Data masking";

/// Build the notification body, or `None` when no value was masked or warned.
///
/// Example: `Masked 3 values (EMAIL 2, API_KEY 1); 1 sent as written`.
/// Kinds keep first-hit order and are aggregated from `detail.hits`, which is
/// capped while the top-level counts are not; the counts in the text are the
/// authoritative totals.
pub(super) fn notification_body(detail: &PrivacyDetail) -> Option<String> {
    if detail.matched_values + detail.warned_values == 0 {
        return None;
    }
    let mut parts = Vec::new();
    if detail.matched_values > 0 {
        let mut text = format!(
            "Masked {} {}",
            detail.matched_values,
            if detail.matched_values == 1 {
                "value"
            } else {
                "values"
            }
        );
        let mut kinds: Vec<(String, usize)> = Vec::new();
        for hit in &detail.hits {
            if hit.action != "mask" {
                continue;
            }
            match kinds.iter_mut().find(|(kind, _)| *kind == hit.kind) {
                Some((_, count)) => *count += 1,
                None => kinds.push((hit.kind.clone(), 1)),
            }
        }
        if !kinds.is_empty() {
            let summary = kinds
                .iter()
                .map(|(kind, count)| format!("{kind} {count}"))
                .collect::<Vec<_>>()
                .join(", ");
            text.push_str(&format!(" ({summary})"));
        }
        parts.push(text);
    }
    if detail.warned_values > 0 {
        parts.push(format!("{} sent as written", detail.warned_values));
    }
    Some(parts.join("; "))
}

/// Show one desktop notification for a finished privacy request. Failures are
/// logged only: a missing notification system must not affect the response.
pub(super) fn notify_privacy_masked(app: &tauri::AppHandle, detail: &PrivacyDetail) {
    let Some(body) = notification_body(detail) else {
        return;
    };
    use tauri_plugin_notification::NotificationExt;
    if let Err(error) = app
        .notification()
        .builder()
        .title(NOTIFICATION_TITLE)
        .body(body)
        .show()
    {
        log::warn!("Failed to show the privacy masking notification: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::notification_body;
    use crate::coding::proxy_gateway::privacy::{PrivacyDetail, PrivacyHit};

    fn hit(kind: &str, action: &str) -> PrivacyHit {
        PrivacyHit {
            placeholder: "__AITB_PRIV_0011223344556677__".to_string(),
            kind: kind.to_string(),
            rule_id: "credentials".to_string(),
            by: "rule".to_string(),
            action: action.to_string(),
            preview: "user…om".to_string(),
            original_len: 16,
        }
    }

    #[test]
    fn no_masked_or_warned_values_produces_no_notification() {
        let detail = PrivacyDetail::default();
        assert_eq!(notification_body(&detail), None);

        let detail = PrivacyDetail {
            restored_values: 4,
            failed: true,
            ..Default::default()
        };
        assert_eq!(notification_body(&detail), None);
    }

    #[test]
    fn masked_and_warned_values_share_one_body() {
        let detail = PrivacyDetail {
            matched_values: 3,
            warned_values: 1,
            hits: vec![
                hit("EMAIL", "mask"),
                hit("API_KEY", "mask"),
                hit("EMAIL", "mask"),
                hit("PASSWORD", "warn"),
            ],
            ..Default::default()
        };
        assert_eq!(
            notification_body(&detail).as_deref(),
            Some("Masked 3 values (EMAIL 2, API_KEY 1); 1 sent as written")
        );
    }

    #[test]
    fn singular_masked_value_uses_singular_noun() {
        let detail = PrivacyDetail {
            matched_values: 1,
            hits: vec![hit("TOKEN", "mask")],
            ..Default::default()
        };
        assert_eq!(
            notification_body(&detail).as_deref(),
            Some("Masked 1 value (TOKEN 1)")
        );
    }

    #[test]
    fn compiled_policy_carries_the_notification_preference() {
        use crate::coding::proxy_gateway::privacy::{CompiledPolicy, PrivacySettings};

        let enabled = PrivacySettings {
            enabled: true,
            notify_masked: true,
            ..PrivacySettings::default()
        };
        assert!(CompiledPolicy::compile(&enabled).unwrap().notify_masked());
        let disabled = PrivacySettings {
            enabled: true,
            ..PrivacySettings::default()
        };
        assert!(!CompiledPolicy::compile(&disabled).unwrap().notify_masked());
    }

    #[test]
    fn body_never_contains_preview_rule_id_or_original_text() {
        let detail = PrivacyDetail {
            matched_values: 1,
            hits: vec![hit("EMAIL", "mask")],
            ..Default::default()
        };
        let body = notification_body(&detail).expect("body");
        assert!(!body.contains("user…om"));
        assert!(!body.contains("credentials"));
        assert!(!body.contains("__AITB_PRIV_"));
    }
}
