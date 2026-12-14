//! CLI prompt targets, typed native preset adapters, and persona pushes.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::json;
use crate::host::{Emitter, Manager};

use crate::coding::local_bridge::LOCAL_CONFIG_ID;
use crate::db::SqliteDbState;
use crate::plugins::{agent_prompt, agent_rt, PluginManagerState};

use super::store::{get_persona, list_persona_records};
use super::types::{PersonaPromptTarget, PersonaPushCliResult};

pub(super) struct BuiltinPromptTarget {
    pub(super) key: &'static str,
    pub(super) display_name: &'static str,
    pub(super) target_file: &'static str,
    pub(super) layer: &'static str,
    pub(super) max_chars: Option<usize>,
    pub(super) note: &'static str,
}

pub(super) const GROK_PROMPT_MAX_CHARS: usize = 9600;
pub(super) const ORIGINAL_LOCAL_BACKUP_NAME: &str = "Original Local Backup";
pub(super) const PERSONA_PRESET_PREFIX: &str = "Persona: ";

pub(super) const BUILTIN_PROMPT_TARGETS: &[BuiltinPromptTarget] = &[
    BuiltinPromptTarget {
        key: "claudecode",
        display_name: "Claude Code",
        target_file: "~/.claude/CLAUDE.md",
        layer: "user_context",
        max_chars: None,
        note: "CLAUDE.md is consumed as user context, not the system prompt.",
    },
    BuiltinPromptTarget {
        key: "claudedesktop",
        display_name: "Claude Desktop",
        target_file: "AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to AGENTS.md in the Claude Desktop config directory.",
    },
    BuiltinPromptTarget {
        key: "codex",
        display_name: "Codex",
        target_file: "~/.codex/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to the Codex AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "grok",
        display_name: "Grok CLI",
        target_file: "~/.grok/AGENTS.md",
        layer: "rules",
        max_chars: Some(GROK_PROMPT_MAX_CHARS),
        note: "Appended to the Grok system prompt; content above 9600 characters is truncated.",
    },
    BuiltinPromptTarget {
        key: "kimi",
        display_name: "Kimi",
        target_file: "~/.kimi/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to the Kimi AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "geminicli",
        display_name: "Gemini CLI",
        target_file: "GEMINI.md",
        layer: "rules",
        max_chars: None,
        note: "Written to the GEMINI.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "opencode",
        display_name: "OpenCode",
        target_file: "AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to AGENTS.md in the OpenCode config directory.",
    },
    BuiltinPromptTarget {
        key: "pi",
        display_name: "Pi",
        target_file: "~/.pi/agent/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to Pi's global AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "oh_my_pi",
        display_name: "Oh My Pi",
        target_file: "~/.omp/agent/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to Oh My Pi's global AGENTS.md rules file.",
    },
    BuiltinPromptTarget {
        key: "omo_native",
        display_name: "OmO Native",
        target_file: "~/.omo/agent/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to OmO's agent AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "hermes",
        display_name: "Hermes",
        target_file: "~/.hermes/SOUL.md",
        layer: "system",
        max_chars: None,
        note: "SOUL.md is Hermes' identity slot and is read when a session is created.",
    },
    BuiltinPromptTarget {
        key: "dsh",
        display_name: "DeepSeek Harness",
        target_file: "~/.dsh/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to the DeepSeek Harness AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "zcode",
        display_name: "ZCode",
        target_file: "~/.zcode/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to ZCode's global AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "codebuddy",
        display_name: "CodeBuddy",
        target_file: "CODEBUDDY.md",
        layer: "rules",
        max_chars: None,
        note: "Written to the CODEBUDDY.md instruction file.",
    },
];

fn display_prompt_path(path: &Path) -> String {
    if let Some(home) = dirs::home_dir() {
        if let Ok(relative) = path.strip_prefix(&home) {
            return format!("~/{}", relative.to_string_lossy().replace('\\', "/"));
        }
    }
    path.to_string_lossy().to_string()
}

