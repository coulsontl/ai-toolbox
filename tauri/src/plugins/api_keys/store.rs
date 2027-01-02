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
    normalize_allowed_channel_ids, normalize_allowed_models, normalize_allowed_tool_names,
    normalize_api_key_rate_limit_config, normalize_custom_api_key, normalize_expires_at,
    normalize_max_total_cost_usd, normalize_max_total_requests, ApiKeyAccessScope,
    CreatePluginApiKeyInput, PluginApiKeyRecord, UpdatePluginApiKeyInput,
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

/// Reject a secret that already belongs to another stored key.
///
/// `exclude_id` lets updates keep their own current secret without tripping the
/// check. Must be called inside `with_conn` so the row list and the following
/// write observe the same connection lock.
fn ensure_unique_api_key_secret(
    conn: &rusqlite::Connection,
    exclude_id: Option<&str>,
    candidate: &str,
) -> Result<(), String> {
    let values = db_list(conn, table(), None)?;
    for value in values {
        let record = record_from_value(value)?;
        if exclude_id.is_some_and(|id| record.id == id) {
            continue;
        }
        if record.key.trim() == candidate {
            return Err("An API key with this secret already exists".to_string());
        }
    }
    Ok(())
}

/// Resolve the channel scope of a new key. Shared by the store and the Control
/// API's pre-approval validation so both enforce identical combinations.
pub fn resolve_create_channel_scope(
    channel_scope: Option<ApiKeyAccessScope>,
    allowed_channel_ids: Option<&[String]>,
) -> Result<(ApiKeyAccessScope, Vec<String>), String> {
    let normalized = normalize_allowed_channel_ids(allowed_channel_ids.unwrap_or_default());
    match channel_scope {
        Some(scope) => match scope {
            ApiKeyAccessScope::Selected => {
                if normalized.is_empty() {
                    return Err(
                        "allowedChannelIds must contain at least one channel when channelScope is 'selected'"
                            .to_string(),
                    );
                }
                Ok((ApiKeyAccessScope::Selected, normalized))
            }
            ApiKeyAccessScope::All | ApiKeyAccessScope::None => {
                if !normalized.is_empty() {
                    return Err(
                        "allowedChannelIds must be empty when channelScope is 'all' or 'none'"
                            .to_string(),
                    );
                }
                Ok((scope, Vec::new()))
            }
        },
        None => {
            if normalized.is_empty() {
                Ok((ApiKeyAccessScope::All, Vec::new()))
            } else {
                Ok((ApiKeyAccessScope::Selected, normalized))
            }
        }
    }
}

/// Resolve the tool scope of a new key. With no explicit tool scope, a
/// restricted-channel key defaults to `None` so legacy scoped keys never gain
/// tools silently.
pub fn resolve_create_tool_scope(
    tool_scope: Option<ApiKeyAccessScope>,
    allowed_tool_names: Option<&[String]>,
    channel_scope: ApiKeyAccessScope,
) -> Result<(ApiKeyAccessScope, Vec<String>), String> {
    let normalized = normalize_allowed_tool_names(allowed_tool_names.unwrap_or_default());
    match tool_scope {
        Some(scope) => match scope {
            ApiKeyAccessScope::Selected => {
                if normalized.is_empty() {
                    return Err(
                        "allowedToolNames must contain at least one tool when toolScope is 'selected'"
                            .to_string(),
                    );
                }
                Ok((ApiKeyAccessScope::Selected, normalized))
            }
            ApiKeyAccessScope::All | ApiKeyAccessScope::None => {
                if !normalized.is_empty() {
                    return Err(
                        "allowedToolNames must be empty when toolScope is 'all' or 'none'"
                            .to_string(),
                    );
                }
                Ok((scope, Vec::new()))
            }
        },
        None => {
            if !normalized.is_empty() {
                Ok((ApiKeyAccessScope::Selected, normalized))
            } else if channel_scope == ApiKeyAccessScope::All {
                Ok((ApiKeyAccessScope::All, Vec::new()))
            } else {
                Ok((ApiKeyAccessScope::None, Vec::new()))
            }
        }
    }
}

