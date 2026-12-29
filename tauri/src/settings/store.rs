use serde_json::Value;

use super::{
    adapter,
    types::{
        default_gateway_dashboard_layout, normalize_gateway_dashboard_layout, normalize_ui_zoom,
        AppSettings, GatewayDashboardLayout, GatewayUsageRangeSelection, SessionDetailFilters,
    },
};
use crate::db::helpers::{db_get, db_patch_fields, db_put};
use crate::db::schema::DbTable;
use crate::db::SqliteDbState;

pub const SETTINGS_ID: &str = "app";

pub fn load_settings_from_sqlite_state(
    sqlite_state: &SqliteDbState,
) -> Result<AppSettings, String> {
    sqlite_state.with_conn(load_settings_from_sqlite_conn)
}

pub async fn load_settings_from_sqlite_state_async(
    sqlite_state: &SqliteDbState,
) -> Result<AppSettings, String> {
    let sqlite_state = sqlite_state.clone();
    crate::host::async_runtime::spawn_blocking(move || load_settings_from_sqlite_state(&sqlite_state))
        .await
        .map_err(|error| format!("Failed to join settings load task: {error}"))?
}

pub fn save_settings_to_sqlite_state(
    sqlite_state: &SqliteDbState,
    settings: &AppSettings,
) -> Result<(), String> {
    sqlite_state.with_conn(|conn| save_settings_to_sqlite_conn(conn, settings))
}

pub fn update_last_auto_backup_time_in_sqlite_state(
    sqlite_state: &SqliteDbState,
    time: &str,
) -> Result<(), String> {
    sqlite_state.with_conn(|conn| {
        let updated = db_patch_fields(
            conn,
            DbTable::Settings,
            SETTINGS_ID,
            &[("last_auto_backup_time", Value::String(time.to_string()))],
        )?;

        if updated.is_none() {
            let mut payload = adapter::to_db_value(&AppSettings::default());
            if let Some(object) = payload.as_object_mut() {
                object.insert(
                    "last_auto_backup_time".to_string(),
                    Value::String(time.to_string()),
                );
            }
            db_put(conn, DbTable::Settings, SETTINGS_ID, &payload)?;
        }

        Ok(())
    })
}

/// Return the stored session-detail filter visibility, or `None` when no record
/// exists yet (frontend falls back to "all visible").
pub fn get_session_detail_filters_from_sqlite_state(
    sqlite_state: &SqliteDbState,
) -> Result<Option<SessionDetailFilters>, String> {
    Ok(load_settings_from_sqlite_state(sqlite_state)?.session_detail_filters)
}

/// Persist only the nested `session_detail_filters` key so rapid chip toggles
/// never clobber other settings fields (avoids a full `save_settings` race).
/// When the settings record is missing, create it with defaults then patch.
pub fn save_session_detail_filters_to_sqlite_state(
    sqlite_state: &SqliteDbState,
    filters: &SessionDetailFilters,
) -> Result<(), String> {
    let value =
        serde_json::to_value(filters).map_err(|error| format!("serialize filters: {error}"))?;
    sqlite_state.with_conn(|conn| {
        let updated = db_patch_fields(
            conn,
            DbTable::Settings,
            SETTINGS_ID,
            &[("session_detail_filters", value.clone())],
        )?;

        if updated.is_none() {
            let mut payload = adapter::to_db_value(&AppSettings::default());
            if let Some(object) = payload.as_object_mut() {
                object.insert("session_detail_filters".to_string(), value.clone());
            }
            db_put(conn, DbTable::Settings, SETTINGS_ID, &payload)?;
        }

        Ok(())
    })
}

/// Persist the gateway statistics page's time range, patching only its own key.
///
/// The statistics page writes this on every filter change and the tray reads it
/// when rebuilding the usage block. A full-settings write would race with the
/// settings panel's debounced save and could revert unrelated fields.
pub fn save_gateway_usage_range_to_sqlite_state(
    sqlite_state: &SqliteDbState,
    range: &GatewayUsageRangeSelection,
) -> Result<(), String> {
    let value = serde_json::to_value(range)
        .map_err(|error| format!("serialize gateway usage range: {error}"))?;
    super::provider_list_state::patch_or_create_settings_field(
        sqlite_state,
        "gateway_usage_range",
        value,
    )
}