/// Resolve the CLI's real prompt file when a sync resolver exists locally.
/// Resolution failures fall back to the documented default path.
fn resolved_prompt_target_file(db: &SqliteDbState, key: &str) -> Option<String> {
    use crate::coding::runtime_location as location;

    let resolved: Result<PathBuf, String> = match key {
        "claudecode" => location::get_claude_prompt_path_sync(db),
        "codex" => location::get_codex_prompt_path_sync(db),
        "grok" => location::get_grok_prompt_path_sync(db),
        "kimi" => location::get_kimi_prompt_path_sync(db),
        "geminicli" => location::get_gemini_cli_prompt_path_sync(db),
        "opencode" => location::get_opencode_prompt_path_sync(db),
        "zcode" => location::get_zcode_prompt_path_sync(db),
        "claudedesktop" => {
            let info = crate::coding::claude_desktop::config_writer::get_claude_desktop_path_info();
            info.normal_config_path
                .map(|directory| PathBuf::from(directory).join("AGENTS.md"))
                .ok_or_else(|| "Claude Desktop config directory is unavailable".to_string())
        }
        "codebuddy" => Ok(PathBuf::from(
            crate::coding::codebuddy::commands::get_codebuddy_config_dir_without_db(),
        )
        .join(crate::coding::codebuddy::constants::CODEBUDDY_PROMPT_FILE)),
        _ => return None,
    };
    resolved.ok().map(|path| display_prompt_path(&path))
}

pub fn list_persona_prompt_targets(
    app: &crate::host::AppHandle,
) -> Result<Vec<PersonaPromptTarget>, String> {
    let manager = app.state::<PluginManagerState>();
    let mut targets = BUILTIN_PROMPT_TARGETS
        .iter()
        .map(|target| PersonaPromptTarget {
            key: target.key.to_string(),
            display_name: target.display_name.to_string(),
            kind: "builtin".to_string(),
            target_file: resolved_prompt_target_file(manager.db(), target.key)
                .unwrap_or_else(|| target.target_file.to_string()),
            layer: target.layer.to_string(),
            max_chars: target.max_chars,
            note: target.note.to_string(),
        })
        .collect::<Vec<_>>();

    let discovery = agent_rt::discovery_for_manager(&manager)?;
    let enabled = agent_rt::store::load_agent_enabled_map(manager.db())?;
    for agent in discovery.agents {
        let is_enabled = enabled.get(&agent.id).copied().unwrap_or(true);
        if !is_enabled {
            continue;
        }
        if matches!(agent.source, agent_rt::AgentSource::Builtin)
            && !agent_rt::store::is_builtin_agent_installed(manager.db(), &agent.id)?
        {
            continue;
        }
        if !agent.capabilities.prompt {
            continue;
        }
        targets.push(PersonaPromptTarget {
            key: format!("agent:{}", agent.id),
            display_name: agent.name,
            kind: "agent".to_string(),
            target_file: String::new(),
            layer: "rules".to_string(),
            max_chars: None,
            note: "Managed by the plugin agent prompt presets.".to_string(),
        });
    }
    Ok(targets)
}

// ---------------------------------------------------------------------------
// Typed prompt preset adapters
// ---------------------------------------------------------------------------

/// Per-target context passed to a typed native prompt adapter.
struct PromptTargetContext {
    app: crate::host::AppHandle,
    key: String,
}

impl PromptTargetContext {
    fn db_state(&self) -> crate::host::State<'_, SqliteDbState> {
        self.app.state::<SqliteDbState>()
    }

    fn manager_state(&self) -> crate::host::State<'_, PluginManagerState> {
        self.app.state::<PluginManagerState>()
    }

    fn agent_id(&self) -> Result<&str, String> {
        self.key
            .strip_prefix("agent:")
            .ok_or_else(|| format!("Unknown persona prompt target '{}'", self.key))
    }
}

