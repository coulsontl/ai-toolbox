//! In-memory persona cache and gateway hot-path gate.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

use serde_json::Value;
use tokio::sync::MutexGuard;

use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::db::SqliteDbState;

use super::rewrite::rewrite_body_for_protocol;
use super::store::{get_persona_settings, list_personas};
use super::types::{PersonaMode, PersonaRecord, PersonaRewriteResult, PersonaScopeMode, PersonaSettings};

#[derive(Clone, Debug)]
struct CachedPersonaState {
    settings: PersonaSettings,
    personas: HashMap<String, PersonaRecord>,
    active_persona_id: Option<String>,
}

/// Case-insensitive glob match supporting `*` and `?`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern = pattern
        .trim()
        .chars()
        .map(|character| character.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let text = text
        .chars()
        .map(|character| character.to_ascii_lowercase())
        .collect::<Vec<_>>();
    if pattern.is_empty() {
        return text.is_empty();
    }
    let (mut pattern_index, mut text_index) = (0, 0);
    let mut star_index: Option<usize> = None;
    let mut star_text_index = 0;
    while text_index < text.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == '?' || pattern[pattern_index] == text[text_index])
        {
            pattern_index += 1;
            text_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == '*' {
            star_index = Some(pattern_index);
            star_text_index = text_index;
            pattern_index += 1;
        } else if let Some(star) = star_index {
            pattern_index = star + 1;
            star_text_index += 1;
            text_index = star_text_index;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

fn is_wildcard_glob_list(items: &[String]) -> bool {
    items.is_empty() || items.iter().any(|item| item.trim() == "*")
}

fn is_explicit_glob_list(items: &[String]) -> bool {
    !items.is_empty() && !items.iter().any(|item| item.trim() == "*")
}

/// Score one persona against the current tool/model.
///
/// Returns `None` unless every declared dimension matches; an undeclared or
/// `*` dimension passes without contributing points. `harness` contributes 2,
/// `model` contributes 4, so a model-specific persona outranks a tool-specific
/// one. Ordinary personas score 0 and therefore never displace `active`.
fn persona_match_score(persona: &PersonaRecord, target_key: &str, model: &str) -> Option<i64> {
    let harness_explicit = is_explicit_glob_list(&persona.harness);
    let model_explicit = is_explicit_glob_list(&persona.model);
    if !harness_explicit && !model_explicit {
        return None;
    }
    let harness_hit = is_wildcard_glob_list(&persona.harness)
        || persona
            .harness
            .iter()
            .any(|pattern| glob_match(pattern, target_key));
    let model_hit = is_wildcard_glob_list(&persona.model)
        || persona
            .model
            .iter()
            .any(|pattern| glob_match(pattern, model));
    if !harness_hit || !model_hit {
        return None;
    }
    Some(if harness_explicit { 2 } else { 0 } + if model_explicit { 4 } else { 0 })
}

/// Pick the highest-scoring explicit `harness`/`model` match, then fall back
/// to the active persona. Ties sort by `sort_order`, then id ascending.
fn resolve_matched_persona_id(
    personas: &HashMap<String, PersonaRecord>,
    target_key: &str,
    model: &str,
) -> Option<String> {
    let mut candidates = personas
        .values()
        .filter_map(|persona| {
            persona_match_score(persona, target_key, model).map(|score| (score, persona))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .cmp(left_score)
            .then_with(|| {
                left.sort_order
                    .unwrap_or(i64::MAX)
                    .cmp(&right.sort_order.unwrap_or(i64::MAX))
            })
            .then_with(|| left.id.cmp(&right.id))
    });
    candidates.first().map(|(_, persona)| persona.id.clone())
}

#[derive(Default)]
pub struct PersonaRuntime {
    enabled: AtomicBool,
    cached: RwLock<Option<CachedPersonaState>>,
    /// Serializes settings saves with CLI global-prompt synchronization so two
    /// rapid persona switches cannot write CLI files out of order.
    sync_lock: tokio::sync::Mutex<()>,
}

impl PersonaRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Hot-path gate: a disabled engine pays one atomic load and no locks or
    /// database I/O.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// Serialize persona settings saves and CLI prompt pushes.
    pub(super) async fn lock_sync(&self) -> MutexGuard<'_, ()> {
        self.sync_lock.lock().await
    }

    /// Reload the cache from SQLite.
    ///
    /// A transient read error must not disable the engine or discard the last
    /// known-good snapshot: the gateway keeps rewriting with the previous
    /// cache until a later refresh succeeds.
    pub fn refresh(&self, db: &SqliteDbState) -> Result<(), String> {
        let result = (|| -> Result<CachedPersonaState, String> {
            let settings = get_persona_settings(db)?;
            let personas = list_personas(db)?
                .into_iter()
                .map(|persona| (persona.id.clone(), persona))
                .collect::<HashMap<_, _>>();
            let active_persona_id = settings.active_persona_id.clone();
            Ok(CachedPersonaState {
                settings,
                personas,
                active_persona_id,
            })
        })();

        match result {
            Ok(state) => {
                self.enabled
                    .store(state.settings.enabled, Ordering::Release);
                if let Ok(mut guard) = self.cached.write() {
                    *guard = Some(state);
                }
                Ok(())
            }
            Err(error) => {
                log::warn!(
                    "Failed to refresh the persona runtime; keeping the previous cache: {error}"
                );
                Err(error)
            }
        }
    }

    pub fn apply_gateway_persona_rewrite(
        &self,
        target_key: &str,
        is_subagent: bool,
        protocol: AiProtocol,
        model: &str,
        raw_body: &[u8],
    ) -> Option<PersonaRewriteResult> {
        if !self.is_enabled() {
            return None;
        }
        let cache = self.cached.read().ok()?;
        let state = cache.as_ref()?;
        let settings = &state.settings;

        match settings.scope_mode {
            PersonaScopeMode::Include
                if !settings.scope_targets.iter().any(|key| key == target_key) =>
            {
                return None
            }
            PersonaScopeMode::Exclude
                if settings.scope_targets.iter().any(|key| key == target_key) =>
            {
                return None
            }
            _ => {}
        }
        if settings.skip_subagents && is_subagent {
            return None;
        }

        let target_override = settings.overrides.get(target_key);
        let persona_id = target_override
            .and_then(|entry| entry.persona_id.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| resolve_matched_persona_id(&state.personas, target_key, model))
            .or_else(|| state.active_persona_id.clone())?;
        let mode = target_override
            .and_then(|entry| entry.mode)
            .unwrap_or(settings.default_mode);
        if mode == PersonaMode::Off {
            return None;
        }

        let persona = state.personas.get(&persona_id)?;
        if persona.body.trim().is_empty() {
            return None;
        }

        let mut body: Value = serde_json::from_slice(raw_body).ok()?;
        if !body.is_object() {
            return None;
        }
        if !rewrite_body_for_protocol(
            protocol,
            &mut body,
            &persona.body,
            mode.as_str(),
            settings.append_position.as_str(),
        ) {
            return None;
        }
        let serialized = serde_json::to_vec(&body).ok()?;
        Some(PersonaRewriteResult {
            body: serialized,
            persona_id,
            persona_name: persona.name.clone(),
            mode: mode.as_str().to_string(),
        })
    }
}
