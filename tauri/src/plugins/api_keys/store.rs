//! SQLite CRUD for the `plugin_entity` / `api_key` records.

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::coding::db_new_id;
use crate::db::helpers::{db_delete, db_get, db_list, db_put};
use crate::db::schema::{DbTable, OrderDirection, OrderField, OrderSpec, PluginEntityKind};
use crate::db::SqliteDbState;

use super::ip_filter::normalize_and_validate_allowed_ips;
use super::runtime::generate_api_key_secret;
use super::types::{
    normalize_allowed_channel_ids, CreatePluginApiKeyInput, PluginApiKeyRecord,
    UpdatePluginApiKeyInput,
};

fn table() -> DbTable {
    DbTable::PluginEntity(PluginEntityKind::ApiKey)
}

fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339()
}

fn record_to_value(record: &PluginApiKeyRecord) -> Result<Value, String> {
    let mut value = serde_json::to_value(record)
        .map_err(|error| format!("Failed to serialize plugin API key: {error}"))?;
    if let Some(object) = value.as_object_mut() {
        // The row columns own these; a stale payload copy would freeze
        // `updated_at` and could reuse an old creation time.
        object.remove("id");
        object.remove("createdAt");
        object.remove("updatedAt");
    }
    Ok(value)
}

fn record_from_value(value: Value) -> Result<PluginApiKeyRecord, String> {
    let created_at = value
        .get("created_at")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let updated_at = value
        .get("updated_at")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut record: PluginApiKeyRecord = parse_value(value, "plugin API key")?;
    record.created_at = created_at;
    record.updated_at = updated_at;
    Ok(record)
}

fn parse_value<T: DeserializeOwned>(value: Value, context: &str) -> Result<T, String> {
    serde_json::from_value(value)
        .map_err(|error| format!("Failed to decode {context} plugin record: {error}"))
}

fn normalize_key_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("API key name cannot be empty".to_string());
    }
    Ok(name.to_string())
}

pub fn list_api_keys(db: &SqliteDbState) -> Result<Vec<PluginApiKeyRecord>, String> {
    let order = OrderSpec::single(OrderField::created_at(OrderDirection::Asc));
    let values = db.with_conn(|conn| db_list(conn, table(), Some(&order)))?;
    values
        .into_iter()
        .map(record_from_value)
        .collect::<Result<Vec<_>, _>>()
}

pub fn get_api_key(db: &SqliteDbState, id: &str) -> Result<Option<PluginApiKeyRecord>, String> {
    let value = db.with_conn(|conn| db_get(conn, table(), id))?;
    value.map(record_from_value).transpose()
}

/// Load one key that must exist and be enabled.
///
/// Used by the CLI integration to reject a disabled key before writing it into
/// a direct-route provider config.
pub fn get_enabled_api_key(db: &SqliteDbState, id: &str) -> Result<PluginApiKeyRecord, String> {
    let record = get_api_key(db, id)?.ok_or_else(|| format!("API key '{id}' was not found"))?;
    if !record.enabled {
        return Err(format!("API key '{id}' is disabled"));
    }
    Ok(record)
}

/// Create a key and return its record together with the plaintext secret.
pub fn create_api_key(
    db: &SqliteDbState,
    input: CreatePluginApiKeyInput,
) -> Result<(PluginApiKeyRecord, String), String> {
    let name = normalize_key_name(&input.name)?;
    let remark = input.remark.unwrap_or_default().trim().to_string();
    let allowed_channel_ids =
        normalize_allowed_channel_ids(input.allowed_channel_ids.as_deref().unwrap_or_default());
    let allowed_ips = normalize_and_validate_allowed_ips(
        input.allowed_ips.as_deref().unwrap_or_default(),
    )?;
    let enabled = input.enabled.unwrap_or(true);
    let secret = generate_api_key_secret()?;
    let now = now_rfc3339();
    let record = PluginApiKeyRecord {
        id: db_new_id(),
        name,
        remark,
        key: secret.clone(),
        enabled,
        allowed_channel_ids,
        allowed_ips,
        created_at: now.clone(),
        updated_at: now,
    };
    let value = record_to_value(&record)?;
    db.with_conn(|conn| db_put(conn, table(), &record.id, &value))?;
    let saved = get_api_key(db, &record.id)?
        .ok_or_else(|| format!("API key '{}' disappeared after write", record.id))?;
    Ok((saved, secret))
}