pub(super) trait PromptPresetView {
    fn preset_id(&self) -> &str;
    fn preset_name(&self) -> &str;
    fn preset_content(&self) -> &str;
    fn preset_is_applied(&self) -> bool;
}

/// Type-safe view of every CLI's prompt-preset commands.
///
/// Each adapter maps created/updated views directly to the CLI's own input
/// type; no `serde_json` reflection is involved in the push path.
trait NativePromptAdapter {
    type Input;
    type View: PromptPresetView;

    fn make_input(id: Option<String>, name: &str, content: &str) -> Self::Input;
    async fn list(ctx: &PromptTargetContext) -> Result<Vec<Self::View>, String>;
    async fn create(
        ctx: &PromptTargetContext,
        input: Self::Input,
    ) -> Result<Self::View, String>;
    async fn update(
        ctx: &PromptTargetContext,
        input: Self::Input,
    ) -> Result<Self::View, String>;
    async fn apply(ctx: &PromptTargetContext, config_id: &str) -> Result<(), String>;
    async fn disable(ctx: &PromptTargetContext, config_id: &str) -> Result<(), String>;
}

macro_rules! native_prompt_adapter {
    (
        $adapter:ident,
        $view:path,
        $input:path,
        $list:path,
        $create:path,
        $update:path,
        $apply:path,
        $disable:path
    ) => {
        impl PromptPresetView for $view {
            fn preset_id(&self) -> &str {
                &self.id
            }
            fn preset_name(&self) -> &str {
                &self.name
            }
            fn preset_content(&self) -> &str {
                &self.content
            }
            fn preset_is_applied(&self) -> bool {
                self.is_applied
            }
        }

        struct $adapter;

        impl NativePromptAdapter for $adapter {
            type Input = $input;
            type View = $view;

            fn make_input(id: Option<String>, name: &str, content: &str) -> $input {
                $input {
                    id,
                    name: name.to_string(),
                    content: content.to_string(),
                }
            }

            async fn list(ctx: &PromptTargetContext) -> Result<Vec<$view>, String> {
                $list(ctx.db_state()).await
            }

            async fn create(
                ctx: &PromptTargetContext,
                input: $input,
            ) -> Result<$view, String> {
                $create(ctx.db_state(), ctx.app.clone(), input).await
            }

            async fn update(
                ctx: &PromptTargetContext,
                input: $input,
            ) -> Result<$view, String> {
                $update(ctx.db_state(), ctx.app.clone(), input).await
            }

            async fn apply(ctx: &PromptTargetContext, config_id: &str) -> Result<(), String> {
                $apply(ctx.db_state(), ctx.app.clone(), config_id.to_string()).await
            }

            async fn disable(ctx: &PromptTargetContext, config_id: &str) -> Result<(), String> {
                $disable(ctx.db_state(), ctx.app.clone(), config_id.to_string()).await
            }
        }
    };
}

