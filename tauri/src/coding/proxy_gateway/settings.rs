use super::listen::validate_settings;
use super::types::{
    configured_gateway_listen_port_override, ProxyGatewaySettings,
    DEFAULT_CLAUDE_SAFEGUARDS_TIMEOUT_SECS, DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS,
    MAX_CLAUDE_SAFEGUARDS_TIMEOUT_SECS, MAX_MAX_REQUEST_BODY_MB, MAX_SESSION_USAGE_SYNC_INTERVAL_SECS,
    MIN_CLAUDE_SAFEGUARDS_TIMEOUT_SECS, MIN_MAX_REQUEST_BODY_MB,
    MIN_SESSION_USAGE_SYNC_INTERVAL_SECS,
};
use crate::db::helpers::{db_get, db_put};
use crate::db::schema::DbTable;
use crate::db::SqliteDbState;
use serde_json::Value;

const SETTINGS_ID: &str = "gateway";

pub fn load_settings_from_sqlite_state(
    sqlite_state: &SqliteDbState,
) -> Result<ProxyGatewaySettings, String> {
    sqlite_state.with_conn(|conn| {
        let Some(record) = db_get(conn, DbTable::ProxyGatewaySettings, SETTINGS_ID)? else {
            let mut settings = ProxyGatewaySettings::default();
            apply_isolated_runtime_overrides(&mut settings);
            return Ok(settings);
        };
        let mut settings = settings_from_value(record)?;
        apply_isolated_runtime_overrides(&mut settings);
        Ok(settings)
    })
}

pub fn save_settings_to_sqlite_state(
    sqlite_state: &SqliteDbState,
    settings: ProxyGatewaySettings,
) -> Result<ProxyGatewaySettings, String> {
    let mut settings = normalize_settings(settings)?;
    // Keep the isolated launcher authoritative even when the UI saves another
    // port: the next read must not silently return the database value.
    apply_isolated_runtime_overrides(&mut settings);
    let data = serde_json::to_value(&settings)
        .map_err(|error| format!("Failed to serialize proxy gateway settings: {error}"))?;
    sqlite_state
        .with_conn(|conn| db_put(conn, DbTable::ProxyGatewaySettings, SETTINGS_ID, &data))?;
    Ok(settings)
}

pub fn save_settings(
    sqlite_state: &SqliteDbState,
    settings: ProxyGatewaySettings,
) -> Result<ProxyGatewaySettings, String> {
    save_settings_to_sqlite_state(sqlite_state, settings)
}

pub fn settings_from_value(value: Value) -> Result<ProxyGatewaySettings, String> {
    let settings: ProxyGatewaySettings =
        serde_json::from_value(value).unwrap_or_else(|_| ProxyGatewaySettings::default());
    normalize_loaded_settings(settings)
}

pub fn normalize_settings(
    mut settings: ProxyGatewaySettings,
) -> Result<ProxyGatewaySettings, String> {
    normalize_common_settings(&mut settings)?;
    validate_settings(&settings)?;
    Ok(settings)
}

fn normalize_loaded_settings(
    mut settings: ProxyGatewaySettings,
) -> Result<ProxyGatewaySettings, String> {
    normalize_common_settings(&mut settings)?;
    clamp_legacy_settings_defaults(&mut settings);
    validate_settings(&settings)?;
    Ok(settings)
}

fn normalize_common_settings(settings: &mut ProxyGatewaySettings) -> Result<(), String> {
    if settings.enabled_cli_keys.is_empty() {
        settings.enabled_cli_keys = ProxyGatewaySettings::default().enabled_cli_keys;
    }
    settings.retryable_status_codes = super::retryable_status::normalize_retryable_status_codes(
        &settings.retryable_status_codes,
    )?;
    settings.claude_safeguards_classifier_model = settings
        .claude_safeguards_classifier_model
        .trim()
        .to_string();
    settings.max_request_body_mb = settings
        .max_request_body_mb
        .clamp(MIN_MAX_REQUEST_BODY_MB, MAX_MAX_REQUEST_BODY_MB);
    Ok(())
}