pub fn update_api_key(
    db: &SqliteDbState,
    input: UpdatePluginApiKeyInput,
) -> Result<PluginApiKeyRecord, String> {
    let id = input.id.trim().to_string();
    if id.is_empty() {
        return Err("API key id cannot be empty".to_string());
    }
    let updated = db.with_conn(|conn| {
        let Some(value) = db_get(conn, table(), &id)? else {
            return Err(format!("API key '{id}' was not found"));
        };
        let mut record = record_from_value(value)?;
        if let Some(name) = input.name.as_deref() {
            record.name = normalize_key_name(name)?;
        }
        if let Some(remark) = input.remark.as_deref() {
            record.remark = remark.trim().to_string();
        }
        if let Some(channels) = input.allowed_channel_ids.as_deref() {
            record.allowed_channel_ids = normalize_allowed_channel_ids(channels);
        }
        if let Some(allowed_ips) = input.allowed_ips.as_deref() {
            record.allowed_ips = normalize_and_validate_allowed_ips(allowed_ips)?;
        }
        if let Some(enabled) = input.enabled {
            record.enabled = enabled;
        }
        record.updated_at = now_rfc3339();
        let stored = record_to_value(&record)?;
        db_put(conn, table(), &id, &stored)?;
        db_get(conn, table(), &id)?
            .map(record_from_value)
            .transpose()?
            .ok_or_else(|| format!("API key '{id}' disappeared after write"))
    })?;
    Ok(updated)
}

pub fn set_api_key_enabled(
    db: &SqliteDbState,
    id: &str,
    enabled: bool,
) -> Result<PluginApiKeyRecord, String> {
    update_api_key(
        db,
        UpdatePluginApiKeyInput {
            id: id.to_string(),
            enabled: Some(enabled),
            ..UpdatePluginApiKeyInput::default()
        },
    )
}

/// Replace a key's secret. Returns the new plaintext secret and the record.
pub fn rotate_api_key(
    db: &SqliteDbState,
    id: &str,
) -> Result<(PluginApiKeyRecord, String), String> {
    let id = id.trim().to_string();
    if id.is_empty() {
        return Err("API key id cannot be empty".to_string());
    }
    let secret = generate_api_key_secret()?;
    let updated = db.with_conn(|conn| {
        let Some(value) = db_get(conn, table(), &id)? else {
            return Err(format!("API key '{id}' was not found"));
        };
        let mut record = record_from_value(value)?;
        record.key = secret.clone();
        record.updated_at = now_rfc3339();
        let stored = record_to_value(&record)?;
        db_put(conn, table(), &id, &stored)?;
        db_get(conn, table(), &id)?
            .map(record_from_value)
            .transpose()?
            .ok_or_else(|| format!("API key '{id}' disappeared after write"))
    })?;
    Ok((updated, secret))
}

