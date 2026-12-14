//! Prompt personas: storage, gateway body rewriting, import and CLI push.
//!
//! Personas are user-editable system prompts. They live in `plugin_entity`
//! rows (`kind = persona` / `persona_settings`), so they need no schema
//! migration and share the same JSONB lifecycle as every other plugin record.
//!
//! The gateway can rewrite an inbound request body so a persona replaces (or is
//! prepended to) the host system prompt. The rewrite is a pure function per
//! protocol (`AnthropicMessages`, `OpenAiChat`, `OpenAiResponses`,
//! `GeminiNative`) and is only attempted when [`PersonaRuntime::is_enabled`]
//! says so; a disabled persona engine pays one atomic load and nothing else.
//!
//! Module layout:
//! - `types`: DTOs, settings schema and strongly typed setting enums
//! - `store`: `plugin_entity` persistence and settings merging
//! - `runtime`: cached hot-path gate and target/override resolution
//! - `rewrite`: identity stripping and per-protocol body rewriting
//! - `import`: markdown/frontmatter, local and GitHub imports
//! - `push`: CLI prompt targets, typed preset adapters and pushes
//! - `commands`: Tauri commands, sync orchestration and gateway targets

pub(crate) mod commands;
mod import;
mod push;
mod rewrite;
mod runtime;
mod store;
mod types;

#[cfg(test)]
mod tests;

use serde_json::json;
use crate::host::Emitter;

use crate::plugins::PluginManagerState;

pub use commands::{
    list_persona_gateway_targets, plugins_persona_delete, plugins_persona_delete_batch,
    plugins_persona_detect_agent_purge, plugins_persona_get, plugins_persona_get_settings,
    plugins_persona_import, plugins_persona_list, plugins_persona_list_gateway_targets,
    plugins_persona_list_prompt_targets, plugins_persona_preview, plugins_persona_push_to_clis,
    plugins_persona_reorder, plugins_persona_save_settings, plugins_persona_upsert,
    set_active_persona, set_persona_enabled,
};
pub use import::{
    detect_agent_purge_personas, import_from_github, import_from_local_dir, import_from_markdown,
    parse_persona_markdown,
};
pub use push::{list_persona_prompt_targets, push_persona_to_clis};
pub use rewrite::{rewrite_body_for_protocol, strip_identity};
pub use runtime::PersonaRuntime;
pub use store::{
    delete_persona, delete_personas, get_persona, get_persona_settings, list_personas,
    reorder_personas, save_persona_settings, strip_frontmatter, upsert_persona,
    upsert_persona_with_options, validate_persona_id,
};
pub use types::{
    AgentPurgeDetection, ParsedPersona, PersonaAppendPosition, PersonaApplyTarget,
    PersonaGatewayTarget, PersonaImportEntry, PersonaImportError, PersonaImportInput,
    PersonaImportResult, PersonaImportSkip, PersonaMode, PersonaPreviewInput,
    PersonaPreviewResult, PersonaPromptTarget, PersonaPushCliResult, PersonaRecord,
    PersonaRewriteResult, PersonaScopeMode, PersonaSettings, PersonaTargetOverride,
    DEFAULT_PERSONA_GITHUB_REPO,
};

pub(super) fn emit_persona_changed(app: &crate::host::AppHandle) {
    let _ = app.emit("config-changed", "plugins");
    let _ = app.emit(
        "plugins-updated",
        json!({ "updatedCount": 1, "updatedIds": ["personas"] }),
    );
}

pub(super) fn refresh_persona_runtime(manager: &PluginManagerState) {
    if let Err(error) = manager.personas().refresh(manager.db()) {
        log::warn!("Failed to refresh persona runtime: {error}");
    }
}