/// Resolve the channel scope of an update against the stored record.
pub fn resolve_update_channel_scope(
    existing_scope: ApiKeyAccessScope,
    existing_allowed_channel_ids: &[String],
    channel_scope: Option<ApiKeyAccessScope>,
    allowed_channel_ids: Option<&[String]>,
) -> Result<(ApiKeyAccessScope, Vec<String>), String> {
    if channel_scope.is_none() && allowed_channel_ids.is_none() {
        let ids = if existing_scope == ApiKeyAccessScope::Selected {
            normalize_allowed_channel_ids(existing_allowed_channel_ids)
        } else {
            Vec::new()
        };
        return Ok((existing_scope, ids));
    }
    let requested = allowed_channel_ids.map(normalize_allowed_channel_ids);
    match channel_scope {
        Some(scope) => match scope {
            ApiKeyAccessScope::Selected => {
                let ids = requested.unwrap_or_else(|| {
                    normalize_allowed_channel_ids(existing_allowed_channel_ids)
                });
                if ids.is_empty() {
                    return Err(
                        "allowedChannelIds must contain at least one channel when channelScope is 'selected'"
                            .to_string(),
                    );
                }
                Ok((ApiKeyAccessScope::Selected, ids))
            }
            ApiKeyAccessScope::All | ApiKeyAccessScope::None => {
                if requested.is_some_and(|ids| !ids.is_empty()) {
                    return Err(
                        "allowedChannelIds must be empty when channelScope is 'all' or 'none'"
                            .to_string(),
                    );
                }
                Ok((scope, Vec::new()))
            }
        },
        None => match requested {
            Some(ids) if !ids.is_empty() => Ok((ApiKeyAccessScope::Selected, ids)),
            _ => Ok((ApiKeyAccessScope::All, Vec::new())),
        },
    }
}