pub fn delete_api_key(db: &SqliteDbState, id: &str) -> Result<bool, String> {
    db.with_conn(|conn| db_delete(conn, table(), id.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> SqliteDbState {
        SqliteDbState::in_memory_for_test().expect("in-memory database")
    }

    fn create(name: &str, channels: &[&str]) -> (SqliteDbState, PluginApiKeyRecord, String) {
        let db = test_db();
        let (record, secret) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: name.to_string(),
                remark: Some(" note ".to_string()),
                allowed_channel_ids: Some(channels.iter().map(|id| id.to_string()).collect()),
                allowed_ips: None,
                enabled: None,
            },
        )
        .expect("create API key");
        (db, record, secret)
    }

    #[test]
    fn created_keys_are_enabled_unique_and_masked_only_in_views() {
        let (db, first, first_secret) = create("Primary", &[" channel-a ", "channel-b"]);
        let (_, second, second_secret) = create("Secondary", &[]);
        assert!(first_secret.starts_with(super::super::types::API_KEY_PREFIX));
        assert_ne!(first_secret, second_secret);
        assert_ne!(first.id, second.id);
        assert!(first.enabled);
        assert_eq!(first.name, "Primary");
        assert_eq!(first.remark, "note");
        assert_eq!(first.allowed_channel_ids, vec!["channel-a", "channel-b"]);
        assert!(!first.created_at.is_empty());
        assert_eq!(first.created_at, first.updated_at);
        assert_eq!(second.allowed_channel_ids, Vec::<String>::new());
        assert!(get_api_key(&db, &first.id).unwrap().is_some());
    }

    #[test]
    fn update_rotation_and_enable_toggle_keep_the_same_record() {
        let (db, record, old_secret) = create("Rotate me", &[]);
        let updated = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                name: Some(" Renamed ".to_string()),
                remark: Some(String::new()),
                allowed_channel_ids: Some(vec!["channel-c".to_string()]),
                allowed_ips: None,
                enabled: Some(false),
            },
        )
        .expect("update API key");
        assert_eq!(updated.id, record.id);
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.remark, "");
        assert!(!updated.enabled);
        assert_eq!(updated.allowed_channel_ids, vec!["channel-c"]);
        assert!(get_enabled_api_key(&db, &record.id).is_err());

        let enabled = set_api_key_enabled(&db, &record.id, true).expect("enable");
        assert!(enabled.enabled);
        assert!(get_enabled_api_key(&db, &record.id).is_ok());

        let (rotated, new_secret) = rotate_api_key(&db, &record.id).expect("rotate");
        assert_eq!(rotated.id, record.id);
        assert_eq!(rotated.name, "Renamed");
        assert_ne!(new_secret, old_secret);
        assert_eq!(rotated.key, new_secret);
        assert!(get_api_key(&db, &record.id).unwrap().is_some());
    }

    #[test]
    fn delete_removes_the_record_and_reports_whether_it_existed() {
        let (db, record, _) = create("Delete me", &[]);
        assert!(delete_api_key(&db, &record.id).unwrap());
        assert!(get_api_key(&db, &record.id).unwrap().is_none());
        assert!(!delete_api_key(&db, &record.id).unwrap());
    }

    #[test]
    fn allowed_ips_are_validated_normalized_and_updatable() {
        let db = test_db();
        let (record, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Remote key".to_string(),
                allowed_ips: Some(vec![
                    " 192.168.31.3/24 ".to_string(),
                    "fd00::/8".to_string(),
                    String::new(),
                ]),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .expect("create API key with allowlist");
        assert_eq!(record.allowed_ips, vec!["192.168.31.0/24", "fd00::/8"]);

        let updated = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                allowed_ips: Some(vec!["10.0.0.5".to_string()]),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .expect("update allowlist");
        assert_eq!(updated.allowed_ips, vec!["10.0.0.5"]);

        let error = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                allowed_ips: Some(vec!["192.168.31.0/33".to_string()]),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("192.168.31.0/33"), "{error}");
        assert_eq!(
            get_api_key(&db, &record.id).unwrap().unwrap().allowed_ips,
            vec!["10.0.0.5"],
            "a rejected update must not touch the stored record"
        );
    }

    #[test]
    fn empty_names_and_unknown_ids_are_rejected() {
        let db = test_db();
        assert!(create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "   ".to_string(),
                ..CreatePluginApiKeyInput::default()
            }
        )
        .is_err());
        assert!(update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: "missing".to_string(),
                name: Some("x".to_string()),
                ..UpdatePluginApiKeyInput::default()
            }
        )
        .is_err());
    }
}