/// Normalize legacy defaults on load: pre-interval records deserialize the
/// session scan cadence to 0, and old records may carry zero timeouts. Neither
/// was ever chosen by the user, so both converge on usable values.
fn clamp_legacy_settings_defaults(settings: &mut ProxyGatewaySettings) {
    // Records written before the interval existed deserialize to 0; the user
    // never chose that, so fall back to the default instead of failing the load.
    // Anything else outside the accepted range is clamped too: a hand-edited or
    // corrupted value must not make the whole gateway settings unreadable.
    settings.session_usage_sync_interval_secs = if settings.session_usage_sync_interval_secs == 0 {
        DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS
    } else {
        settings.session_usage_sync_interval_secs.clamp(
            MIN_SESSION_USAGE_SYNC_INTERVAL_SECS,
            MAX_SESSION_USAGE_SYNC_INTERVAL_SECS,
        )
    };
    // Records written before the Claude safeguards fields existed deserialize
    // the timeout to 0; the user never chose that, so restore the default.
    settings.claude_safeguards_timeout_secs = if settings.claude_safeguards_timeout_secs == 0 {
        DEFAULT_CLAUDE_SAFEGUARDS_TIMEOUT_SECS
    } else {
        settings.claude_safeguards_timeout_secs.clamp(
            MIN_CLAUDE_SAFEGUARDS_TIMEOUT_SECS,
            MAX_CLAUDE_SAFEGUARDS_TIMEOUT_SECS,
        )
    };
    if settings.streaming_first_byte_timeout_secs == 0 {
        settings.streaming_first_byte_timeout_secs = 1;
    }
    if settings.streaming_idle_timeout_secs == 0 {
        settings.streaming_idle_timeout_secs = 1;
    }
    if settings.non_streaming_timeout_secs == 0 {
        settings.non_streaming_timeout_secs = 1;
    }
    for app_config in settings.app_configs.values_mut() {
        if matches!(app_config.streaming_first_byte_timeout_secs, Some(0)) {
            app_config.streaming_first_byte_timeout_secs = Some(1);
        }
        if matches!(app_config.streaming_idle_timeout_secs, Some(0)) {
            app_config.streaming_idle_timeout_secs = Some(1);
        }
        if matches!(app_config.non_streaming_timeout_secs, Some(0)) {
            app_config.non_streaming_timeout_secs = Some(1);
        }
    }
}

/// Force the isolated launcher's gateway port onto a settings record.
///
/// `ProxyGatewaySettings::default()` already reads the env, but the common path
/// loads a persisted record; an isolated instance that bootstraps an existing
/// database would otherwise keep the production port and defeat isolation.
fn apply_isolated_runtime_overrides(settings: &mut ProxyGatewaySettings) {
    apply_gateway_listen_port_override(settings, configured_gateway_listen_port_override());
}