/// Resolve the tool scope of an update against the stored record.
///
/// The existing scope comes from `effective_tool_scope`, so a partial update
/// (for example changing only `allowedChannelIds`) writes the current tool
/// scope back explicitly instead of letting it drift with the new channels.
pub fn resolve_update_tool_scope(
    existing_scope: ApiKeyAccessScope,
    existing_allowed_tool_names: &[String],
    tool_scope: Option<ApiKeyAccessScope>,
    allowed_tool_names: Option<&[String]>,
) -> Result<(ApiKeyAccessScope, Vec<String>), String> {
    if tool_scope.is_none() && allowed_tool_names.is_none() {
        let names = if existing_scope == ApiKeyAccessScope::Selected {
            normalize_allowed_tool_names(existing_allowed_tool_names)
        } else {
            Vec::new()
        };
        return Ok((existing_scope, names));
    }
    let requested = allowed_tool_names.map(normalize_allowed_tool_names);
    match tool_scope {
        Some(scope) => match scope {
            ApiKeyAccessScope::Selected => {
                let names = requested
                    .unwrap_or_else(|| normalize_allowed_tool_names(existing_allowed_tool_names));
                if names.is_empty() {
                    return Err(
                        "allowedToolNames must contain at least one tool when toolScope is 'selected'"
                            .to_string(),
                    );
                }
                Ok((ApiKeyAccessScope::Selected, names))
            }
            ApiKeyAccessScope::All | ApiKeyAccessScope::None => {
                if requested.is_some_and(|names| !names.is_empty()) {
                    return Err(
                        "allowedToolNames must be empty when toolScope is 'all' or 'none'"
                            .to_string(),
                    );
                }
                Ok((scope, Vec::new()))
            }
        },
        None => match requested {
            Some(names) if !names.is_empty() => Ok((ApiKeyAccessScope::Selected, names)),
            _ => Ok((ApiKeyAccessScope::All, Vec::new())),
        },
    }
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
    let requested_key = input.key;
    let (channel_scope, allowed_channel_ids) = resolve_create_channel_scope(
        input.channel_scope,
        input.allowed_channel_ids.as_deref(),
    )?;
    let (tool_scope, allowed_tool_names) = resolve_create_tool_scope(
        input.tool_scope,
        input.allowed_tool_names.as_deref(),
        channel_scope,
    )?;
    let allowed_ips = normalize_and_validate_allowed_ips(
        input.allowed_ips.as_deref().unwrap_or_default(),
    )?;
    let rate_limit = normalize_api_key_rate_limit_config(input.rate_limit)?;
    let max_total_cost_usd = normalize_max_total_cost_usd(input.max_total_cost_usd.as_deref())?;
    let max_total_requests = normalize_max_total_requests(input.max_total_requests);
    let expires_at = normalize_expires_at(input.expires_at.as_deref())?;
    let allowed_models = normalize_allowed_models(input.allowed_models.as_deref().unwrap_or_default());
    let enabled = input.enabled.unwrap_or(true);
    let secret = match requested_key {
        Some(raw) => normalize_custom_api_key(&raw)?,
        None => generate_api_key_secret()?,
    };
    let now = now_rfc3339();
    let record = PluginApiKeyRecord {
        id: db_new_id(),
        name,
        remark,
        key: secret.clone(),
        enabled,
        allowed_channel_ids,
        channel_scope: Some(channel_scope),
        tool_scope: Some(tool_scope),
        allowed_tool_names,
        allowed_ips,
        rate_limit,
        max_total_cost_usd,
        max_total_requests,
        expires_at,
        allowed_models,
        created_at: now.clone(),
        updated_at: now,
    };
    let value = record_to_value(&record)?;
    db.with_conn(|conn| {
        ensure_unique_api_key_secret(conn, None, &record.key)?;
        db_put(conn, table(), &record.id, &value)
    })?;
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
        if let Some(raw) = input.key.as_deref() {
            let candidate = normalize_custom_api_key(raw)?;
            if record.key.trim() != candidate {
                ensure_unique_api_key_secret(conn, Some(&record.id), &candidate)?;
                record.key = candidate;
            }
        }
        let (channel_scope, allowed_channel_ids) = resolve_update_channel_scope(
            record.effective_channel_scope(),
            &record.allowed_channel_ids,
            input.channel_scope,
            input.allowed_channel_ids.as_deref(),
        )?;
        let (tool_scope, allowed_tool_names) = resolve_update_tool_scope(
            record.effective_tool_scope(),
            &record.allowed_tool_names,
            input.tool_scope,
            input.allowed_tool_names.as_deref(),
        )?;
        record.channel_scope = Some(channel_scope);
        record.allowed_channel_ids = allowed_channel_ids;
        record.tool_scope = Some(tool_scope);
        record.allowed_tool_names = allowed_tool_names;
        if let Some(allowed_ips) = input.allowed_ips.as_deref() {
            record.allowed_ips = normalize_and_validate_allowed_ips(allowed_ips)?;
        }
        if let Some(rate_limit) = input.rate_limit {
            record.rate_limit = normalize_api_key_rate_limit_config(Some(rate_limit))?;
        }
        if let Some(raw) = input.max_total_cost_usd.as_deref() {
            record.max_total_cost_usd = normalize_max_total_cost_usd(Some(raw))?;
        }
        if let Some(raw) = input.max_total_requests {
            record.max_total_requests = normalize_max_total_requests(Some(raw));
        }
        if let Some(raw) = input.expires_at.as_deref() {
            record.expires_at = normalize_expires_at(Some(raw))?;
        }
        if let Some(models) = input.allowed_models.as_deref() {
            record.allowed_models = normalize_allowed_models(models);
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
    let id = id.trim();
    db.with_conn(|conn| {
        let deleted = db_delete(conn, table(), id)?;
        super::usage::delete_api_key_tool_usage(conn, id)?;
        Ok(deleted)
    })
}

#[cfg(test)]
mod tests {
    use super::super::types::ApiKeyRateLimitConfig;
    use super::*;
    use crate::plugins::channel_rate_limit::RateLimitWindowMode;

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
                key: None,
                channel_scope: None,
                allowed_channel_ids: Some(channels.iter().map(|id| id.to_string()).collect()),
                tool_scope: None,
                allowed_tool_names: None,
                allowed_ips: None,
                enabled: None,
                ..CreatePluginApiKeyInput::default()
            },
        )
        .expect("create API key");
        (db, record, secret)
    }

    #[test]
    fn create_and_update_support_custom_api_keys() {
        let db = test_db();
        let (record, secret) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Custom".to_string(),
                key: Some("  my-custom-secret-key  ".to_string()),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .expect("create custom API key");
        assert_eq!(secret, "my-custom-secret-key");
        assert_eq!(record.key, "my-custom-secret-key");

        let updated = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                key: Some("another-custom-key".to_string()),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .expect("update custom API key");
        assert_eq!(updated.id, record.id);
        assert_eq!(updated.key, "another-custom-key");
        assert_eq!(
            get_api_key(&db, &record.id).unwrap().unwrap().key,
            "another-custom-key"
        );
    }

    #[test]
    fn update_without_key_preserves_the_stored_secret() {
        let (db, record, secret) = create("Keep secret", &[]);
        let updated = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                name: Some("Renamed".to_string()),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .expect("update name only");
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.key, secret);
        assert_eq!(get_api_key(&db, &record.id).unwrap().unwrap().key, secret);
    }

    #[test]
    fn invalid_custom_api_keys_are_rejected() {
        let db = test_db();
        let too_long = "a".repeat(257);
        for invalid in [
            "",
            "   ",
            "short",
            "has space",
            "line\nbreak",
            "密钥密钥密钥密钥",
            too_long.as_str(),
        ] {
            let error = create_api_key(
                &db,
                CreatePluginApiKeyInput {
                    name: "Bad key".to_string(),
                    key: Some(invalid.to_string()),
                    ..CreatePluginApiKeyInput::default()
                },
            )
            .expect_err("invalid custom key must be rejected");
            assert!(!error.is_empty());
        }
        assert!(list_api_keys(&db).unwrap().is_empty());

        let (db, record, secret) = create("Valid key", &[]);
        for invalid in ["short", "has space", "", "   "] {
            assert!(
                update_api_key(
                    &db,
                    UpdatePluginApiKeyInput {
                        id: record.id.clone(),
                        key: Some(invalid.to_string()),
                        ..UpdatePluginApiKeyInput::default()
                    },
                )
                .is_err(),
                "invalid update key {invalid:?} must be rejected"
            );
        }
        assert_eq!(get_api_key(&db, &record.id).unwrap().unwrap().key, secret);
    }

    #[test]
    fn duplicate_custom_api_keys_are_rejected() {
        let db = test_db();
        let (first, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "First".to_string(),
                key: Some("shared-custom-key".to_string()),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .expect("create first custom key");
        let error = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Second".to_string(),
                key: Some(" shared-custom-key ".to_string()),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .expect_err("duplicate secret must be rejected");
        assert_eq!(error, "An API key with this secret already exists");
        assert_eq!(list_api_keys(&db).unwrap().len(), 1);

        let (second, second_secret) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Third".to_string(),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .expect("create generated key");
        let error = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: second.id.clone(),
                key: Some("shared-custom-key".to_string()),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .expect_err("update to another key's secret must be rejected");
        assert_eq!(error, "An API key with this secret already exists");
        assert_eq!(
            get_api_key(&db, &second.id).unwrap().unwrap().key,
            second_secret
        );

        // Re-submitting a key's own secret is allowed (self is excluded).
        let same = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: first.id.clone(),
                key: Some("shared-custom-key".to_string()),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .expect("keeping the same secret must succeed");
        assert_eq!(same.key, "shared-custom-key");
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
                key: None,
                channel_scope: None,
                allowed_channel_ids: Some(vec!["channel-c".to_string()]),
                tool_scope: None,
                allowed_tool_names: None,
                allowed_ips: None,
                enabled: Some(false),
                ..UpdatePluginApiKeyInput::default()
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

    #[test]
    fn create_persists_explicit_scopes_and_derives_legacy_defaults() {
        let db = test_db();

        // Explicit channel-selected key without a tool scope gets toolScope
        // 'none' so it cannot call MCP tools by accident.
        let (channel_scoped, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Channel scoped".to_string(),
                channel_scope: Some(ApiKeyAccessScope::Selected),
                allowed_channel_ids: Some(vec![" channel-a ".to_string(), "channel-a".to_string()]),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .unwrap();
        assert_eq!(channel_scoped.channel_scope, Some(ApiKeyAccessScope::Selected));
        assert_eq!(channel_scoped.allowed_channel_ids, vec!["channel-a"]);
        assert_eq!(channel_scoped.tool_scope, Some(ApiKeyAccessScope::None));
        assert!(channel_scoped.allowed_tool_names.is_empty());

        // Explicit tool-selected key with no channel restriction keeps every
        // channel (default All) and only the selected tools.
        let (tool_scoped, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Search tools".to_string(),
                tool_scope: Some(ApiKeyAccessScope::Selected),
                allowed_tool_names: Some(vec![
                    " web_fetch ".to_string(),
                    "web_search".to_string(),
                    "web_fetch".to_string(),
                ]),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .unwrap();
        assert_eq!(tool_scoped.channel_scope, Some(ApiKeyAccessScope::All));
        assert_eq!(tool_scoped.tool_scope, Some(ApiKeyAccessScope::Selected));
        assert_eq!(
            tool_scoped.allowed_tool_names,
            vec!["web_fetch", "web_search"]
        );

        // Channel 'none' plus tool 'none' is allowed and persists both lists
        // empty.
        let (blocked, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Blocked".to_string(),
                channel_scope: Some(ApiKeyAccessScope::None),
                tool_scope: Some(ApiKeyAccessScope::None),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .unwrap();
        assert_eq!(blocked.channel_scope, Some(ApiKeyAccessScope::None));
        assert_eq!(blocked.tool_scope, Some(ApiKeyAccessScope::None));
        assert!(blocked.allowed_channel_ids.is_empty());
        assert!(blocked.allowed_tool_names.is_empty());
    }

    #[test]
    fn create_rejects_contradictory_scope_combinations() {
        let db = test_db();
        let create = |channel_scope, channel_ids, tool_scope, tool_names| {
            create_api_key(
                &db,
                CreatePluginApiKeyInput {
                    name: "Invalid".to_string(),
                    channel_scope,
                    allowed_channel_ids: channel_ids,
                    tool_scope,
                    allowed_tool_names: tool_names,
                    ..CreatePluginApiKeyInput::default()
                },
            )
        };

        assert_eq!(
            create(
                Some(ApiKeyAccessScope::All),
                Some(vec!["channel-a".to_string()]),
                None,
                None,
            )
            .unwrap_err(),
            "allowedChannelIds must be empty when channelScope is 'all' or 'none'"
        );
        assert_eq!(
            create(
                Some(ApiKeyAccessScope::None),
                Some(vec!["channel-a".to_string()]),
                None,
                None,
            )
            .unwrap_err(),
            "allowedChannelIds must be empty when channelScope is 'all' or 'none'"
        );
        assert_eq!(
            create(Some(ApiKeyAccessScope::Selected), None, None, None).unwrap_err(),
            "allowedChannelIds must contain at least one channel when channelScope is 'selected'"
        );
        assert_eq!(
            create(Some(ApiKeyAccessScope::Selected), Some(vec![" ".to_string()]), None, None)
                .unwrap_err(),
            "allowedChannelIds must contain at least one channel when channelScope is 'selected'"
        );
        assert_eq!(
            create(
                None,
                None,
                Some(ApiKeyAccessScope::All),
                Some(vec!["web_search".to_string()]),
            )
            .unwrap_err(),
            "allowedToolNames must be empty when toolScope is 'all' or 'none'"
        );
        assert_eq!(
            create(
                None,
                None,
                Some(ApiKeyAccessScope::None),
                Some(vec!["web_search".to_string()]),
            )
            .unwrap_err(),
            "allowedToolNames must be empty when toolScope is 'all' or 'none'"
        );
        assert_eq!(
            create(None, None, Some(ApiKeyAccessScope::Selected), None).unwrap_err(),
            "allowedToolNames must contain at least one tool when toolScope is 'selected'"
        );
        assert_eq!(
            create(None, None, Some(ApiKeyAccessScope::Selected), Some(vec!["  ".to_string()]))
                .unwrap_err(),
            "allowedToolNames must contain at least one tool when toolScope is 'selected'"
        );
        assert_eq!(list_api_keys(&db).unwrap().len(), 0);
    }

    #[test]
    fn update_preserves_tool_scope_when_only_channels_change() {
        let db = test_db();
        // Legacy-style key: restricted channels, no explicit scopes.
        let (legacy, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Legacy restricted".to_string(),
                allowed_channel_ids: Some(vec!["channel-a".to_string()]),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .unwrap();
        assert_eq!(legacy.effective_channel_scope(), ApiKeyAccessScope::Selected);
        assert_eq!(legacy.effective_tool_scope(), ApiKeyAccessScope::None);

        // Clearing the channel restriction must not enable all MCP tools.
        let cleared = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: legacy.id.clone(),
                allowed_channel_ids: Some(Vec::new()),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .unwrap();
        assert_eq!(cleared.channel_scope, Some(ApiKeyAccessScope::All));
        assert!(cleared.allowed_channel_ids.is_empty());
        assert_eq!(
            cleared.tool_scope,
            Some(ApiKeyAccessScope::None),
            "the effective tool scope is pinned before channels change"
        );
        assert_eq!(cleared.effective_tool_scope(), ApiKeyAccessScope::None);

        // A legacy global key keeps toolScope 'all' after an unrelated update.
        let (global, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Legacy global".to_string(),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .unwrap();
        assert_eq!(global.tool_scope, Some(ApiKeyAccessScope::All));
        let updated = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: global.id.clone(),
                remark: Some("note".to_string()),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .unwrap();
        assert_eq!(updated.tool_scope, Some(ApiKeyAccessScope::All));
        assert_eq!(updated.channel_scope, Some(ApiKeyAccessScope::All));
    }

    #[test]
    fn update_resolves_scope_changes_symmetrically() {
        let db = test_db();
        let (record, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Key".to_string(),
                channel_scope: Some(ApiKeyAccessScope::Selected),
                allowed_channel_ids: Some(vec!["channel-a".to_string()]),
                tool_scope: Some(ApiKeyAccessScope::Selected),
                allowed_tool_names: Some(vec!["web_search".to_string()]),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .unwrap();

        // Selecting without sending a new list falls back to the stored list.
        let same = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                channel_scope: Some(ApiKeyAccessScope::Selected),
                tool_scope: Some(ApiKeyAccessScope::Selected),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .unwrap();
        assert_eq!(same.allowed_channel_ids, vec!["channel-a"]);
        assert_eq!(same.allowed_tool_names, vec!["web_search"]);

        // Explicit all/none clears the list.
        let cleared = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                channel_scope: Some(ApiKeyAccessScope::None),
                tool_scope: Some(ApiKeyAccessScope::None),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .unwrap();
        assert_eq!(cleared.channel_scope, Some(ApiKeyAccessScope::None));
        assert!(cleared.allowed_channel_ids.is_empty());
        assert_eq!(cleared.tool_scope, Some(ApiKeyAccessScope::None));
        assert!(cleared.allowed_tool_names.is_empty());

        // None + non-empty list becomes Selected; None + empty list becomes All.
        let selected = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                allowed_channel_ids: Some(vec![" channel-b ".to_string()]),
                allowed_tool_names: Some(vec!["web_search".to_string(), "web_fetch".to_string()]),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .unwrap();
        assert_eq!(selected.channel_scope, Some(ApiKeyAccessScope::Selected));
        assert_eq!(selected.allowed_channel_ids, vec!["channel-b"]);
        assert_eq!(selected.tool_scope, Some(ApiKeyAccessScope::Selected));
        assert_eq!(
            selected.allowed_tool_names,
            vec!["web_search", "web_fetch"]
        );
        let all = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                allowed_channel_ids: Some(Vec::new()),
                allowed_tool_names: Some(Vec::new()),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .unwrap();
        assert_eq!(all.channel_scope, Some(ApiKeyAccessScope::All));
        assert_eq!(all.tool_scope, Some(ApiKeyAccessScope::All));

        // Contradictory update combinations fail and leave the record intact.
        let error = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                channel_scope: Some(ApiKeyAccessScope::All),
                allowed_channel_ids: Some(vec!["channel-a".to_string()]),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .unwrap_err();
        assert_eq!(
            error,
            "allowedChannelIds must be empty when channelScope is 'all' or 'none'"
        );
        let error = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                tool_scope: Some(ApiKeyAccessScope::Selected),
                ..UpdatePluginApiKeyInput::default()
            },
        )
        .unwrap_err();
        assert_eq!(
            error,
            "allowedToolNames must contain at least one tool when toolScope is 'selected'"
        );
        let stored = get_api_key(&db, &record.id).unwrap().unwrap();
        assert_eq!(stored.channel_scope, Some(ApiKeyAccessScope::All));
        assert_eq!(stored.tool_scope, Some(ApiKeyAccessScope::All));
    }

    #[test]
    fn legacy_records_without_scope_fields_still_deserialize() {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let legacy_value = serde_json::json!({
            "name": "Old key",
            "remark": "",
            "key": "sk-atb-legacy",
            "enabled": true,
            "allowedChannelIds": ["channel-a"],
            "allowedIps": []
        });
        db.with_conn(|conn| {
            crate::db::helpers::db_put(
                conn,
                crate::db::schema::DbTable::PluginEntity(
                    crate::db::schema::PluginEntityKind::ApiKey,
                ),
                "legacy-1",
                &legacy_value,
            )
        })
        .expect("store legacy row");
        let record = get_api_key(&db, "legacy-1").unwrap().unwrap();
        assert_eq!(record.channel_scope, None);
        assert_eq!(record.tool_scope, None);
        assert!(record.allowed_tool_names.is_empty());
        assert_eq!(record.rate_limit, None);
        assert_eq!(record.max_total_cost_usd, None);
        assert_eq!(record.max_total_requests, None);
        assert_eq!(record.effective_channel_scope(), ApiKeyAccessScope::Selected);
        assert_eq!(record.effective_tool_scope(), ApiKeyAccessScope::None);
    }

    #[test]
    fn create_normalizes_and_persists_rate_limit_and_quotas() {
        let db = test_db();
        let (record, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Limited".to_string(),
                rate_limit: Some(ApiKeyRateLimitConfig {
                    window_mode: RateLimitWindowMode::Sliding,
                    rpm: Some(0),
                    rph: Some(12),
                    max_concurrent: Some(0),
                    queue_size: Some(0),
                    ..Default::default()
                }),
                max_total_cost_usd: Some(" 10.00 ".to_string()),
                max_total_requests: Some(25),
                ..Default::default()
            },
        )
        .expect("create limited key");
        let rate_limit = record.rate_limit.clone().expect("rate limit persisted");
        assert_eq!(rate_limit.rph, Some(12));
        assert_eq!(rate_limit.rpm, None);
        assert_eq!(rate_limit.window_mode, RateLimitWindowMode::Sliding);
        assert_eq!(record.max_total_cost_usd.as_deref(), Some("10"));
        assert_eq!(record.max_total_requests, Some(25));

        let stored = get_api_key(&db, &record.id).unwrap().unwrap();
        assert_eq!(stored.rate_limit, record.rate_limit);
        assert_eq!(stored.max_total_cost_usd.as_deref(), Some("10"));
        assert_eq!(stored.max_total_requests, Some(25));

        // Zero/empty inputs clear the limits on create.
        let (plain, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Plain".to_string(),
                rate_limit: Some(ApiKeyRateLimitConfig::default()),
                max_total_cost_usd: Some("0".to_string()),
                max_total_requests: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(plain.rate_limit, None);
        assert_eq!(plain.max_total_cost_usd, None);
        assert_eq!(plain.max_total_requests, None);
    }

    #[test]
    fn create_rejects_invalid_rate_limit_and_cost_quota() {
        let db = test_db();
        let error = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Bad queue".to_string(),
                rate_limit: Some(ApiKeyRateLimitConfig {
                    queue_size: Some(4),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(
            error,
            "queueSize and queueTimeoutMs require maxConcurrent to be set"
        );
        let error = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Bad cost".to_string(),
                max_total_cost_usd: Some("-1".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(
            error,
            "maxTotalCostUsd must be greater than or equal to 0"
        );
        assert!(list_api_keys(&db).unwrap().is_empty());
    }

    #[test]
    fn update_preserves_or_clears_rate_limit_and_quotas() {
        let db = test_db();
        let (record, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Limited".to_string(),
                rate_limit: Some(ApiKeyRateLimitConfig {
                    rpm: Some(5),
                    ..Default::default()
                }),
                max_total_cost_usd: Some("2.50".to_string()),
                max_total_requests: Some(10),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(record.max_total_cost_usd.as_deref(), Some("2.5"));

        // Omitted fields keep the stored limits.
        let kept = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                remark: Some("note".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(kept.rate_limit, record.rate_limit);
        assert_eq!(kept.max_total_cost_usd.as_deref(), Some("2.5"));
        assert_eq!(kept.max_total_requests, Some(10));

        // A new config replaces the stored one; 0 fields normalize away.
        let updated = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                rate_limit: Some(ApiKeyRateLimitConfig {
                    rpm: Some(0),
                    rpd: Some(100),
                    ..Default::default()
                }),
                max_total_cost_usd: Some(" 3.00 ".to_string()),
                max_total_requests: Some(20),
                ..Default::default()
            },
        )
        .unwrap();
        let updated_rate = updated.rate_limit.clone().expect("rate limit");
        assert_eq!(updated_rate.rpm, None);
        assert_eq!(updated_rate.rpd, Some(100));
        assert_eq!(updated.max_total_cost_usd.as_deref(), Some("3"));
        assert_eq!(updated.max_total_requests, Some(20));

        // Empty config / blank or zero quota values clear the stored limits.
        let cleared = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                rate_limit: Some(ApiKeyRateLimitConfig::default()),
                max_total_cost_usd: Some("".to_string()),
                max_total_requests: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cleared.rate_limit, None);
        assert_eq!(cleared.max_total_cost_usd, None);
        assert_eq!(cleared.max_total_requests, None);
        let stored = get_api_key(&db, &record.id).unwrap().unwrap();
        assert_eq!(stored.rate_limit, None);
        assert_eq!(stored.max_total_cost_usd, None);
        assert_eq!(stored.max_total_requests, None);
    }

    #[test]
    fn update_rejects_invalid_limits_without_touching_the_record() {
        let db = test_db();
        let (record, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Limited".to_string(),
                rate_limit: Some(ApiKeyRateLimitConfig {
                    rpm: Some(5),
                    ..Default::default()
                }),
                max_total_cost_usd: Some("5".to_string()),
                max_total_requests: Some(5),
                ..Default::default()
            },
        )
        .unwrap();

        let error = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                rate_limit: Some(ApiKeyRateLimitConfig {
                    queue_timeout_ms: Some(100),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(
            error,
            "queueSize and queueTimeoutMs require maxConcurrent to be set"
        );

        let error = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                max_total_cost_usd: Some("-0.5".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(
            error,
            "maxTotalCostUsd must be greater than or equal to 0"
        );

        let error = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                max_total_cost_usd: Some("abc".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("maxTotalCostUsd"), "{error}");

        let stored = get_api_key(&db, &record.id).unwrap().unwrap();
        assert_eq!(stored.rate_limit, record.rate_limit);
        assert_eq!(stored.max_total_cost_usd.as_deref(), Some("5"));
        assert_eq!(stored.max_total_requests, Some(5));
    }

    #[test]
    fn expires_at_and_allowed_models_persist_normalize_and_clear() {
        let db = test_db();
        let (record, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Trial".to_string(),
                expires_at: Some(" 2026-12-31T08:00:00+08:00 ".to_string()),
                allowed_models: Some(vec![
                    " GPT-4o ".to_string(),
                    "gpt-4o".to_string(),
                    "claude-*".to_string(),
                    "  ".to_string(),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(record.expires_at.as_deref(), Some("2026-12-31T00:00:00Z"));
        assert_eq!(record.allowed_models, vec!["gpt-4o", "claude-*"]);

        // Omitting both fields keeps the stored values.
        let kept = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                remark: Some("note".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(kept.expires_at.as_deref(), Some("2026-12-31T00:00:00Z"));
        assert_eq!(kept.allowed_models, vec!["gpt-4o", "claude-*"]);

        // A replacement list replaces the old one; an empty list clears it.
        let replaced = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                allowed_models: Some(vec!["Claude-*".to_string()]),
                expires_at: Some("2027-01-01T00:00:00Z".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(replaced.allowed_models, vec!["claude-*"]);
        assert_eq!(replaced.expires_at.as_deref(), Some("2027-01-01T00:00:00Z"));

        let cleared = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                allowed_models: Some(Vec::new()),
                expires_at: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cleared.allowed_models, Vec::<String>::new());
        assert_eq!(cleared.expires_at, None);

        let stored = get_api_key(&db, &record.id).unwrap().unwrap();
        assert_eq!(stored.allowed_models, Vec::<String>::new());
        assert_eq!(stored.expires_at, None);
    }

    #[test]
    fn create_and_update_reject_invalid_expires_at_without_writing() {
        let db = test_db();
        let error = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Bad expiry".to_string(),
                expires_at: Some("tomorrow".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("RFC3339"), "{error}");
        assert!(list_api_keys(&db).unwrap().is_empty());

        let (record, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Valid".to_string(),
                expires_at: Some("2027-01-01T00:00:00Z".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        let error = update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                expires_at: Some("2027-13-40T99:00:00Z".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("RFC3339"), "{error}");
        let stored = get_api_key(&db, &record.id).unwrap().unwrap();
        assert_eq!(stored.expires_at.as_deref(), Some("2027-01-01T00:00:00Z"));
    }

    #[test]
    fn delete_cleans_tool_usage_rows_for_the_deleted_key_only() {
        let db = test_db();
        let (deleted, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Delete tools".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        let (kept, _) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Keep tools".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        super::super::usage::record_api_key_tool_call(&db, &deleted.id, "web_search", true)
            .unwrap();
        super::super::usage::record_api_key_tool_call(&db, &kept.id, "web_search", true).unwrap();

        assert!(delete_api_key(&db, &deleted.id).unwrap());
        assert!(get_api_key(&db, &deleted.id).unwrap().is_none());
        let remaining: Vec<String> = db
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare("SELECT id FROM plugin_entity WHERE kind = 'tool_usage_daily'")
                    .map_err(|error| error.to_string())?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|error| error.to_string())?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|error| error.to_string())
            })
            .unwrap();
        assert_eq!(remaining.len(), 1);
        assert!(remaining[0].starts_with(&format!("{}|", kept.id)));
        assert!(super::super::usage::api_key_usage_summary(&db, &deleted.id)
            .unwrap()
            .last_used_at
            .is_none());
    }
}