native_prompt_adapter!(
    ClaudePromptAdapter,
    crate::coding::claude_code::types::ClaudePromptConfig,
    crate::coding::claude_code::types::ClaudePromptConfigInput,
    crate::coding::claude_code::commands::list_claude_prompt_configs,
    crate::coding::claude_code::commands::create_claude_prompt_config,
    crate::coding::claude_code::commands::update_claude_prompt_config,
    crate::coding::claude_code::commands::apply_claude_prompt_config,
    crate::coding::claude_code::commands::disable_claude_prompt_config
);
native_prompt_adapter!(
    ClaudeDesktopPromptAdapter,
    crate::coding::claude_desktop::types::ClaudeDesktopPromptConfig,
    crate::coding::claude_desktop::types::ClaudeDesktopPromptConfigInput,
    crate::coding::claude_desktop::prompt::list_claude_desktop_prompt_configs,
    crate::coding::claude_desktop::prompt::create_claude_desktop_prompt_config,
    crate::coding::claude_desktop::prompt::update_claude_desktop_prompt_config,
    crate::coding::claude_desktop::prompt::apply_claude_desktop_prompt_config,
    crate::coding::claude_desktop::prompt::disable_claude_desktop_prompt_config
);
native_prompt_adapter!(
    CodexPromptAdapter,
    crate::coding::codex::types::CodexPromptConfig,
    crate::coding::codex::types::CodexPromptConfigInput,
    crate::coding::codex::commands::list_codex_prompt_configs,
    crate::coding::codex::commands::create_codex_prompt_config,
    crate::coding::codex::commands::update_codex_prompt_config,
    crate::coding::codex::commands::apply_codex_prompt_config,
    crate::coding::codex::commands::disable_codex_prompt_config
);
native_prompt_adapter!(
    GrokPromptAdapter,
    crate::coding::grok::types::GrokPromptConfig,
    crate::coding::grok::types::GrokPromptConfigInput,
    crate::coding::grok::commands::list_grok_prompt_configs,
    crate::coding::grok::commands::create_grok_prompt_config,
    crate::coding::grok::commands::update_grok_prompt_config,
    crate::coding::grok::commands::apply_grok_prompt_config,
    crate::coding::grok::commands::disable_grok_prompt_config
);
native_prompt_adapter!(
    KimiPromptAdapter,
    crate::coding::kimi::types::KimiPromptConfig,
    crate::coding::kimi::types::KimiPromptConfigInput,
    crate::coding::kimi::commands::list_kimi_prompt_configs,
    crate::coding::kimi::commands::create_kimi_prompt_config,
    crate::coding::kimi::commands::update_kimi_prompt_config,
    crate::coding::kimi::commands::apply_kimi_prompt_config,
    crate::coding::kimi::commands::disable_kimi_prompt_config
);
native_prompt_adapter!(
    GeminiCliPromptAdapter,
    crate::coding::gemini_cli::types::GeminiCliPromptConfig,
    crate::coding::gemini_cli::types::GeminiCliPromptConfigInput,
    crate::coding::gemini_cli::commands::list_gemini_cli_prompt_configs,
    crate::coding::gemini_cli::commands::create_gemini_cli_prompt_config,
    crate::coding::gemini_cli::commands::update_gemini_cli_prompt_config,
    crate::coding::gemini_cli::commands::apply_gemini_cli_prompt_config,
    crate::coding::gemini_cli::commands::disable_gemini_cli_prompt_config
);
native_prompt_adapter!(
    OpenCodePromptAdapter,
    crate::coding::open_code::types::OpenCodePromptConfig,
    crate::coding::open_code::types::OpenCodePromptConfigInput,
    crate::coding::open_code::commands::list_opencode_prompt_configs,
    crate::coding::open_code::commands::create_opencode_prompt_config,
    crate::coding::open_code::commands::update_opencode_prompt_config,
    crate::coding::open_code::commands::apply_opencode_prompt_config,
    crate::coding::open_code::commands::disable_opencode_prompt_config
);
native_prompt_adapter!(
    PiPromptAdapter,
    crate::coding::pi::types::PiPromptConfig,
    crate::coding::pi::types::PiPromptConfigInput,
    crate::coding::pi::commands::list_pi_prompt_configs,
    crate::coding::pi::commands::create_pi_prompt_config,
    crate::coding::pi::commands::update_pi_prompt_config,
    crate::coding::pi::commands::apply_pi_prompt_config,
    crate::coding::pi::commands::disable_pi_prompt_config
);
native_prompt_adapter!(
    OmpPromptAdapter,
    crate::coding::oh_my_pi::types::OmpPromptConfig,
    crate::coding::oh_my_pi::types::OmpPromptConfigInput,
    crate::coding::oh_my_pi::commands::list_omp_prompt_configs,
    crate::coding::oh_my_pi::commands::create_omp_prompt_config,
    crate::coding::oh_my_pi::commands::update_omp_prompt_config,
    crate::coding::oh_my_pi::commands::apply_omp_prompt_config,
    crate::coding::oh_my_pi::commands::disable_omp_prompt_config
);
native_prompt_adapter!(
    OmoNativePromptAdapter,
    crate::coding::omo_native::types::OmoNativePromptConfig,
    crate::coding::omo_native::types::OmoNativePromptConfigInput,
    crate::coding::omo_native::prompt::list_omo_native_prompt_configs,
    crate::coding::omo_native::prompt::create_omo_native_prompt_config,
    crate::coding::omo_native::prompt::update_omo_native_prompt_config,
    crate::coding::omo_native::prompt::apply_omo_native_prompt_config,
    crate::coding::omo_native::prompt::disable_omo_native_prompt_config
);
native_prompt_adapter!(
    HermesPromptAdapter,
    crate::coding::hermes::types::HermesPromptConfig,
    crate::coding::hermes::types::HermesPromptConfigInput,
    crate::coding::hermes::commands::list_hermes_prompt_configs,
    crate::coding::hermes::commands::create_hermes_prompt_config,
    crate::coding::hermes::commands::update_hermes_prompt_config,
    crate::coding::hermes::commands::apply_hermes_prompt_config,
    crate::coding::hermes::commands::disable_hermes_prompt_config
);
native_prompt_adapter!(
    DshPromptAdapter,
    crate::coding::dsh::types::DshPromptConfig,
    crate::coding::dsh::types::DshPromptConfigInput,
    crate::coding::dsh::commands::list_dsh_prompt_configs,
    crate::coding::dsh::commands::create_dsh_prompt_config,
    crate::coding::dsh::commands::update_dsh_prompt_config,
    crate::coding::dsh::commands::apply_dsh_prompt_config,
    crate::coding::dsh::commands::disable_dsh_prompt_config
);
native_prompt_adapter!(
    ZcodePromptAdapter,
    crate::coding::zcode::types::ZcodePromptConfig,
    crate::coding::zcode::types::ZcodePromptConfigInput,
    crate::coding::zcode::commands::list_zcode_prompt_configs,
    crate::coding::zcode::commands::create_zcode_prompt_config,
    crate::coding::zcode::commands::update_zcode_prompt_config,
    crate::coding::zcode::commands::apply_zcode_prompt_config,
    crate::coding::zcode::commands::disable_zcode_prompt_config
);
native_prompt_adapter!(
    CodebuddyPromptAdapter,
    crate::coding::codebuddy::types::CodebuddyPromptConfig,
    crate::coding::codebuddy::types::CodebuddyPromptConfigInput,
    crate::coding::codebuddy::commands::list_codebuddy_prompt_configs,
    crate::coding::codebuddy::commands::create_codebuddy_prompt_config,
    crate::coding::codebuddy::commands::update_codebuddy_prompt_config,
    crate::coding::codebuddy::commands::apply_codebuddy_prompt_config,
    crate::coding::codebuddy::commands::disable_codebuddy_prompt_config
);

