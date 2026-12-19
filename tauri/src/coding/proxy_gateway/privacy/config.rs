use crate::db::helpers::{db_get, db_put};
use crate::db::schema::DbTable;
use crate::db::SqliteDbState;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

pub(super) const SETTINGS_ID: &str = "privacy";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacySettings {
    pub enabled: bool,
    pub rules: PrivacyRules,
    /// Per-kind action. Keys are uppercase kind names (`EMAIL`, `PASSWORD`, ...);
    /// a missing kind means `Mask`.
    pub actions: BTreeMap<String, PrivacyAction>,
    pub words: Vec<String>,
    pub words_any_case: bool,
    pub words_whole: bool,
    /// Keep a recognizable key prefix in front of the placeholder for API keys.
    pub keep_key_shape: bool,
    /// Send one desktop notification when a request masks or warns on values.
    pub notify_masked: bool,
    /// Model the gateway should re-route to when redaction would change the
    /// request. Stored here for M4d; M4a does not act on it.
    #[serde(default)]
    pub route_to: Option<String>,
    /// Optional local model that supplements the rule pass.
    pub model: PrivacyModelSettings,
    /// Per-model minimum confidence. Keys must be known model names.
    pub model_scores: BTreeMap<String, f64>,
    /// Per-category switches for plugin privacy rule packs, keyed by their
    /// full `plugin:<package>:<category_id>` id. Missing keys use the
    /// category's declared `on` default, so existing records need no migration.
    #[serde(default)]
    pub plugin_rule_categories: BTreeMap<String, bool>,
}

impl Default for PrivacySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            rules: PrivacyRules::default(),
            actions: BTreeMap::new(),
            words: Vec::new(),
            words_any_case: false,
            words_whole: false,
            keep_key_shape: false,
            notify_masked: false,
            route_to: None,
            model: PrivacyModelSettings::default(),
            model_scores: BTreeMap::new(),
            plugin_rule_categories: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PrivacyModelSettings {
    pub enabled: bool,
    /// `None` means the built-in `astrlink-guard` model.
    pub name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyAction {
    #[default]
    Mask,
    Warn,
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacyRules {
    pub builtins: Vec<String>,
    pub custom: Vec<PrivacyCustomRule>,
    pub allowlist: Vec<String>,
}

impl Default for PrivacyRules {
    fn default() -> Self {
        Self {
            builtins: [
                "credentials",
                "private_keys",
                "passwords",
                "connection_strings",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            custom: Vec::new(),
            allowlist: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyCustomRule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// How the pattern is matched. Kept separate from `value_kind`.
    pub kind: PrivacyRuleKind,
    pub pattern: String,
    #[serde(default)]
    pub priority: i32,
    /// The sensitive-value kind this rule produces in hits and action lookups.
    #[serde(default = "default_value_kind")]
    pub value_kind: String,
}

fn default_value_kind() -> String {
    "CUSTOM".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyRuleKind {
    Literal,
    Regex,
    Prefix,
}

/// Partial updates keep an open rule editor from overwriting a newer toggle.
/// Unknown fields are rejected so a typo cannot silently update nothing; the
/// Control API relies on this instead of maintaining a second field whitelist.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrivacySettingsUpdate {
    pub enabled: Option<bool>,
    pub rules: Option<PrivacyRules>,
    pub actions: Option<BTreeMap<String, PrivacyAction>>,
    pub words: Option<Vec<String>>,
    pub words_any_case: Option<bool>,
    pub words_whole: Option<bool>,
    pub keep_key_shape: Option<bool>,
    pub notify_masked: Option<bool>,
    /// Missing keeps the saved target; `null` clears it; a string sets it.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub route_to: Option<Option<String>>,
    pub model: Option<PrivacyModelSettings>,
    pub model_scores: Option<BTreeMap<String, f64>>,
    pub plugin_rule_categories: Option<BTreeMap<String, bool>>,
}

/// Distinguish an omitted field (`None`) from an explicit `null`
/// (`Some(None)`) in a partial update.
fn deserialize_double_option<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

pub fn load_settings(db: &SqliteDbState) -> Result<PrivacySettings, String> {
    db.with_conn(
        |conn| match db_get(conn, DbTable::ProxyGatewaySettings, SETTINGS_ID)? {
            Some(value) => serde_json::from_value(value).map_err(|_| {
                "privacy_config_invalid: saved privacy settings are invalid".to_string()
            }),
            None => Ok(PrivacySettings::default()),
        },
    )
}

pub(super) fn save_settings(db: &SqliteDbState, settings: &PrivacySettings) -> Result<(), String> {
    let value = serde_json::to_value(settings).map_err(|_| "privacy_config_invalid".to_string())?;
    db.with_conn(|conn| db_put(conn, DbTable::ProxyGatewaySettings, SETTINGS_ID, &value))
}