fn apply_gateway_listen_port_override(
    settings: &mut ProxyGatewaySettings,
    listen_port: Option<u16>,
) {
    if let Some(listen_port) = listen_port {
        settings.listen_port = listen_port;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::proxy_gateway::types::{AppProxyConfig, GatewayCliKey};
    use crate::db::helpers::db_put;
    use crate::db::schema::DbTable;
    use crate::db::SqliteDbState;
    use serde_json::json;

    #[test]
    fn websocket_setting_defaults_to_off_and_round_trips_without_resetting_other_settings() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::ProxyGatewaySettings,
                SETTINGS_ID,
                &json!({
                    "listen_port": 38123,
                    "metrics_enabled": false,
                    "session_usage_enabled": false,
                    "app_configs": {"codex": {"streaming_first_byte_timeout_secs": 42}}
                }),
            )
        })
        .unwrap();
        let mut settings = load_settings_from_sqlite_state(&db).unwrap();
        assert!(!settings.codex_websocket_enabled);
        for enabled in [false, true, false] {
            settings.codex_websocket_enabled = enabled;
            let saved = save_settings_to_sqlite_state(&db, settings).unwrap();
            settings = load_settings_from_sqlite_state(&db).unwrap();
            assert_eq!(settings.codex_websocket_enabled, enabled);
            assert_eq!(settings, saved);
            assert_eq!(settings.listen_port, 38123);
            assert!(!settings.metrics_enabled);
            assert!(!settings.session_usage_enabled);
            assert_eq!(
                settings
                    .effective_app_config(GatewayCliKey::Codex)
                    .streaming_first_byte_timeout_secs,
                42
            );
        }
    }

    /// The frontend keys `app_configs` by whatever `proxy_gateway_supported_cli_keys`
    /// returned, which is `GatewayCliKey::as_str()` — `workbuddy_desktop` /
    /// `codebuddy_cli`. If serde's spelling differs, `settings_from_value`
    /// fails to parse and `unwrap_or_default` silently resets every gateway
    /// setting, so the user's per-CLI timeout/retry config never persists.
    #[test]
    fn app_configs_keyed_by_the_takeover_spelling_survive_a_round_trip() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::ProxyGatewaySettings,
                SETTINGS_ID,
                &json!({
                    "listen_port": 38124,
                    "app_configs": {
                        "workbuddy_desktop": {"cost_multiplier": "1.5"},
                        "codebuddy_cli": {"cost_multiplier": "2.0"}
                    }
                }),
            )
        })
        .unwrap();

        let settings = load_settings_from_sqlite_state(&db).unwrap();
        // The reset would show up as the default port, not the persisted one.
        assert_eq!(
            settings.listen_port, 38124,
            "settings were reset to defaults"
        );
        assert_eq!(
            settings.default_cost_multiplier_for(GatewayCliKey::Workbuddy),
            "1.5"
        );
        assert_eq!(
            settings.default_cost_multiplier_for(GatewayCliKey::Codebuddy),
            "2.0"
        );

        // And the value the page reads back must be under the same key.
        let saved = serde_json::to_value(&settings).expect("serialize settings");
        let keys = saved["app_configs"]
            .as_object()
            .expect("app_configs object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        assert!(keys.contains(&"workbuddy_desktop".to_string()), "{keys:?}");
        assert!(keys.contains(&"codebuddy_cli".to_string()), "{keys:?}");
    }

    #[test]
    fn isolated_gateway_port_override_wins_over_persisted_record() {
        let mut settings = ProxyGatewaySettings::default();
        settings.listen_port = 37123;

        apply_gateway_listen_port_override(&mut settings, Some(38123));

        assert_eq!(settings.listen_port, 38123);
        apply_gateway_listen_port_override(&mut settings, None);
        assert_eq!(
            settings.listen_port, 38123,
            "an unset/invalid env value must not reset the port to the production default"
        );
    }

    #[test]
    fn legacy_settings_without_session_usage_toggle_default_to_enabled() {
        // A settings record written before `session_usage_enabled` existed must
        // load with the toggle defaulting to on, and the next save persists it.
        let loaded = settings_from_value(json!({
            "listen_host": "127.0.0.1",
            "listen_port": 37123,
            "request_log_enabled": true,
            "metrics_enabled": false,
            "enabled_cli_keys": ["claude"],
        }))
        .unwrap();
        assert!(loaded.session_usage_enabled);

        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        let saved = save_settings_to_sqlite_state(&sqlite_state, loaded).unwrap();
        assert!(saved.session_usage_enabled);
        let reloaded = load_settings_from_sqlite_state(&sqlite_state).unwrap();
        assert!(reloaded.session_usage_enabled);
    }

    #[test]
    fn status_bar_usage_defaults_to_off_and_round_trips_without_resetting_other_settings() {
        // A settings record written before `show_usage_in_status_bar` existed
        // must load with the toggle off.
        let db = SqliteDbState::in_memory_for_test().unwrap();
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::ProxyGatewaySettings,
                SETTINGS_ID,
                &json!({
                    "listen_port": 38126,
                    "metrics_enabled": false,
                    "session_usage_enabled": false,
                    "app_configs": {"codex": {"streaming_first_byte_timeout_secs": 42}}
                }),
            )
        })
        .unwrap();

        let mut settings = load_settings_from_sqlite_state(&db).unwrap();
        assert!(!settings.show_usage_in_status_bar);

        for enabled in [true, false, true] {
            settings.show_usage_in_status_bar = enabled;
            let saved = save_settings_to_sqlite_state(&db, settings).unwrap();
            settings = load_settings_from_sqlite_state(&db).unwrap();
            assert_eq!(settings.show_usage_in_status_bar, enabled);
            assert_eq!(settings, saved);
            // Unrelated settings must survive the toggle round trip.
            assert_eq!(settings.listen_port, 38126);
            assert!(!settings.metrics_enabled);
            assert!(!settings.session_usage_enabled);
            assert_eq!(
                settings
                    .effective_app_config(GatewayCliKey::Codex)
                    .streaming_first_byte_timeout_secs,
                42
            );
        }
    }

    #[test]
    fn legacy_settings_without_the_session_interval_default_to_thirty_seconds() {
        let settings = settings_from_value(json!({})).unwrap();
        assert_eq!(settings.session_usage_sync_interval_secs, 30);

        // A persisted record written before the field existed behaves the same
        // and must not reset any other setting.
        let db = SqliteDbState::in_memory_for_test().expect("sqlite");
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::ProxyGatewaySettings,
                SETTINGS_ID,
                &json!({"listen_port": 38127, "metrics_enabled": false}),
            )
        })
        .expect("seed legacy settings");
        let loaded = load_settings_from_sqlite_state(&db).expect("load legacy settings");
        assert_eq!(loaded.session_usage_sync_interval_secs, 30);
        assert_eq!(loaded.listen_port, 38127);
        assert!(!loaded.metrics_enabled);
    }

    #[test]
    fn legacy_zero_session_interval_is_clamped_to_the_default_on_load() {
        let db = SqliteDbState::in_memory_for_test().expect("sqlite");
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::ProxyGatewaySettings,
                SETTINGS_ID,
                &json!({"listen_port": 38128, "session_usage_sync_interval_secs": 0}),
            )
        })
        .expect("seed legacy settings");

        let loaded = load_settings_from_sqlite_state(&db).expect("load settings");
        assert_eq!(loaded.session_usage_sync_interval_secs, 30);
        assert_eq!(loaded.listen_port, 38128);
    }

    #[test]
    fn session_interval_round_trips_within_bounds_and_rejects_illegal_saves() {
        let db = SqliteDbState::in_memory_for_test().expect("sqlite");
        let mut settings = load_settings_from_sqlite_state(&db).expect("defaults");
        for secs in [5_u64, 30, 600, 3600] {
            settings.session_usage_sync_interval_secs = secs;
            save_settings_to_sqlite_state(&db, settings).expect("save settings");
            let loaded = load_settings_from_sqlite_state(&db).expect("reload settings");
            assert_eq!(loaded.session_usage_sync_interval_secs, secs);
            settings = loaded;
        }

        for illegal in [1_u64, 4, 3601] {
            let mut invalid = settings.clone();
            invalid.session_usage_sync_interval_secs = illegal;
            let error = normalize_settings(invalid).expect_err("illegal interval must be rejected");
            assert!(error.contains("5-3600"), "{error}");
        }
    }

    #[test]
    fn missing_settings_fields_use_defaults() {
        let settings = settings_from_value(json!({})).unwrap();
        assert_eq!(settings.listen_host, "127.0.0.1");
        assert_eq!(settings.listen_port, 37123);
        assert!(settings.metrics_enabled);
        assert!(settings.session_usage_enabled);
        assert!(!settings.show_usage_in_status_bar);
        assert!(!settings.enabled_on_startup);
        assert!(!settings.codex_websocket_enabled);
        assert!(settings.codex_compaction_native_passthrough_enabled);
        assert_eq!(settings.per_provider_retry_count, 0);
        assert_eq!(settings.max_retry_count, 8);
        assert_eq!(settings.retry_interval_secs, 1);
        assert_eq!(settings.rate_limit_retry_budget_secs, 30);
        assert_eq!(
            settings.retryable_status_codes,
            super::super::retryable_status::DEFAULT_RETRYABLE_STATUS_CODES_COMPACT
        );
        assert!(settings.thinking_rectifier_enabled);
        assert!(settings.responses_encrypted_content_rectifier_enabled);
        assert!(!settings.lossy_rejection_enabled);
    }

    #[test]
    fn legacy_settings_without_rate_limit_budget_default_to_thirty_without_resetting_others() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        sqlite_state
            .with_conn(|conn| {
                db_put(
                    conn,
                    DbTable::ProxyGatewaySettings,
                    SETTINGS_ID,
                    &json!({
                        "listen_port": 38125,
                        "metrics_enabled": false,
                        "retry_interval_secs": 2,
                    }),
                )
            })
            .expect("seed legacy settings");

        let settings = load_settings_from_sqlite_state(&sqlite_state).expect("load settings");
        assert_eq!(settings.rate_limit_retry_budget_secs, 30);
        assert_eq!(settings.listen_port, 38125);
        assert!(!settings.metrics_enabled);
        assert_eq!(settings.retry_interval_secs, 2);
    }

    #[test]
    fn rate_limit_retry_budget_round_trips_and_is_capped() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        let mut settings = load_settings_from_sqlite_state(&sqlite_state).expect("defaults");
        for budget in [0_u64, 10, 3600, 0] {
            settings.rate_limit_retry_budget_secs = budget;
            save_settings_to_sqlite_state(&sqlite_state, settings).expect("save settings");
            let loaded = load_settings_from_sqlite_state(&sqlite_state).expect("reload settings");
            assert_eq!(loaded.rate_limit_retry_budget_secs, budget);
            settings = loaded;
        }
        settings.rate_limit_retry_budget_secs = 3601;
        assert!(normalize_settings(settings).is_err());
    }

    #[test]
    fn retryable_status_codes_are_normalized_on_load() {
        let settings = settings_from_value(json!({
            "retryable_status_codes": "429, 400, 502-504",
        }))
        .unwrap();
        assert_eq!(settings.retryable_status_codes, "400,429,502-504");
    }

    #[test]
    fn invalid_retryable_status_codes_are_rejected() {
        assert!(settings_from_value(json!({
            "retryable_status_codes": "abc",
        }))
        .is_err());
    }

    #[test]
    fn enabled_on_startup_preserves_explicit_true() {
        let settings = settings_from_value(json!({
            "enabled_on_startup": true,
        }))
        .unwrap();

        assert!(settings.enabled_on_startup);
    }

    #[test]
    fn codex_compaction_native_passthrough_round_trips_explicit_false() {
        let settings = settings_from_value(json!({
            "codex_compaction_native_passthrough_enabled": false,
        }))
        .unwrap();
        assert!(!settings.codex_compaction_native_passthrough_enabled);
    }

    #[test]
    fn thinking_and_responses_rectifier_settings_are_independent() {
        let responses_only = settings_from_value(json!({
            "thinking_rectifier_enabled": false,
            "responses_encrypted_content_rectifier_enabled": true,
        }))
        .unwrap();
        assert!(!responses_only.thinking_rectifier_enabled);
        assert!(responses_only.responses_encrypted_content_rectifier_enabled);

        let thinking_only = settings_from_value(json!({
            "thinking_rectifier_enabled": true,
            "responses_encrypted_content_rectifier_enabled": false,
        }))
        .unwrap();
        assert!(thinking_only.thinking_rectifier_enabled);
        assert!(!thinking_only.responses_encrypted_content_rectifier_enabled);
    }

    #[test]
    fn empty_enabled_cli_keys_are_repaired_to_mvp_defaults() {
        let settings = settings_from_value(json!({
            "enabled_cli_keys": []
        }))
        .unwrap();

        assert_eq!(settings.enabled_cli_keys, GatewayCliKey::supported_mvp());
    }

    #[test]
    fn invalid_persisted_host_is_rejected() {
        assert!(settings_from_value(json!({
            "listen_host": "http://127.0.0.1"
        }))
        .is_err());
    }

    #[test]
    fn retry_count_cannot_exceed_global_retry_count() {
        assert!(settings_from_value(json!({
            "per_provider_retry_count": 3,
            "max_retry_count": 2,
        }))
        .is_err());
    }

    #[test]
    fn sqlite_settings_round_trip_uses_defaults_and_validation() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");

        let defaults = load_settings_from_sqlite_state(&sqlite_state).expect("load defaults");
        assert_eq!(defaults.listen_host, "127.0.0.1");
        assert_eq!(defaults.listen_port, 37123);

        let mut settings = defaults;
        settings.listen_port = 38123;
        settings.enabled_on_startup = true;
        save_settings_to_sqlite_state(&sqlite_state, settings).expect("save settings");

        let loaded = load_settings_from_sqlite_state(&sqlite_state).expect("reload settings");
        assert_eq!(loaded.listen_port, 38123);
        assert!(loaded.enabled_on_startup);
    }

    #[test]
    fn zero_timeouts_are_rejected_at_save_time() {
        // Each timeout field must be rejected when set to 0 so the runtime
        // never builds a zero Duration from persisted settings.
        let mut settings = ProxyGatewaySettings::default();
        settings.streaming_first_byte_timeout_secs = 0;
        assert!(normalize_settings(settings).is_err());

        let mut settings = ProxyGatewaySettings::default();
        settings.streaming_idle_timeout_secs = 0;
        assert!(normalize_settings(settings).is_err());

        let mut settings = ProxyGatewaySettings::default();
        settings.non_streaming_timeout_secs = 0;
        assert!(normalize_settings(settings).is_err());
    }

    #[test]
    fn zero_app_timeouts_are_rejected_at_save_time() {
        let mut settings = ProxyGatewaySettings::default();
        settings.app_configs.insert(
            GatewayCliKey::Codex,
            AppProxyConfig {
                streaming_first_byte_timeout_secs: Some(0),
                ..AppProxyConfig::default()
            },
        );
        assert!(normalize_settings(settings).is_err());

        let mut settings = ProxyGatewaySettings::default();
        settings.app_configs.insert(
            GatewayCliKey::Codex,
            AppProxyConfig {
                streaming_idle_timeout_secs: Some(0),
                ..AppProxyConfig::default()
            },
        );
        assert!(normalize_settings(settings).is_err());

        let mut settings = ProxyGatewaySettings::default();
        settings.app_configs.insert(
            GatewayCliKey::Codex,
            AppProxyConfig {
                non_streaming_timeout_secs: Some(0),
                ..AppProxyConfig::default()
            },
        );
        assert!(normalize_settings(settings).is_err());
    }

    #[test]
    fn legacy_zero_timeouts_are_clamped_on_load() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        sqlite_state
            .with_conn(|conn| {
                db_put(
                    conn,
                    DbTable::ProxyGatewaySettings,
                    SETTINGS_ID,
                    &json!({
                        "streaming_first_byte_timeout_secs": 0,
                        "streaming_idle_timeout_secs": 0,
                        "non_streaming_timeout_secs": 0,
                        "app_configs": {
                            "codex": {
                                "streaming_first_byte_timeout_secs": 0,
                                "streaming_idle_timeout_secs": 0,
                                "non_streaming_timeout_secs": 0
                            }
                        }
                    }),
                )
            })
            .expect("seed legacy settings");

        let settings = load_settings_from_sqlite_state(&sqlite_state).expect("load settings");
        assert_eq!(settings.streaming_first_byte_timeout_secs, 1);
        assert_eq!(settings.streaming_idle_timeout_secs, 1);
        assert_eq!(settings.non_streaming_timeout_secs, 1);

        let codex_config = settings.effective_app_config(GatewayCliKey::Codex);
        assert_eq!(codex_config.streaming_first_byte_timeout_secs, 1);
        assert_eq!(codex_config.streaming_idle_timeout_secs, 1);
        assert_eq!(codex_config.non_streaming_timeout_secs, 1);
    }

    #[test]
    fn positive_timeouts_are_accepted() {
        let settings = settings_from_value(json!({
            "streaming_first_byte_timeout_secs": 1,
            "streaming_idle_timeout_secs": 1,
            "non_streaming_timeout_secs": 1,
        }))
        .unwrap();
        assert_eq!(settings.streaming_first_byte_timeout_secs, 1);
        assert_eq!(settings.streaming_idle_timeout_secs, 1);
        assert_eq!(settings.non_streaming_timeout_secs, 1);
    }

    #[test]
    fn positive_app_timeouts_are_accepted_and_effective() {
        let settings = settings_from_value(json!({
            "app_configs": {
                "codex": {
                    "streaming_first_byte_timeout_secs": 2,
                    "streaming_idle_timeout_secs": 3,
                    "non_streaming_timeout_secs": 4,
                }
            }
        }))
        .unwrap();

        let codex_config = settings.effective_app_config(GatewayCliKey::Codex);
        assert_eq!(codex_config.streaming_first_byte_timeout_secs, 2);
        assert_eq!(codex_config.streaming_idle_timeout_secs, 3);
        assert_eq!(codex_config.non_streaming_timeout_secs, 4);
    }

    #[test]
    fn claude_auto_mode_and_safeguards_settings_default_to_off_empty_and_twenty() {
        let settings = ProxyGatewaySettings::default();
        assert!(!settings.claude_auto_mode_force_local_classifier);
        assert!(!settings.claude_safeguards_enabled);
        assert_eq!(settings.claude_safeguards_classifier_model, "");
        assert_eq!(settings.claude_safeguards_timeout_secs, 20);
    }

    #[test]
    fn claude_auto_mode_and_safeguards_settings_round_trip_without_resetting_others() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let mut settings = load_settings_from_sqlite_state(&db).unwrap();
        settings.listen_port = 38129;
        settings.metrics_enabled = false;
        settings.claude_auto_mode_force_local_classifier = true;
        settings.claude_safeguards_enabled = true;
        settings.claude_safeguards_classifier_model = "  12345678/claude-haiku-4-5  ".to_string();
        settings.claude_safeguards_timeout_secs = 45;

        let saved = save_settings_to_sqlite_state(&db, settings).unwrap();
        assert_eq!(
            saved.claude_safeguards_classifier_model,
            "12345678/claude-haiku-4-5"
        );
        let loaded = load_settings_from_sqlite_state(&db).unwrap();
        assert_eq!(loaded, saved);
        assert!(loaded.claude_auto_mode_force_local_classifier);
        assert!(loaded.claude_safeguards_enabled);
        assert_eq!(
            loaded.claude_safeguards_classifier_model,
            "12345678/claude-haiku-4-5"
        );
        assert_eq!(loaded.claude_safeguards_timeout_secs, 45);
        assert_eq!(loaded.listen_port, 38129);
        assert!(!loaded.metrics_enabled);
    }

    #[test]
    fn legacy_settings_missing_claude_safeguards_fields_use_defaults_and_clamp_timeout() {
        let settings = settings_from_value(json!({})).unwrap();
        assert!(!settings.claude_auto_mode_force_local_classifier);
        assert!(!settings.claude_safeguards_enabled);
        assert_eq!(settings.claude_safeguards_classifier_model, "");
        assert_eq!(settings.claude_safeguards_timeout_secs, 20);

        // A legacy record deserializing the timeout to 0 converges on 20.
        let zero = settings_from_value(json!({"claude_safeguards_timeout_secs": 0})).unwrap();
        assert_eq!(zero.claude_safeguards_timeout_secs, 20);

        // Other out-of-range legacy values clamp into 5..=120.
        let low = settings_from_value(json!({"claude_safeguards_timeout_secs": 4})).unwrap();
        assert_eq!(low.claude_safeguards_timeout_secs, 5);
        let high = settings_from_value(json!({"claude_safeguards_timeout_secs": 121})).unwrap();
        assert_eq!(high.claude_safeguards_timeout_secs, 120);
    }

    #[test]
    fn claude_safeguards_validation_rejects_bad_model_and_timeout() {
        let mut settings = ProxyGatewaySettings::default();
        assert!(normalize_settings(settings.clone()).is_ok());

        settings.claude_safeguards_classifier_model = "a".repeat(257);
        let error = normalize_settings(settings.clone()).expect_err("overlong model must fail");
        assert!(error.contains("256"), "{error}");

        settings.claude_safeguards_classifier_model = "a".repeat(256);
        assert!(normalize_settings(settings.clone()).is_ok());

        settings.claude_safeguards_classifier_model = "bad\u{0001}model".to_string();
        let error = normalize_settings(settings.clone()).expect_err("control char must fail");
        assert!(error.contains("control"), "{error}");

        // An empty classifier model stays savable even when enabled: the
        // runtime fails closed with `unsupported` instead of blocking saves.
        settings.claude_safeguards_classifier_model = String::new();
        settings.claude_safeguards_enabled = true;
        assert!(normalize_settings(settings.clone()).is_ok());

        for illegal in [0_u64, 4, 121] {
            let mut invalid = settings.clone();
            invalid.claude_safeguards_timeout_secs = illegal;
            let error = normalize_settings(invalid).expect_err("out-of-range timeout must fail");
            assert!(error.contains("5-120"), "{error}");
        }
    }

    #[test]
    fn max_request_body_mb_defaults_clamps_and_round_trips() {
        let defaulted = settings_from_value(json!({})).unwrap();
        assert_eq!(defaulted.max_request_body_mb, 200);
        assert_eq!(ProxyGatewaySettings::default().max_request_body_mb, 200);

        let too_low = settings_from_value(json!({ "max_request_body_mb": 0 })).unwrap();
        assert_eq!(too_low.max_request_body_mb, 1);
        let too_high = settings_from_value(json!({ "max_request_body_mb": 9999 })).unwrap();
        assert_eq!(too_high.max_request_body_mb, 512);

        let mut settings = ProxyGatewaySettings::default();
        settings.max_request_body_mb = 0;
        assert_eq!(normalize_settings(settings).unwrap().max_request_body_mb, 1);
        let mut settings = ProxyGatewaySettings::default();
        settings.max_request_body_mb = 9999;
        assert_eq!(normalize_settings(settings).unwrap().max_request_body_mb, 512);

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let mut settings = ProxyGatewaySettings::default();
        settings.max_request_body_mb = 50;
        save_settings_to_sqlite_state(&db, settings).unwrap();
        let loaded = load_settings_from_sqlite_state(&db).unwrap();
        assert_eq!(loaded.max_request_body_mb, 50);
    }

    #[test]
    fn request_body_limit_env_override_wins_and_is_clamped() {
        use crate::coding::proxy_gateway::types::{
            effective_max_request_body_bytes, effective_max_request_body_mb,
            max_request_body_mb_env_override, REQUEST_BODY_LIMIT_ENV_TEST_LOCK,
            MAX_REQUEST_BODY_MB_ENV,
        };
        let _env_lock = REQUEST_BODY_LIMIT_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        struct EnvGuard;
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                std::env::remove_var(MAX_REQUEST_BODY_MB_ENV);
            }
        }

        // Use values above the 200 MiB default so a concurrent test never sees
        // a smaller limit than it expects.
        let guard = EnvGuard;
        let mut settings = ProxyGatewaySettings::default();
        settings.max_request_body_mb = 250;

        std::env::set_var(MAX_REQUEST_BODY_MB_ENV, "300");
        assert_eq!(max_request_body_mb_env_override(), Some(300));
        assert_eq!(effective_max_request_body_mb(&settings), 300);
        assert_eq!(
            effective_max_request_body_bytes(&settings),
            300 * 1024 * 1024
        );

        std::env::set_var(MAX_REQUEST_BODY_MB_ENV, "9999");
        assert_eq!(max_request_body_mb_env_override(), Some(512));

        std::env::set_var(MAX_REQUEST_BODY_MB_ENV, "not-a-number");
        assert_eq!(max_request_body_mb_env_override(), None);
        assert_eq!(effective_max_request_body_mb(&settings), 250);
        assert_eq!(
            effective_max_request_body_bytes(&settings),
            250 * 1024 * 1024
        );

        std::env::remove_var(MAX_REQUEST_BODY_MB_ENV);
        assert_eq!(max_request_body_mb_env_override(), None);
        assert_eq!(effective_max_request_body_mb(&settings), 250);
        drop(guard);
    }
}