impl PromptPresetView for agent_prompt::AgentPromptConfigDto {
    fn preset_id(&self) -> &str {
        &self.id
    }
    fn preset_name(&self) -> &str {
        &self.name
    }
    fn preset_content(&self) -> &str {
        &self.content
    }
    fn preset_is_applied(&self) -> bool {
        self.is_applied
    }
}

struct AgentPromptAdapter;

impl NativePromptAdapter for AgentPromptAdapter {
    type Input = agent_prompt::AgentPromptConfigInput;
    type View = agent_prompt::AgentPromptConfigDto;

    fn make_input(id: Option<String>, name: &str, content: &str) -> Self::Input {
        agent_prompt::AgentPromptConfigInput {
            id,
            name: name.to_string(),
            content: content.to_string(),
            target_file: None,
        }
    }

    async fn list(ctx: &PromptTargetContext) -> Result<Vec<Self::View>, String> {
        agent_prompt::plugins_cli_prompt_configs_list(
            ctx.manager_state(),
            ctx.agent_id()?.to_string(),
        )
    }

    async fn create(
        ctx: &PromptTargetContext,
        input: Self::Input,
    ) -> Result<Self::View, String> {
        agent_prompt::plugins_cli_prompt_config_create(
            ctx.manager_state(),
            ctx.app.clone(),
            ctx.agent_id()?.to_string(),
            input,
        )
    }