pub fn load_settings_from_sqlite_conn(conn: &rusqlite::Connection) -> Result<AppSettings, String> {
    let record = db_get(conn, DbTable::Settings, SETTINGS_ID)?;
    let settings = record.map(adapter::from_db_value).unwrap_or_default();
    sync_manual_cli_overrides(&settings);
    Ok(settings)
}

pub fn save_settings_to_sqlite_conn(
    conn: &rusqlite::Connection,
    settings: &AppSettings,
) -> Result<(), String> {
    let mut json = adapter::to_db_value(settings);
    preserve_gateway_dashboard_layout(conn, &mut json)?;
    db_put(conn, DbTable::Settings, SETTINGS_ID, &json)?;
    sync_manual_cli_overrides(settings);
    Ok(())
}

/// The dashboard layout has its own dedicated commands; a full settings save
/// from an older frontend snapshot must never wipe the persisted layout.
fn preserve_gateway_dashboard_layout(
    conn: &rusqlite::Connection,
    payload: &mut Value,
) -> Result<(), String> {
    let Some(existing) = db_get(conn, DbTable::Settings, SETTINGS_ID)? else {
        return Ok(());
    };
    let Some(existing_layout) = existing.get("gateway_dashboard_layout").cloned() else {
        return Ok(());
    };
    if let Some(object) = payload.as_object_mut() {
        object.insert("gateway_dashboard_layout".to_string(), existing_layout);
    }
    Ok(())
}

/// Persist the UI zoom percentage, patching only the `ui_zoom` key and
/// returning the normalized value that was stored.
pub fn save_ui_zoom_to_sqlite_state(
    sqlite_state: &SqliteDbState,
    zoom: u32,
) -> Result<u32, String> {
    let normalized = normalize_ui_zoom(zoom);
    super::provider_list_state::patch_or_create_settings_field(
        sqlite_state,
        "ui_zoom",
        Value::from(normalized),
    )?;
    Ok(normalized)
}

/// Persist the gateway dashboard layout, patching only its own key. Validates
/// and normalizes the layout first and returns the normalized value.
pub fn save_gateway_dashboard_layout_to_sqlite_state(
    sqlite_state: &SqliteDbState,
    layout: &GatewayDashboardLayout,
) -> Result<GatewayDashboardLayout, String> {
    let normalized = normalize_gateway_dashboard_layout(layout.clone())?;
    let value = serde_json::to_value(&normalized)
        .map_err(|error| format!("serialize gateway dashboard layout: {error}"))?;
    super::provider_list_state::patch_or_create_settings_field(
        sqlite_state,
        "gateway_dashboard_layout",
        value,
    )?;
    Ok(normalized)
}

/// Replace the stored layout with the default four-block layout and return it.
pub fn reset_gateway_dashboard_layout_to_sqlite_state(
    sqlite_state: &SqliteDbState,
) -> Result<GatewayDashboardLayout, String> {
    let layout = default_gateway_dashboard_layout();
    save_gateway_dashboard_layout_to_sqlite_state(sqlite_state, &layout)
}