    async fn update(
        ctx: &PromptTargetContext,
        input: Self::Input,
    ) -> Result<Self::View, String> {
        agent_prompt::plugins_cli_prompt_config_update(
            ctx.manager_state(),
            ctx.app.clone(),
            ctx.agent_id()?.to_string(),
            input,
        )
    }

    async fn apply(ctx: &PromptTargetContext, config_id: &str) -> Result<(), String> {
        agent_prompt::plugins_cli_prompt_config_apply(
            ctx.manager_state(),
            ctx.app.clone(),
            ctx.agent_id()?.to_string(),
            config_id.to_string(),
        )
    }

    async fn disable(ctx: &PromptTargetContext, config_id: &str) -> Result<(), String> {
        agent_prompt::plugins_cli_prompt_config_disable(
            ctx.manager_state(),
            ctx.app.clone(),
            ctx.agent_id()?.to_string(),
            config_id.to_string(),
        )
    }
}

/// Preserve a hand-written live prompt before it is replaced: create a backup
/// preset but do not apply it, so the user can restore the original later.
///
/// The backup is only needed while the local `__local__` preset is the one in
/// use. Other stored DB presets are irrelevant: an unapplied preset must not
/// stop a backup of the hand-written prompt the user is actually running.
pub(super) fn local_backup_content<V: PromptPresetView>(
    configs: &[V],
    persona_bodies: &HashSet<String>,
) -> Option<String> {
    if configs
        .iter()
        .any(|config| config.preset_name() == ORIGINAL_LOCAL_BACKUP_NAME)
    {
        return None;
    }
    let applied = configs.iter().find(|config| config.preset_is_applied())?;
    if applied.preset_id() != LOCAL_CONFIG_ID {
        return None;
    }
    let content = applied.preset_content().trim();
    let already_persona = applied.preset_name().starts_with(PERSONA_PRESET_PREFIX)
        || applied.preset_name() == ORIGINAL_LOCAL_BACKUP_NAME
        || persona_bodies.contains(content);
    (!content.is_empty() && !already_persona).then(|| content.to_string())
}

async fn push_native_with_adapter<A: NativePromptAdapter>(
    ctx: &PromptTargetContext,
    target_name: &str,
    content: &str,
    persona_bodies: &HashSet<String>,
) -> Result<&'static str, String> {
    let configs = A::list(ctx).await?;
    if let Some(local_content) = local_backup_content(&configs, persona_bodies) {
        A::create(
            ctx,
            A::make_input(None, ORIGINAL_LOCAL_BACKUP_NAME, &local_content),
        )
        .await?;
    }
    let existing_id = configs
        .iter()
        .find(|config| config.preset_name() == target_name)
        .map(|config| config.preset_id().to_string());
    let action = if existing_id.is_some() {
        "updated"
    } else {
        "created"
    };
    let input = A::make_input(existing_id.clone(), target_name, content);
    let saved = if existing_id.is_some() {
        A::update(ctx, input).await?
    } else {
        A::create(ctx, input).await?
    };
    A::apply(ctx, saved.preset_id()).await?;
    Ok(action)
}