/// Keep the in-process manual CLI override registry in `cli_resolver` aligned
/// with persisted settings so CLI calls prefer user-specified paths.
fn sync_manual_cli_overrides(settings: &AppSettings) {
    // Under `cargo test` every settings load/save funnels through here and would
    // otherwise wipe the shared registry mid-test for `cli_resolver`'s manual-cli
    // tests (which set an override then immediately resolve it). Hold the shared
    // `test_env` lock so those writers are serialized with the reader tests there.
    // No-op overhead in production builds: this branch never compiles in.
    #[cfg(test)]
    let _guard = crate::coding::test_env::lock();

    crate::coding::cli_resolver::set_manual_cli_overrides(settings.cli_manual_paths.clone());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SqliteDbState;

    #[test]
    fn sqlite_settings_round_trip_uses_adapter_defaults() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");

        let default_settings =
            load_settings_from_sqlite_state(&sqlite_state).expect("load default settings");
        assert_eq!(default_settings.theme, "system");
        assert_eq!(default_settings.proxy_mode, "system");
        assert!(default_settings.backup_image_assets_enabled);

        let mut settings = default_settings;
        settings.language = "en-US".to_string();
        settings.theme = "dark".to_string();
        settings.backup_image_assets_enabled = false;
        save_settings_to_sqlite_state(&sqlite_state, &settings).expect("save settings");

        let loaded = load_settings_from_sqlite_state(&sqlite_state).expect("reload settings");
        assert_eq!(loaded.language, "en-US");
        assert_eq!(loaded.theme, "dark");
        assert!(!loaded.backup_image_assets_enabled);
    }

    #[test]
    fn gateway_usage_range_round_trips_and_legacy_rows_read_as_today() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");

        // A row written before the field existed: the adapter must hand back
        // the statistics page's own default instead of an empty preset.
        sqlite_state
            .with_conn(|conn| {
                db_put(
                    conn,
                    DbTable::Settings,
                    SETTINGS_ID,
                    &serde_json::json!({ "theme": "dark" }),
                )
            })
            .expect("insert legacy row");
        let legacy = load_settings_from_sqlite_state(&sqlite_state).expect("load legacy");
        assert_eq!(legacy.gateway_usage_range, GatewayUsageRangeSelection::default());
        assert_eq!(legacy.gateway_usage_range.preset, "today");

        save_gateway_usage_range_to_sqlite_state(
            &sqlite_state,
            &GatewayUsageRangeSelection {
                preset: "custom".to_string(),
                start_date: Some(1_700_000_000),
                end_date: Some(1_700_086_400),
            },
        )
        .expect("save custom range");
        let loaded = load_settings_from_sqlite_state(&sqlite_state).expect("reload");
        assert_eq!(loaded.gateway_usage_range.preset, "custom");
        assert_eq!(loaded.gateway_usage_range.start_date, Some(1_700_000_000));
        assert_eq!(loaded.gateway_usage_range.end_date, Some(1_700_086_400));
        // The single-key patch leaves the rest of the row alone.
        assert_eq!(loaded.theme, "dark");

        // Switching back to a relative preset clears the absolute bounds.
        save_gateway_usage_range_to_sqlite_state(
            &sqlite_state,
            &GatewayUsageRangeSelection::default(),
        )
        .expect("save today");
        let reset = load_settings_from_sqlite_state(&sqlite_state).expect("reload today");
        assert_eq!(reset.gateway_usage_range.preset, "today");
        assert_eq!(reset.gateway_usage_range.start_date, None);
        assert_eq!(reset.gateway_usage_range.end_date, None);
    }

    #[test]
    fn gateway_dashboard_layout_round_trips_validates_and_survives_full_save() {
        use crate::settings::types::GatewayDashboardWidgetConfig;

        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        assert_eq!(
            load_settings_from_sqlite_state(&sqlite_state)
                .expect("default layout")
                .gateway_dashboard_layout,
            default_gateway_dashboard_layout()
        );
        assert_eq!(default_gateway_dashboard_layout().widgets.len(), 4);

        let mut custom = GatewayDashboardLayout {
            version: 99,
            widgets: vec![GatewayDashboardWidgetConfig {
                id: "  custom-trend  ".to_string(),
                title: Some("  Trend  ".to_string()),
                kind: "trend_line".to_string(),
                source: Some("trends".to_string()),
                metric: Some("cost".to_string()),
                secondary_metric: Some("requests".to_string()),
                span: "half".to_string(),
                top_n: Some(100),
                height: Some(20),
                allow_metric_switch: false,
                hidden: true,
                replaces_slot: Some("trend".to_string()),
                plugin_id: None,
                widget_id: None,
            }],
        };
        let saved =
            save_gateway_dashboard_layout_to_sqlite_state(&sqlite_state, &custom).expect("save");
        assert_eq!(saved.version, 1);
        assert_eq!(saved.widgets[0].id, "custom-trend");
        assert_eq!(saved.widgets[0].title.as_deref(), Some("Trend"));
        assert_eq!(saved.widgets[0].top_n, Some(20));
        assert_eq!(saved.widgets[0].height, Some(120));
        assert_eq!(
            load_settings_from_sqlite_state(&sqlite_state)
                .expect("reload")
                .gateway_dashboard_layout,
            saved
        );

        // A stale settings-page snapshot saving the default layout must not
        // wipe the dedicated layout stored in the same record.
        let mut stale = load_settings_from_sqlite_state(&sqlite_state).expect("load");
        stale.gateway_dashboard_layout = default_gateway_dashboard_layout();
        save_settings_to_sqlite_state(&sqlite_state, &stale).expect("full save");
        assert_eq!(
            load_settings_from_sqlite_state(&sqlite_state)
                .expect("reload after full save")
                .gateway_dashboard_layout,
            saved
        );

        // Invalid layouts are rejected.
        let mut invalid_kind = custom.clone();
        invalid_kind.widgets[0].kind = "bogus".to_string();
        assert!(normalize_gateway_dashboard_layout(invalid_kind)
            .unwrap_err()
            .contains("invalid kind"));
        let mut invalid_span = custom.clone();
        invalid_span.widgets[0].span = "third".to_string();
        assert!(normalize_gateway_dashboard_layout(invalid_span)
            .unwrap_err()
            .contains("invalid span"));
        let mut duplicate = custom.clone();
        duplicate.widgets.push(duplicate.widgets[0].clone());
        assert!(normalize_gateway_dashboard_layout(duplicate)
            .unwrap_err()
            .contains("Duplicate"));
        let mut empty_id = custom.clone();
        empty_id.widgets[0].id = "  ".to_string();
        assert!(normalize_gateway_dashboard_layout(empty_id)
            .unwrap_err()
            .contains("cannot be empty"));
        let mut too_many = custom.clone();
        too_many.widgets = (0..33)
            .map(|index| GatewayDashboardWidgetConfig {
                id: format!("w-{index}"),
                kind: "overview".to_string(),
                ..GatewayDashboardWidgetConfig::default()
            })
            .collect();
        assert!(normalize_gateway_dashboard_layout(too_many)
            .unwrap_err()
            .contains("at most 32"));

        let reset = reset_gateway_dashboard_layout_to_sqlite_state(&sqlite_state).expect("reset");
        assert_eq!(reset, default_gateway_dashboard_layout());
        assert_eq!(
            load_settings_from_sqlite_state(&sqlite_state)
                .expect("reload reset")
                .gateway_dashboard_layout,
            default_gateway_dashboard_layout()
        );
        custom.widgets[0].id = "custom-trend".to_string();
        custom.widgets[0].title = Some("Trend".to_string());
        custom.widgets[0].top_n = Some(20);
        custom.widgets[0].height = Some(120);
        custom.version = 1;
        assert_eq!(
            load_settings_from_sqlite_state(&sqlite_state)
                .expect("reset reload")
                .gateway_dashboard_layout,
            reset
        );
    }

    #[test]
    fn legacy_settings_row_reads_default_gateway_dashboard_layout() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        sqlite_state
            .with_conn(|conn| {
                db_put(
                    conn,
                    DbTable::Settings,
                    SETTINGS_ID,
                    &serde_json::json!({
                        "theme": "dark",
                        "gateway_dashboard_layout": { "version": 1, "widgets": [
                            { "id": "bad", "kind": "not-a-kind", "span": "full" }
                        ] }
                    }),
                )
            })
            .expect("insert corrupt row");
        let loaded = load_settings_from_sqlite_state(&sqlite_state).expect("load corrupt");
        assert_eq!(loaded.theme, "dark");
        assert_eq!(
            loaded.gateway_dashboard_layout,
            default_gateway_dashboard_layout()
        );
    }

    #[test]
    fn keep_awake_preference_round_trips_and_old_records_default_to_disabled() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        sqlite_state
            .with_conn(|conn| {
                db_put(
                    conn,
                    DbTable::Settings,
                    SETTINGS_ID,
                    &serde_json::json!({ "theme": "dark" }),
                )?;
                Ok(())
            })
            .unwrap();

        let mut settings = load_settings_from_sqlite_state(&sqlite_state).unwrap();
        assert!(!settings.keep_computer_awake);
        for enabled in [true, false] {
            settings.keep_computer_awake = enabled;
            save_settings_to_sqlite_state(&sqlite_state, &settings).unwrap();
            settings = load_settings_from_sqlite_state(&sqlite_state).unwrap();
            assert_eq!(settings.keep_computer_awake, enabled);
            assert_eq!(settings.theme, "dark");
        }
    }

    #[test]
    fn sqlite_last_auto_backup_time_update_creates_or_patches_settings() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");

        update_last_auto_backup_time_in_sqlite_state(&sqlite_state, "2026-05-19T00:00:00Z")
            .expect("create last backup time");
        let created = load_settings_from_sqlite_state(&sqlite_state).expect("load created");
        assert_eq!(
            created.last_auto_backup_time.as_deref(),
            Some("2026-05-19T00:00:00Z")
        );

        update_last_auto_backup_time_in_sqlite_state(&sqlite_state, "2026-05-20T00:00:00Z")
            .expect("patch last backup time");
        let patched = load_settings_from_sqlite_state(&sqlite_state).expect("load patched");
        assert_eq!(
            patched.last_auto_backup_time.as_deref(),
            Some("2026-05-20T00:00:00Z")
        );
    }

    #[test]
    fn legacy_settings_row_reads_default_ui_zoom() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");
        sqlite_state
            .with_conn(|conn| {
                db_put(
                    conn,
                    DbTable::Settings,
                    SETTINGS_ID,
                    &serde_json::json!({ "theme": "dark" }),
                )
            })
            .expect("insert legacy row");

        let loaded = load_settings_from_sqlite_state(&sqlite_state).expect("load legacy");
        assert_eq!(loaded.ui_zoom, crate::settings::DEFAULT_UI_ZOOM);
        assert_eq!(loaded.theme, "dark");
    }

    #[test]
    fn save_ui_zoom_patches_only_its_key_and_creates_missing_record() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");

        // No settings record yet: the single-key patch creates the singleton row.
        let normalized = save_ui_zoom_to_sqlite_state(&sqlite_state, 125).expect("save zoom");
        assert_eq!(normalized, 125);
        let created = load_settings_from_sqlite_state(&sqlite_state).expect("load created");
        assert_eq!(created.ui_zoom, 125);
        assert_eq!(created.theme, "system");

        // Out-of-range values are normalized before persisting.
        assert_eq!(
            save_ui_zoom_to_sqlite_state(&sqlite_state, 220).expect("clamp max"),
            crate::settings::MAX_UI_ZOOM
        );
        assert_eq!(
            save_ui_zoom_to_sqlite_state(&sqlite_state, 50).expect("clamp min"),
            crate::settings::MIN_UI_ZOOM
        );
        assert_eq!(
            save_ui_zoom_to_sqlite_state(&sqlite_state, 0).expect("default"),
            crate::settings::DEFAULT_UI_ZOOM
        );

        // Other settings survive the single-key patch.
        let mut settings = load_settings_from_sqlite_state(&sqlite_state).expect("load");
        settings.theme = "dark".to_string();
        save_settings_to_sqlite_state(&sqlite_state, &settings).expect("save full");
        assert_eq!(
            save_ui_zoom_to_sqlite_state(&sqlite_state, 130).expect("patch zoom"),
            130
        );
        let loaded = load_settings_from_sqlite_state(&sqlite_state).expect("reload");
        assert_eq!(loaded.ui_zoom, 130);
        assert_eq!(loaded.theme, "dark");
    }

    #[test]
    fn sqlite_session_detail_filters_round_trip_and_create_missing_record() {
        let sqlite_state = SqliteDbState::in_memory_for_test().expect("sqlite");

        // No record yet: read returns None, write creates the settings singleton.
        assert_eq!(
            get_session_detail_filters_from_sqlite_state(&sqlite_state).expect("read empty"),
            None
        );

        let filters = SessionDetailFilters {
            role_filter: crate::settings::types::SessionRoleFilter {
                user: false,
                assistant: true,
            },
            content_filter: crate::settings::types::SessionContentFilter {
                text: true,
                thinking: false,
                tool_call: true,
                command: false,
            },
        };
        save_session_detail_filters_to_sqlite_state(&sqlite_state, &filters)
            .expect("create filters");
        assert_eq!(
            get_session_detail_filters_from_sqlite_state(&sqlite_state).expect("read saved"),
            Some(filters.clone())
        );

        // Patching must not clobber other settings fields.
        let mut patched = filters;
        patched.role_filter.user = true;
        save_session_detail_filters_to_sqlite_state(&sqlite_state, &patched)
            .expect("patch filters");
        let loaded = load_settings_from_sqlite_state(&sqlite_state).expect("load settings");
        assert_eq!(loaded.session_detail_filters, Some(patched));
        // Other settings survive the nested patch.
        assert_eq!(loaded.theme, "system");
    }
}