/// Roll back one CLI only when it is still showing a persona preset.
///
/// A prompt the user switched to manually is never overwritten.
async fn rollback_native_with_adapter<A: NativePromptAdapter>(
    ctx: &PromptTargetContext,
) -> Result<bool, String> {
    let configs = A::list(ctx).await?;
    let Some(applied) = configs.iter().find(|config| config.preset_is_applied()) else {
        return Ok(false);
    };
    if !applied.preset_name().starts_with(PERSONA_PRESET_PREFIX) {
        return Ok(false);
    }
    if let Some(backup) = configs
        .iter()
        .find(|config| config.preset_name() == ORIGINAL_LOCAL_BACKUP_NAME)
    {
        A::apply(ctx, backup.preset_id()).await?;
    } else {
        A::disable(ctx, applied.preset_id()).await?;
    }
    Ok(true)
}

async fn push_native_prompt(
    ctx: &PromptTargetContext,
    target_name: &str,
    content: &str,
    persona_bodies: &HashSet<String>,
) -> Result<&'static str, String> {
    match ctx.key.as_str() {
        "claudecode" => {
            push_native_with_adapter::<ClaudePromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "claudedesktop" => {
            push_native_with_adapter::<ClaudeDesktopPromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "codex" => {
            push_native_with_adapter::<CodexPromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "grok" => {
            push_native_with_adapter::<GrokPromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "kimi" => {
            push_native_with_adapter::<KimiPromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "geminicli" => {
            push_native_with_adapter::<GeminiCliPromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "opencode" => {
            push_native_with_adapter::<OpenCodePromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "pi" => {
            push_native_with_adapter::<PiPromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "oh_my_pi" => {
            push_native_with_adapter::<OmpPromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "omo_native" => {
            push_native_with_adapter::<OmoNativePromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "hermes" => {
            push_native_with_adapter::<HermesPromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "dsh" => {
            push_native_with_adapter::<DshPromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "zcode" => {
            push_native_with_adapter::<ZcodePromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        "codebuddy" => {
            push_native_with_adapter::<CodebuddyPromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        key if key.starts_with("agent:") => {
            push_native_with_adapter::<AgentPromptAdapter>(
                ctx,
                target_name,
                content,
                persona_bodies,
            )
            .await
        }
        other => Err(format!("Unknown persona prompt target '{other}'")),
    }
}

async fn rollback_prompt_target(ctx: &PromptTargetContext) -> Result<bool, String> {
    macro_rules! rollback {
        ($adapter:ty) => {
            rollback_native_with_adapter::<$adapter>(ctx).await
        };
    }
    match ctx.key.as_str() {
        "claudecode" => rollback!(ClaudePromptAdapter),
        "claudedesktop" => rollback!(ClaudeDesktopPromptAdapter),
        "codex" => rollback!(CodexPromptAdapter),
        "grok" => rollback!(GrokPromptAdapter),
        "kimi" => rollback!(KimiPromptAdapter),
        "geminicli" => rollback!(GeminiCliPromptAdapter),
        "opencode" => rollback!(OpenCodePromptAdapter),
        "pi" => rollback!(PiPromptAdapter),
        "oh_my_pi" => rollback!(OmpPromptAdapter),
        "omo_native" => rollback!(OmoNativePromptAdapter),
        "hermes" => rollback!(HermesPromptAdapter),
        "dsh" => rollback!(DshPromptAdapter),
        "zcode" => rollback!(ZcodePromptAdapter),
        "codebuddy" => rollback!(CodebuddyPromptAdapter),
        key if key.starts_with("agent:") => rollback!(AgentPromptAdapter),
        other => Err(format!("Unknown persona prompt target '{other}'")),
    }
}

/// Roll back persona prompt presets for the given CLI targets.
///
/// Failures are reported through `persona-sync-warning`; settings saves are
/// never blocked by a rollback failure.
pub(super) async fn rollback_persona_prompt_sync(
    app: &crate::host::AppHandle,
    keys: &[String],
) -> Vec<PersonaPushCliResult> {
    if keys.is_empty() {
        return Vec::new();
    }
    let available = list_persona_prompt_targets(app).unwrap_or_default();
    let mut failed = Vec::new();
    for key in keys {
        let ctx = PromptTargetContext {
            app: app.clone(),
            key: key.clone(),
        };
        if let Err(error) = rollback_prompt_target(&ctx).await {
            log::warn!("Persona prompt rollback failed for '{key}': {error}");
            let display_name = available
                .iter()
                .find(|target| &target.key == key)
                .map(|target| target.display_name.clone())
                .unwrap_or_else(|| key.clone());
            failed.push(PersonaPushCliResult {
                cli_key: key.clone(),
                display_name,
                success: false,
                action: "rollback_failed".to_string(),
                message: error,
            });
        }
    }
    if !failed.is_empty() {
        let _ = app.emit("persona-sync-warning", json!({ "failed": failed }));
    }
    failed
}

/// Grok appends the prompt file to its system prompt and silently truncates
/// above 9,600 characters. Truncate explicitly on a UTF-8 character boundary so
/// the limit is visible in the push result.
pub(super) fn persona_push_content(target_key: &str, content: &str) -> (String, bool) {
    if target_key == "grok" && content.chars().count() > GROK_PROMPT_MAX_CHARS {
        (content.chars().take(GROK_PROMPT_MAX_CHARS).collect(), true)
    } else {
        (content.to_string(), false)
    }
}

pub async fn push_persona_to_clis(
    app: &crate::host::AppHandle,
    persona_id: &str,
    cli_keys: &[String],
) -> Result<Vec<PersonaPushCliResult>, String> {
    let manager = app.state::<PluginManagerState>();
    let persona = get_persona(manager.db(), persona_id)?
        .ok_or_else(|| format!("Persona '{persona_id}' not found"))?;
    if persona.body.trim().is_empty() {
        return Err("Persona body cannot be empty".to_string());
    }
    // Fixed naming contract: the pushed preset is discoverable and updatable
    // across runs because every push reuses this exact name.
    let target_name = format!("{PERSONA_PRESET_PREFIX}{}", persona.name);
    let content = persona.body.clone();

    let available = list_persona_prompt_targets(app)?;
    let requested: Vec<String> = if cli_keys.is_empty() {
        available.iter().map(|target| target.key.clone()).collect()
    } else {
        cli_keys.to_vec()
    };

    // Every persona body we know about; a live prompt file whose content
    // already equals one of them was written by a previous persona push and is
    // not the user's original handwritten prompt.
    let persona_bodies: HashSet<String> = list_persona_records(manager.db())?
        .into_iter()
        .map(|record| record.body.trim().to_string())
        .filter(|body| !body.is_empty())
        .collect();

    let mut results = Vec::with_capacity(requested.len());
    for key in requested {
        let target = available.iter().find(|target| target.key == key);
        let display_name = target
            .map(|target| target.display_name.clone())
            .unwrap_or_else(|| key.clone());
        let (target_content, truncated) = persona_push_content(&key, &content);
        let ctx = PromptTargetContext {
            app: app.clone(),
            key: key.clone(),
        };
        let outcome =
            push_native_prompt(&ctx, &target_name, &target_content, &persona_bodies).await;

        results.push(match outcome {
            Ok(action) => {
                let mut message = if action == "created" {
                    "Created and applied".to_string()
                } else {
                    "Updated and applied".to_string()
                };
                if truncated {
                    message.push_str(" (truncated to 9600 chars for Grok limit)");
                }
                PersonaPushCliResult {
                    cli_key: key,
                    display_name,
                    success: true,
                    action: action.to_string(),
                    message,
                }
            }
            Err(error) => PersonaPushCliResult {
                cli_key: key,
                display_name,
                success: false,
                action: "failed".to_string(),
                message: error,
            },
        });
    }
    Ok(results)
}
