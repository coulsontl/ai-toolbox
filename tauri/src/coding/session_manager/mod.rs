mod antigravity;
mod antigravity_app;
mod claude_code;
mod claude_desktop;
mod codex;
// Shared with the gateway's local-session usage collector, which follows the
// same rollout lineage when it deduplicates a Codex child's inherited history.
pub(crate) mod codex_rollout;
mod codex_scratch;
mod dsh;
mod gemini_cli;
mod grok;
mod hermes;
// Public so `tauri/tests/coding/kimi/` can regression-test the Kimi session
// scan/parse/snapshot helpers against fixtures.
pub mod kimi;
mod message_blocks;
mod oh_my_pi;
mod open_claw;
mod open_code;
mod pi;
mod tool_normalizer;
mod utils;
mod workbuddy_family;
mod zcode;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use crate::host::Manager;

use crate::coding::runtime_location::{
    build_windows_unc_path, expand_home_from_user_root, get_antigravity_runtime_location_async,
    get_claude_runtime_location_async, get_codex_runtime_location_async,
    get_gemini_cli_runtime_location_async, get_grok_runtime_location_async,
    get_kimi_runtime_location_async, get_oh_my_pi_runtime_location_async,
    get_omo_native_runtime_location_async, get_openclaw_runtime_location_async,
    get_opencode_runtime_location_async,
    get_pi_runtime_location_async, RuntimeLocationInfo, RuntimeLocationMode, WslLocationInfo,
};
use crate::db::helpers::db_get;
use crate::db::schema::{DbTable, SyncEntityKind};
use crate::db::SqliteDbState;

pub use codex_scratch::{
    CodexCleanupFailure, CodexCleanupOptions, CodexCleanupPreview, CodexCleanupPreviewItem,
    CodexCleanupSkip, CodexCleanupSummary, CodexScratchResidue, CodexScratchResidueTrustEntry,
    CodexScratchResidueWorkspace,
};

const SESSION_CACHE_TTL: Duration = Duration::from_secs(15);
const MAX_SESSION_CACHE_ENTRIES: usize = 16;
const DEFAULT_SESSION_PATH_LIMIT: usize = 200;
const MAX_SESSION_PATH_LIMIT: usize = 500;
const EXPORT_SCHEMA_VERSION: u8 = 2;
const EXPORT_SCHEMA_NAME: &str = "ai-toolbox.session-export.v2";
const SNAPSHOT_FORMAT_CODEX: &str = "codex-jsonl";
const SNAPSHOT_FORMAT_CLAUDE_CODE: &str = "claudecode-project-session";
const SNAPSHOT_FORMAT_GEMINI_CLI: &str = "gemini-cli-session-json";
const SNAPSHOT_FORMAT_OPENCLAW: &str = "openclaw-agent-session";
const SNAPSHOT_FORMAT_OPENCODE: &str = "opencode-official-export";
const SNAPSHOT_FORMAT_PI: &str = "pi-session-jsonl";
const SNAPSHOT_FORMAT_OMP: &str = "omp-session-jsonl";
const SNAPSHOT_FORMAT_GROK: &str = "grok-session-directory";
const GROK_NATIVE_EXPORT_SCHEMA: &str = "ai-toolbox.grok-native-snapshot.v1";
const SNAPSHOT_FORMAT_KIMI: &str = "kimi-session-directory";

#[derive(Debug, Clone)]
struct SessionCacheEntry {
    created_at: Instant,
    sessions: Vec<SessionMeta>,
}

static SESSION_LIST_CACHE: LazyLock<Mutex<HashMap<String, SessionCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub provider_id: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_active_at: Option<i64>,
    pub source_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_distro: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMessage {
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_type: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<SessionMessageBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<SessionMessageUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_sidechain: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMessageBlock {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

pub(crate) fn assign_missing_message_ids(messages: &mut [SessionMessage], provider_id: &str) {
    for (index, message) in messages.iter_mut().enumerate() {
        if message
            .id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_some()
        {
            continue;
        }

        message.id = Some(format!("{provider_id}-message-{index:06}"));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMessageUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListPage {
    pub items: Vec<SessionMeta>,
    pub page: u32,
    pub page_size: u32,
    pub total: usize,
    pub has_more: bool,
    #[serde(default)]
    pub partial: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_state: Option<String>,
    #[serde(default)]
    pub meta_complete: bool,
    #[serde(default)]
    pub message_search_complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_sources: Vec<SessionSourceOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSourceOption {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distro: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetail {
    pub meta: SessionMeta,
    pub messages: Vec<SessionMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSubagentMeta {
    pub id: String,
    pub source_path: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_type: Option<String>,
    pub message_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_message_time: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message_time: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionFailure {
    pub source_path: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteToolSessionsResult {
    pub deleted_count: usize,
    pub failed_items: Vec<DeleteSessionFailure>,
    /// Auxiliary Codex scratch cleanup, reported separately from the deletion:
    /// a cleanup failure is never a deletion failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<CodexCleanupSummary>,
}

/// The result of deleting one session, including any auxiliary cleanup.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteToolSessionResult {
    pub source_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<CodexCleanupSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSessionItem {
    pub source_path: String,
    pub export_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSessionFailure {
    pub source_path: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportToolSessionsResult {
    pub exported_count: usize,
    pub exported_items: Vec<ExportSessionItem>,
    pub failed_items: Vec<ExportSessionFailure>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeSnapshot {
    format: String,
    payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportedSessionFile {
    version: u8,
    schema: String,
    tool: String,
    exported_at: String,
    meta: SessionMeta,
    normalized_messages: Vec<SessionMessage>,
    native_snapshot: NativeSnapshot,
}

#[derive(Debug, Clone)]
enum ToolSessionContext {
    Antigravity {
        cli_root: PathBuf,
    },
    /// The Antigravity desktop app's conversation index. Read-only; the App
    /// keeps its sessions separately from the CLI store above.
    AntigravityApp {
        db_path: PathBuf,
    },
    Codex {
        sessions_root: PathBuf,
        /// The Codex home directory — `sessions_root`'s parent.
        ///
        /// Carried explicitly because the Codex CLI's own state database
        /// (`state_<N>.sqlite`) is a sibling of `sessions/`, and it decides which
        /// rollout file a thread currently uses. `None` when the root is not a
        /// `sessions` directory, which keeps every DB-dependent path optional.
        codex_home: Option<PathBuf>,
    },
    ClaudeCode {
        projects_root: PathBuf,
    },
    GeminiCli {
        tmp_root: PathBuf,
    },
    OpenClaw {
        agents_root: PathBuf,
    },
    OpenCode {
        runtime_location: RuntimeLocationInfo,
        config_path: PathBuf,
        data_root: PathBuf,
        state_root: PathBuf,
        sqlite_db_path: PathBuf,
    },
    Pi {
        sessions_root: PathBuf,
    },
    OhMyPi {
        sessions_root: PathBuf,
    },
    OmoNative {
        sessions_root: PathBuf,
    },
    Grok {
        sessions_root: PathBuf,
    },
    Kimi {
        sessions_root: PathBuf,
    },
    ClaudeDesktop {
        // Claude Desktop is a GUI with no CLI session files; kept minimal.
        sessions_root: PathBuf,
    },
    Hermes {
        sessions_root: PathBuf,
    },
    Dsh {
        sessions_root: PathBuf,
    },
    /// WorkBuddy desktop and CodeBuddy Code share one transcript layout, so one
    /// context serves both; `product` only selects the reported provider id.
    WorkbuddyFamily {
        projects_root: PathBuf,
        product: workbuddy_family::FamilyProduct,
    },
    Zcode {
        /// ZCode's data root — `~/.zcode`, or the app's configured override.
        ///
        /// The desktop transcripts live under `v2/sessions` while the CLI keeps
        /// its own store under `cli/db/db.sqlite`, so both derive from here.
        data_root: PathBuf,
        sqlite_db_path: PathBuf,
        desktop_sessions_root: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionRuntimeSource {
    Local,
    Wsl,
}

impl SessionRuntimeSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Wsl => "wsl",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionSourceMode {
    All,
    Local,
    Wsl,
}

impl SessionSourceMode {
    fn parse(raw: Option<String>) -> Result<Self, String> {
        match raw
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("all")
        {
            "all" => Ok(Self::All),
            "local" => Ok(Self::Local),
            "wsl" => Ok(Self::Wsl),
            value => Err(format!("Unsupported session source mode: {value}")),
        }
    }

    fn accepts(self, source: SessionRuntimeSource) -> bool {
        matches!(self, Self::All)
            || matches!((self, source), (Self::Local, SessionRuntimeSource::Local))
            || matches!((self, source), (Self::Wsl, SessionRuntimeSource::Wsl))
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Local => "local",
            Self::Wsl => "wsl",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionListLoadMode {
    Auto,
    CacheFirst,
    Full,
    Refresh,
}

impl SessionListLoadMode {
    fn parse(raw: Option<String>) -> Result<Self, String> {
        match raw
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("auto")
        {
            "auto" => Ok(Self::Auto),
            "cache-first" => Ok(Self::CacheFirst),
            "full" => Ok(Self::Full),
            "refresh" => Ok(Self::Refresh),
            value => Err(format!("Unsupported session list load mode: {value}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionTimeRange {
    All,
    Today,
    Last7Days,
    Last30Days,
    OlderThan30Days,
}

impl SessionTimeRange {
    fn parse(raw: Option<String>) -> Result<Self, String> {
        match raw
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("all")
        {
            "all" => Ok(Self::All),
            "today" => Ok(Self::Today),
            "7d" => Ok(Self::Last7Days),
            "30d" => Ok(Self::Last30Days),
            "older_30d" => Ok(Self::OlderThan30Days),
            value => Err(format!("Unsupported session time range: {value}")),
        }
    }

    /// Inclusive-lower / exclusive-upper activity-time bounds in epoch millis.
    /// `None` means the unfiltered `all` view. Last-30-days and older-than-30
    /// days share one cutoff so the two views partition the full list.
    fn bounds(self, now_ms: i64) -> Option<SessionTimeBounds> {
        const DAY_MS: i64 = 86_400_000;
        match self {
            Self::All => None,
            Self::Today => Some(SessionTimeBounds {
                min_ts: Some(local_day_start_ms(now_ms)),
                max_ts: None,
            }),
            Self::Last7Days => Some(SessionTimeBounds {
                min_ts: Some(now_ms - 7 * DAY_MS),
                max_ts: None,
            }),
            Self::Last30Days => Some(SessionTimeBounds {
                min_ts: Some(now_ms - 30 * DAY_MS),
                max_ts: None,
            }),
            Self::OlderThan30Days => Some(SessionTimeBounds {
                min_ts: None,
                max_ts: Some(now_ms - 30 * DAY_MS),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SessionTimeBounds {
    min_ts: Option<i64>,
    max_ts: Option<i64>,
}

/// Start of the local calendar day (00:00) containing `now_ms`, in epoch
/// millis. Derived by subtracting the wall-clock offset from local midnight;
/// on DST-shift days it degrades to the first instant of the day.
fn local_day_start_ms(now_ms: i64) -> i64 {
    use chrono::{Local, TimeZone, Timelike};
    let Some(now) = Local.timestamp_millis_opt(now_ms).single() else {
        return now_ms;
    };
    let elapsed_since_midnight_ms = i64::from(now.time().num_seconds_from_midnight()) * 1000
        + i64::from(now.timestamp_subsec_millis());
    now_ms - elapsed_since_midnight_ms
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionListCacheState {
    None,
    Quick,
    Stale,
    Fresh,
}

impl SessionListCacheState {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Quick => "quick",
            Self::Stale => "stale",
            Self::Fresh => "fresh",
        }
    }
}

#[derive(Debug, Clone)]
struct SessionContextEntry {
    context: ToolSessionContext,
    source: SessionRuntimeSource,
    distro: Option<String>,
}

#[derive(Debug, Clone)]
struct SessionContextSet {
    entries: Vec<SessionContextEntry>,
    available_sources: Vec<SessionSourceOption>,
}

#[derive(Debug, Clone, Copy)]
enum SessionTool {
    Antigravity,
    AntigravityApp,
    Codex,
    ClaudeCode,
    GeminiCli,
    OpenClaw,
    OpenCode,
    Pi,
    OhMyPi,
    OmoNative,
    Grok,
    Kimi,
    ClaudeDesktop,
    Hermes,
    Dsh,
    Workbuddy,
    Codebuddy,
    Zcode,
}

impl SessionTool {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "antigravity" => Ok(Self::Antigravity),
            "antigravity_app" | "antigravity-app" => Ok(Self::AntigravityApp),
            "codex" => Ok(Self::Codex),
            "claudecode" | "claude_code" => Ok(Self::ClaudeCode),
            "geminicli" | "gemini_cli" | "gemini" => Ok(Self::GeminiCli),
            "openclaw" | "open_claw" => Ok(Self::OpenClaw),
            "opencode" | "open_code" => Ok(Self::OpenCode),
            "pi" => Ok(Self::Pi),
            "oh_my_pi" | "omp" => Ok(Self::OhMyPi),
            "omo_native" | "omo" => Ok(Self::OmoNative),
            "grok" => Ok(Self::Grok),
            "kimi" => Ok(Self::Kimi),
            "claudedesktop" | "claude_desktop" => Ok(Self::ClaudeDesktop),
            "hermes" => Ok(Self::Hermes),
            "dsh" => Ok(Self::Dsh),
            "workbuddy" => Ok(Self::Workbuddy),
            "codebuddy" => Ok(Self::Codebuddy),
            "zcode" | "zcode_cli" => Ok(Self::Zcode),
            _ => Err(format!("Unsupported session tool: {raw}")),
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::AntigravityApp => "antigravity_app",
            Self::Codex => "codex",
            Self::ClaudeCode => "claudecode",
            Self::GeminiCli => "geminicli",
            Self::OpenClaw => "openclaw",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
            Self::OhMyPi => "oh_my_pi",
            Self::OmoNative => "omo_native",
            Self::Grok => "grok",
            Self::Kimi => "kimi",
            Self::ClaudeDesktop => "claudedesktop",
            Self::Hermes => "hermes",
            Self::Dsh => "dsh",
            Self::Workbuddy => "workbuddy",
            Self::Codebuddy => "codebuddy",
            Self::Zcode => "zcode",
        }
    }
}

/// Which OpenCode session store this installation reads.
///
/// The module's single source of truth is the page's declared V2 mode, not the
/// tables inside `opencode.db`: an upgraded database keeps both generations and
/// the app must neither auto-switch nor touch the other mode's tables. The
/// gateway usage importer deliberately reads the file's own schema instead — see
/// this module's AGENTS.md.
fn opencode_reads_v2(config_path: &Path) -> bool {
    crate::coding::open_code::v2_migration::is_active(config_path)
}

impl ToolSessionContext {
    fn cache_key(&self) -> String {
        match self {
            Self::Codex {
                sessions_root,
                codex_home,
            } => {
                // The state database is part of the key: it decides which rollout
                // file represents a thread, so swapping `CODEX_SQLITE_HOME` under a
                // stable `sessions/` root must not serve cached rows for the TTL.
                // Mirrors the OpenCode arm, which keys on its own sqlite path.
                let state_db = codex_home
                    .as_deref()
                    .and_then(codex_rollout::resolve_state_db_path)
                    .map(|path| path.display().to_string())
                    .unwrap_or_default();
                format!("codex:{}:{}", sessions_root.display(), state_db)
            }
            Self::Antigravity { cli_root } => format!("antigravity:{}", cli_root.display()),
            Self::AntigravityApp { db_path } => {
                format!("antigravity_app:{}", db_path.display())
            }
            Self::ClaudeCode { projects_root } => {
                format!("claudecode:{}", projects_root.display())
            }
            Self::GeminiCli { tmp_root } => format!("geminicli:{}", tmp_root.display()),
            Self::OpenClaw { agents_root } => format!("openclaw:{}", agents_root.display()),
            Self::OpenCode {
                runtime_location,
                config_path,
                data_root,
                state_root,
                sqlite_db_path,
            } => format!(
                "opencode:{}:{}:{}:{}:{}:{}",
                runtime_location.host_path.display(),
                config_path.display(),
                data_root.display(),
                state_root.display(),
                sqlite_db_path.display(),
                if opencode_reads_v2(config_path) {
                    "v2"
                } else {
                    "v1"
                }
            ),
            Self::Pi { sessions_root } => format!("pi:{}", sessions_root.display()),
            Self::OhMyPi { sessions_root } => format!("oh_my_pi:{}", sessions_root.display()),
            Self::OmoNative { sessions_root } => format!("omo_native:{}", sessions_root.display()),
            Self::Grok { sessions_root } => format!("grok:{}", sessions_root.display()),
            Self::Kimi { sessions_root } => format!("kimi:{}", sessions_root.display()),
            Self::ClaudeDesktop { sessions_root } => {
                format!("claudedesktop:{}", sessions_root.display())
            }
            Self::Hermes { sessions_root } => format!("hermes:{}", sessions_root.display()),
            Self::Dsh { sessions_root } => format!("dsh:{}", sessions_root.display()),
            // The two products read separate roots; the product name keeps
            // their caches apart even if a root were ever shared.
            Self::WorkbuddyFamily {
                projects_root,
                product,
            } => format!("{}:{}", product.provider_id(), projects_root.display()),
            Self::Zcode {
                data_root,
                sqlite_db_path,
                desktop_sessions_root,
            } => format!(
                "zcode:{}:{}:{}",
                data_root.display(),
                sqlite_db_path.display(),
                desktop_sessions_root.display()
            ),
        }
    }
}

/// Resolve a dynamic plugin-agent session tool (`agent:<id>`).
///
/// The id keeps its case (plugin ids are case-sensitive); only agents that
/// declare `sessions` participate, everything else falls back to the static
/// [`SessionTool`] parser.
fn plugin_agent_for_tool(
    app: &crate::host::AppHandle,
    tool: &str,
) -> Option<crate::plugins::agent_rt::AgentManifest> {
    let agent_id = tool.strip_prefix("agent:")?;
    if agent_id.is_empty() {
        return None;
    }
    let manager = app.try_state::<crate::plugins::PluginManagerState>()?;
    let agent = crate::plugins::agent_commands::find_agent(&manager, agent_id).ok()?;
    agent.sessions.as_ref()?;
    Some(agent)
}

fn plugin_agent_write_error(agent: &crate::plugins::agent_rt::AgentManifest) -> String {
    if agent
        .sessions
        .as_ref()
        .is_some_and(|sessions| sessions.read_only)
    {
        "Agent CLI sessions are read-only".to_string()
    } else {
        "Agent CLI session writes are not supported".to_string()
    }
}

/// Build the list page for a plugin agent. Pagination is intentionally
/// absent: the plugin returns the full filtered list and the shared UI
/// replaces its rows in one go.
fn plugin_agent_session_page(
    agent: &crate::plugins::agent_rt::AgentManifest,
    plugins: Option<&crate::plugins::PluginManagerState>,
    query: Option<String>,
    path_filter: Option<String>,
    page_size: u32,
    time_range: SessionTimeRange,
    now_ms: i64,
) -> Result<SessionListPage, String> {
    let mut items = match query.as_deref() {
        Some(query) => crate::plugins::agent_sessions::search_agent_session_matches_with_plugins(
            agent, query, plugins,
        )?,
        None => crate::plugins::agent_sessions::scan_agent_sessions_with_plugins(
            agent, 2000, None, plugins,
        )?,
    };
    if let Some(path_filter) = path_filter.as_deref() {
        items.retain(|item| {
            item.project_dir.as_deref() == Some(path_filter)
                || item.source_path == path_filter
        });
    }
    let bounds = time_range.bounds(now_ms);
    items.retain(|item| session_activity_in_range(item, bounds.as_ref()));
    let mut available_paths: Vec<String> = items
        .iter()
        .filter_map(|item| item.project_dir.clone())
        .collect();
    available_paths.sort();
    available_paths.dedup();
    let total = items.len();
    Ok(SessionListPage {
        items,
        page: 1,
        page_size,
        total,
        has_more: false,
        partial: false,
        cache_state: Some("fresh".to_string()),
        meta_complete: true,
        message_search_complete: true,
        available_paths: Some(available_paths),
        available_sources: vec![SessionSourceOption {
            source: "local".to_string(),
            distro: None,
        }],
    })
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_tool_sessions(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    query: Option<String>,
    path_filter: Option<String>,
    page: Option<u32>,
    page_size: Option<u32>,
    force_refresh: Option<bool>,
    source_mode: Option<String>,
    load_mode: Option<String>,
    time_range: Option<String>,
) -> Result<SessionListPage, String> {
    let query = normalize_query(query);
    let path_filter = normalize_query(path_filter);
    let page = page.unwrap_or(1).max(1);
    let page_size = page_size.unwrap_or(10).clamp(1, 50);
    let force_refresh = force_refresh.unwrap_or(false);
    let source_mode = SessionSourceMode::parse(source_mode)?;
    let load_mode = SessionListLoadMode::parse(load_mode)?;
    let time_range = SessionTimeRange::parse(time_range)?;
    let now_ms = Utc::now().timestamp_millis();

    if let Some(agent) = plugin_agent_for_tool(&app, tool.trim()) {
        // A bound `SourceReader` serves the agent's transcript roots without
        // touching the host file system; the manager is Send + Sync, so the
        // whole call can move into the blocking pool.
        let plugins = app
            .try_state::<crate::plugins::PluginManagerState>()
            .map(|state| state.inner().clone());
        return crate::host::async_runtime::spawn_blocking(move || {
            plugin_agent_session_page(
                &agent,
                plugins.as_ref(),
                query,
                path_filter,
                page_size,
                time_range,
                now_ms,
            )
        })
        .await
        .map_err(|error| format!("Failed to list sessions: {error}"))?;
    }

    let session_tool = SessionTool::parse(tool.trim())?;
    let contexts = resolve_session_contexts(&state.db(), session_tool).await?;

    crate::host::async_runtime::spawn_blocking(move || {
        list_sessions_blocking(
            contexts,
            source_mode,
            query,
            path_filter,
            page as usize,
            page_size as usize,
            force_refresh,
            load_mode,
            time_range,
            now_ms,
        )
    })
    .await
    .map_err(|error| format!("Failed to list sessions: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_tool_session_paths(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    limit: Option<u32>,
    force_refresh: Option<bool>,
) -> Result<Vec<String>, String> {
    let limit = limit
        .map(|value| value as usize)
        .unwrap_or(DEFAULT_SESSION_PATH_LIMIT)
        .clamp(1, MAX_SESSION_PATH_LIMIT);
    let force_refresh = force_refresh.unwrap_or(false);

    if let Some(agent) = plugin_agent_for_tool(&app, tool.trim()) {
        let plugins = app
            .try_state::<crate::plugins::PluginManagerState>()
            .map(|state| state.inner().clone());
        return crate::host::async_runtime::spawn_blocking(move || {
            let mut paths: Vec<String> =
                crate::plugins::agent_sessions::scan_agent_sessions_with_plugins(
                    &agent,
                    2000,
                    None,
                    plugins.as_ref(),
                )?
                .into_iter()
                .filter_map(|session| session.project_dir)
                .collect();
            paths.sort();
            paths.dedup();
            paths.truncate(limit);
            Ok(paths)
        })
        .await
        .map_err(|error| format!("Failed to list session paths: {error}"))?;
    }

    let session_tool = SessionTool::parse(tool.trim())?;
    let context = resolve_context(&state.db(), session_tool).await?;

    crate::host::async_runtime::spawn_blocking(move || {
        list_session_paths_blocking(context, limit, force_refresh)
    })
    .await
    .map_err(|error| format!("Failed to list session paths: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn get_tool_session_detail(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    source_path: String,
) -> Result<SessionDetail, String> {
    if let Some(agent) = plugin_agent_for_tool(&app, tool.trim()) {
        let plugins = app
            .try_state::<crate::plugins::PluginManagerState>()
            .map(|state| state.inner().clone());
        return crate::host::async_runtime::spawn_blocking(move || {
            let messages =
                crate::plugins::agent_sessions::load_agent_session_messages_with_plugins(
                    &agent,
                    &source_path,
                    plugins.as_ref(),
                )?;
            let meta =
                crate::plugins::agent_sessions::agent_session_meta_for_source_with_plugins(
                    &agent,
                    &source_path,
                    plugins.as_ref(),
                )?;
            Ok(SessionDetail { meta, messages })
        })
        .await
        .map_err(|error| format!("Failed to load session detail: {error}"))?;
    }

    let session_tool = SessionTool::parse(tool.trim())?;
    let contexts = resolve_session_contexts(&state.db(), session_tool).await?;

    crate::host::async_runtime::spawn_blocking(move || get_session_detail_blocking(contexts, source_path))
        .await
        .map_err(|error| format!("Failed to load session detail: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_tool_session_subagents(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    source_path: String,
) -> Result<Vec<SessionSubagentMeta>, String> {
    if plugin_agent_for_tool(&app, tool.trim()).is_some() {
        return Ok(Vec::new());
    }

    let session_tool = SessionTool::parse(tool.trim())?;
    let contexts = resolve_session_contexts(&state.db(), session_tool).await?;

    crate::host::async_runtime::spawn_blocking(move || {
        list_session_subagents_blocking(contexts, source_path)
    })
    .await
    .map_err(|error| format!("Failed to list subagent sessions: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn get_tool_subagent_session_detail(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    parent_source_path: String,
    subagent_source_path: String,
) -> Result<SessionDetail, String> {
    if plugin_agent_for_tool(&app, tool.trim()).is_some() {
        return Err("Agent CLI sessions have no subagent sessions".to_string());
    }

    let session_tool = SessionTool::parse(tool.trim())?;
    let contexts = resolve_session_contexts(&state.db(), session_tool).await?;

    crate::host::async_runtime::spawn_blocking(move || {
        get_subagent_session_detail_blocking(contexts, parent_source_path, subagent_source_path)
    })
    .await
    .map_err(|error| format!("Failed to load subagent session detail: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn delete_tool_session(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    source_path: String,
    cleanup: Option<CodexCleanupOptions>,
) -> Result<DeleteToolSessionResult, String> {
    if let Some(agent) = plugin_agent_for_tool(&app, tool.trim()) {
        return Err(plugin_agent_write_error(&agent));
    }

    let session_tool = SessionTool::parse(tool.trim())?;
    let contexts = resolve_session_contexts(&state.db(), session_tool).await?;

    crate::host::async_runtime::spawn_blocking(move || {
        delete_session_blocking(contexts, source_path, cleanup.unwrap_or_default())
    })
    .await
    .map_err(|error| format!("Failed to delete session: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn delete_tool_sessions(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    source_paths: Vec<String>,
    cleanup: Option<CodexCleanupOptions>,
) -> Result<DeleteToolSessionsResult, String> {
    if let Some(agent) = plugin_agent_for_tool(&app, tool.trim()) {
        return Err(plugin_agent_write_error(&agent));
    }

    let session_tool = SessionTool::parse(tool.trim())?;
    let contexts = resolve_session_contexts(&state.db(), session_tool).await?;

    crate::host::async_runtime::spawn_blocking(move || {
        delete_sessions_blocking(contexts, source_paths, cleanup.unwrap_or_default())
    })
    .await
    .map_err(|error| format!("Failed to delete sessions: {error}"))
}

/// Bound on a Codex residue scan or cleanup.
///
/// Both walk every rollout head of a Codex home, so they are allowed more time
/// than a single config read while still failing on a dead WSL root.
const CODEX_RESIDUE_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Bound on the cleanup preview a delete confirmation waits for.
///
/// It sits on the critical path of *every* Codex delete — the dialog cannot open
/// before it answers — so it is capped shorter than the scan it resembles. A
/// preview that runs out of time costs the dialog its optional checkboxes, which
/// the user can retry; a dialog that never opens blocks the delete itself.
const CODEX_CLEANUP_PREVIEW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// The Codex scratch cleanup a delete could offer for the given sessions.
///
/// Read-only: nothing is removed here, and a failure to inspect only means the
/// confirmation dialog shows no cleanup options.
#[ai_toolbox_rpc_macros::command]
pub async fn preview_codex_session_cleanup(
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    source_paths: Vec<String>,
) -> Result<CodexCleanupPreview, String> {
    let session_tool = SessionTool::parse(tool.trim())?;
    if !matches!(session_tool, SessionTool::Codex) {
        return Ok(CodexCleanupPreview { items: Vec::new() });
    }

    let contexts = resolve_session_contexts(&state.db(), session_tool).await?;

    crate::coding::file_io::run_blocking_fs_operation(
        CODEX_CLEANUP_PREVIEW_TIMEOUT,
        "inspect the Codex cleanup candidates",
        "the sessions being deleted",
        move || Ok(codex_scratch::preview(&contexts, &source_paths)),
    )
    .await
}

/// List the Codex project-less chat residue that no session references any more.
#[ai_toolbox_rpc_macros::command]
pub async fn scan_codex_scratch_residue(
    state: crate::host::State<'_, SqliteDbState>,
    source_mode: Option<String>,
) -> Result<CodexScratchResidue, String> {
    let parsed_mode = SessionSourceMode::parse(source_mode)?;
    let contexts = resolve_session_contexts(&state.db(), SessionTool::Codex).await?;

    crate::coding::file_io::run_blocking_fs_operation(
        CODEX_RESIDUE_IO_TIMEOUT,
        "scan Codex scratch residue",
        "the selected Codex source",
        move || Ok(codex_scratch::scan_residue(&contexts, parsed_mode)),
    )
    .await
}

/// Remove the selected Codex scratch residue.
///
/// Eligibility is re-checked here: the scan result the dialog showed may be old.
/// The cleanup re-walks the rollout tree to do that, so it gets the same budget
/// as the scan — reporting a timeout while the deletions carry on in the
/// background would leave the user with neither a result nor an error.
#[ai_toolbox_rpc_macros::command]
pub async fn clean_codex_scratch_residue(
    state: crate::host::State<'_, SqliteDbState>,
    source_mode: Option<String>,
    workspace_paths: Vec<String>,
    trust_keys: Vec<String>,
    date_dirs: Vec<String>,
) -> Result<CodexCleanupSummary, String> {
    let parsed_mode = SessionSourceMode::parse(source_mode)?;
    let contexts = resolve_session_contexts(&state.db(), SessionTool::Codex).await?;

    crate::coding::file_io::run_blocking_fs_operation(
        CODEX_RESIDUE_IO_TIMEOUT,
        "clean Codex scratch residue",
        "the selected Codex source",
        move || {
            Ok(codex_scratch::clean_residue(
                &contexts,
                parsed_mode,
                &workspace_paths,
                &trust_keys,
                &date_dirs,
            ))
        },
    )
    .await
}

#[ai_toolbox_rpc_macros::command]
pub async fn export_tool_session(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    source_path: String,
    export_path: String,
    export_format: Option<String>,
) -> Result<(), String> {
    if let Some(agent) = plugin_agent_for_tool(&app, tool.trim()) {
        return Err(plugin_agent_write_error(&agent));
    }
    let session_tool = SessionTool::parse(tool.trim())?;
    let contexts = resolve_session_contexts(&state.db(), session_tool).await?;
    let normalized_tool = session_tool.as_str().to_string();

    crate::host::async_runtime::spawn_blocking(move || {
        export_session_blocking(
            contexts,
            normalized_tool,
            source_path,
            export_path,
            export_format.as_deref().unwrap_or("ai_toolbox").to_string(),
        )
    })
    .await
    .map_err(|error| format!("Failed to export session: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn export_tool_sessions(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    source_paths: Vec<String>,
    export_dir: String,
    export_format: Option<String>,
) -> Result<ExportToolSessionsResult, String> {
    if let Some(agent) = plugin_agent_for_tool(&app, tool.trim()) {
        return Err(plugin_agent_write_error(&agent));
    }
    let session_tool = SessionTool::parse(tool.trim())?;
    let contexts = resolve_session_contexts(&state.db(), session_tool).await?;
    let normalized_tool = session_tool.as_str().to_string();

    crate::host::async_runtime::spawn_blocking(move || {
        export_sessions_blocking(
            contexts,
            normalized_tool,
            source_paths,
            export_dir,
            export_format.as_deref().unwrap_or("ai_toolbox").to_string(),
        )
    })
    .await
    .map_err(|error| format!("Failed to export sessions: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn import_tool_session(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    import_path: String,
) -> Result<(), String> {
    if let Some(agent) = plugin_agent_for_tool(&app, tool.trim()) {
        return Err(plugin_agent_write_error(&agent));
    }
    let session_tool = SessionTool::parse(tool.trim())?;
    let context = resolve_context(&state.db(), session_tool).await?;
    let normalized_tool = session_tool.as_str().to_string();

    crate::host::async_runtime::spawn_blocking(move || {
        import_session_blocking(context, normalized_tool, import_path)
    })
    .await
    .map_err(|error| format!("Failed to import session: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn rename_tool_session(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, SqliteDbState>,
    tool: String,
    source_path: String,
    title: String,
) -> Result<(), String> {
    if let Some(agent) = plugin_agent_for_tool(&app, tool.trim()) {
        return Err(plugin_agent_write_error(&agent));
    }
    let session_tool = SessionTool::parse(tool.trim())?;
    let contexts = resolve_session_contexts(&state.db(), session_tool).await?;

    crate::host::async_runtime::spawn_blocking(move || {
        rename_session_blocking(contexts, tool, source_path, title)
    })
    .await
    .map_err(|error| format!("Failed to rename session: {error}"))?
}

#[derive(Debug, Clone)]
struct SessionWithContext {
    context_index: usize,
    meta: SessionMeta,
}

fn collect_sessions_with_context(
    contexts: &SessionContextSet,
    source_mode: SessionSourceMode,
    force_refresh: bool,
) -> Vec<SessionWithContext> {
    let mut sessions = Vec::new();

    for (context_index, entry) in contexts.entries.iter().enumerate() {
        if !source_mode.accepts(entry.source) {
            continue;
        }

        let scanned_sessions = get_cached_sessions(&entry.context, force_refresh);
        sessions.extend(
            scanned_sessions
                .into_iter()
                .map(|session| SessionWithContext {
                    context_index,
                    meta: annotate_session_source(session, entry),
                }),
        );
    }

    sessions
}

fn collect_recent_sessions_with_context(
    contexts: &SessionContextSet,
    source_mode: SessionSourceMode,
    limit: usize,
) -> Vec<SessionWithContext> {
    let mut sessions = Vec::new();

    for (context_index, entry) in contexts.entries.iter().enumerate() {
        if !source_mode.accepts(entry.source) {
            continue;
        }

        let recent_sessions = scan_recent_sessions(&entry.context, limit);
        sessions.extend(
            recent_sessions
                .into_iter()
                .map(|session| SessionWithContext {
                    context_index,
                    meta: annotate_session_source(session, entry),
                }),
        );
    }

    sessions
}

fn collect_fresh_cached_sessions_with_context(
    contexts: &SessionContextSet,
    source_mode: SessionSourceMode,
) -> Option<Vec<SessionWithContext>> {
    let mut sessions = Vec::new();

    for (context_index, entry) in contexts.entries.iter().enumerate() {
        if !source_mode.accepts(entry.source) {
            continue;
        }

        let cached_sessions = get_fresh_cached_sessions(&entry.context)?;
        sessions.extend(
            cached_sessions
                .into_iter()
                .map(|session| SessionWithContext {
                    context_index,
                    meta: annotate_session_source(session, entry),
                }),
        );
    }

    Some(sessions)
}

fn collect_any_cached_sessions_with_context(
    contexts: &SessionContextSet,
    source_mode: SessionSourceMode,
) -> (Vec<SessionWithContext>, bool, SessionListCacheState) {
    let mut sessions = Vec::new();
    let mut cache_state = SessionListCacheState::Fresh;
    let mut accepted_context_count = 0usize;
    let mut missing_context_count = 0usize;

    for (context_index, entry) in contexts.entries.iter().enumerate() {
        if !source_mode.accepts(entry.source) {
            continue;
        }
        accepted_context_count += 1;

        let Some((cached_sessions, context_cache_state)) = get_any_cached_sessions(&entry.context)
        else {
            missing_context_count += 1;
            continue;
        };
        if context_cache_state == SessionListCacheState::Stale {
            cache_state = SessionListCacheState::Stale;
        }
        sessions.extend(
            cached_sessions
                .into_iter()
                .map(|session| SessionWithContext {
                    context_index,
                    meta: annotate_session_source(session, entry),
                }),
        );
    }

    if accepted_context_count == 0 {
        return (sessions, false, SessionListCacheState::None);
    }

    if missing_context_count > 0 {
        cache_state = SessionListCacheState::Quick;
    }

    (sessions, missing_context_count > 0, cache_state)
}

fn collect_quick_local_sessions_with_context(
    contexts: &SessionContextSet,
    source_mode: SessionSourceMode,
    limit: usize,
) -> Vec<SessionWithContext> {
    let mut sessions = Vec::new();

    for (context_index, entry) in contexts.entries.iter().enumerate() {
        if !source_mode.accepts(entry.source) || entry.source != SessionRuntimeSource::Local {
            continue;
        }

        let recent_sessions = scan_recent_sessions(&entry.context, limit);
        sessions.extend(
            recent_sessions
                .into_iter()
                .map(|session| SessionWithContext {
                    context_index,
                    meta: annotate_session_source(session, entry),
                }),
        );
    }

    sessions
}

fn annotate_session_source(mut session: SessionMeta, entry: &SessionContextEntry) -> SessionMeta {
    session.runtime_source = Some(entry.source.as_str().to_string());
    session.runtime_distro = entry.distro.clone();
    session
}

/// Timestamp the list orders by and the live-artifact pick compares on.
fn session_activity_ts(meta: &SessionMeta) -> i64 {
    meta.last_active_at.or(meta.created_at).unwrap_or(0)
}

/// A session passes a specific time range only when its activity timestamp is
/// inside the bounds. Sessions without any parseable timestamp are excluded
/// from filtered views; they remain visible under `all`.
fn session_activity_in_range(meta: &SessionMeta, bounds: Option<&SessionTimeBounds>) -> bool {
    let Some(bounds) = bounds else {
        return true;
    };
    let ts = session_activity_ts(meta);
    if ts <= 0 {
        return false;
    }
    if let Some(min_ts) = bounds.min_ts {
        if ts < min_ts {
            return false;
        }
    }
    if let Some(max_ts) = bounds.max_ts {
        if ts >= max_ts {
            return false;
        }
    }
    true
}

/// Collapse the artifacts of one logical session into a single row.
///
/// Several runtimes keep one session as more than one on-disk artifact: Codex
/// opens a fresh `rollout-<ts>-<id>.jsonl` on resume while keeping the thread id
/// in `session_meta`, Gemini CLI spreads a session over several
/// `session-<ts>-<first8>.jsonl` chat files, and a copied pi/open-claw session
/// directory can hold a second artifact. The list keys rows on `source_path`, so
/// every artifact used to become its own row — the same session id showed up N
/// times with N different "last active" times.
///
/// Identity is `(runtime context, session id)`: one row per logical session, and
/// the artifact with the greatest activity wins because that is the live one for
/// those layouts. The same id under two runtime contexts (local vs WSL/SSH) stays
/// two rows — those are genuinely different sessions. Ties break on the greater
/// `source_path`, which follows the dated directory/file ordering those layouts
/// use, so the pick stays deterministic.
///
/// Codex overrides the heuristic when its state database is readable: after
/// `thread/revert` a scan cannot tell which of a thread's rollouts is the live
/// one, so the database's selected path is the authority and the heuristic is
/// only the fallback. `authorities` holds that index per context index; a missing
/// entry means "no hint", which is also what an unreadable database yields.
fn collapse_sessions_by_identity(
    sessions: Vec<SessionWithContext>,
    authorities: &HashMap<usize, codex_rollout::CodexStateIndex>,
) -> Vec<SessionWithContext> {
    let mut id_less: Vec<SessionWithContext> = Vec::new();
    let mut groups: HashMap<(usize, String), Vec<SessionWithContext>> = HashMap::new();
    let mut key_order: Vec<(usize, String)> = Vec::new();

    for session in sessions {
        // An absent id is not an identity; merging every id-less session into
        // one row would hide real sessions, so keep them apart.
        if session.meta.session_id.is_empty() {
            id_less.push(session);
            continue;
        }

        let key = (session.context_index, session.meta.session_id.clone());
        if !groups.contains_key(&key) {
            key_order.push(key.clone());
        }
        groups.entry(key).or_default().push(session);
    }

    // Every artifact of one identity has to be known before the winner is picked,
    // because the authority can name any of them, including an older one.
    let mut collapsed: Vec<SessionWithContext> = Vec::with_capacity(groups.len() + id_less.len());
    for key in key_order {
        let Some(artifacts) = groups.remove(&key) else {
            continue;
        };
        if let Some(winner) = pick_session_artifact(artifacts, authorities.get(&key.0), &key.1) {
            collapsed.push(winner);
        }
    }
    // Id-less rows are not part of any identity, so they keep their scanned order.
    collapsed.extend(id_less);
    collapsed
}

/// Load the Codex state database per context that has one.
///
/// Only Codex threads can be ambiguous (a reverted thread owns several rollouts
/// and a scan cannot say which is live), so this is the only tool that consults a
/// database. An absent or unreadable database simply leaves its context out, and
/// every consumer falls back to the scan-based heuristic.
fn codex_authorities(
    contexts: &SessionContextSet,
) -> HashMap<usize, codex_rollout::CodexStateIndex> {
    let mut authorities = HashMap::new();
    for (index, entry) in contexts.entries.iter().enumerate() {
        if let Some(state_index) = codex_authority_for(entry) {
            authorities.insert(index, state_index);
        }
    }
    authorities
}

fn codex_authority_for(entry: &SessionContextEntry) -> Option<codex_rollout::CodexStateIndex> {
    let ToolSessionContext::Codex { codex_home, .. } = &entry.context else {
        return None;
    };
    codex_rollout::CodexStateIndex::load(codex_home.as_deref()?)
}

/// The artifact that represents the requested session's identity.
///
/// A Codex thread can own several rollout files and the one the client holds may
/// be a superseded artifact — a stale detail URL, or a row rendered before a
/// revert moved the thread on. Reading that artifact alone would show one segment
/// of the conversation, so the same authority the list uses picks the artifact
/// whose lineage covers the whole thread. Everything else is returned untouched.
fn canonical_session_meta(entry: &SessionContextEntry, session: SessionMeta) -> SessionMeta {
    if !matches!(entry.context, ToolSessionContext::Codex { .. }) {
        return session;
    }

    let session_id = session.session_id.clone();
    let artifacts: Vec<SessionMeta> = get_cached_sessions(&entry.context, false)
        .into_iter()
        .filter(|candidate| candidate.session_id == session_id)
        .collect();
    if artifacts.len() < 2 {
        return session;
    }

    let candidates: Vec<(String, i64)> = artifacts
        .iter()
        .map(|candidate| {
            (
                candidate.source_path.clone(),
                session_activity_ts(candidate),
            )
        })
        .collect();

    let authority = codex_authority_for(entry);
    let selected =
        codex_rollout::select_canonical_index(authority.as_ref(), &session_id, &candidates);
    match selected.and_then(|position| artifacts.into_iter().nth(position)) {
        Some(canonical) => canonical,
        None => session,
    }
}

/// The one artifact that represents an identity.
///
/// Codex's state database decides when it names one of the artifacts we scanned;
/// otherwise the most recently active artifact wins, with the greater
/// `source_path` breaking ties so the pick stays deterministic.
fn pick_session_artifact(
    artifacts: Vec<SessionWithContext>,
    authority: Option<&codex_rollout::CodexStateIndex>,
    session_id: &str,
) -> Option<SessionWithContext> {
    let candidates: Vec<(String, i64)> = artifacts
        .iter()
        .map(|artifact| {
            (
                artifact.meta.source_path.clone(),
                session_activity_ts(&artifact.meta),
            )
        })
        .collect();

    let selected =
        codex_rollout::select_canonical_index(authority, session_id, &candidates).unwrap_or(0);
    artifacts.into_iter().nth(selected)
}

fn find_session_with_context(
    contexts: &SessionContextSet,
    source_path: &str,
    force_refresh: bool,
) -> Result<(SessionContextEntry, SessionMeta), String> {
    for entry in &contexts.entries {
        if let Some(session) = get_cached_sessions(&entry.context, force_refresh)
            .into_iter()
            .find(|session| {
                matches_session_source(&entry.context, &session.source_path, source_path)
            })
        {
            return Ok((
                entry.clone(),
                annotate_session_source(canonical_session_meta(entry, session), entry),
            ));
        }
    }

    Err("Session not found".to_string())
}

fn build_session_paths_from_contexts(sessions: &[SessionWithContext], limit: usize) -> Vec<String> {
    let metas: Vec<SessionMeta> = sessions
        .iter()
        .map(|session| session.meta.clone())
        .collect();
    build_session_paths(&metas, limit)
}

fn filter_sessions_by_path_with_context(
    sessions: Vec<SessionWithContext>,
    path_filter: &str,
) -> Vec<SessionWithContext> {
    let path_filter_lower = path_filter.to_ascii_lowercase();

    sessions
        .into_iter()
        .filter(|session| {
            session
                .meta
                .project_dir
                .as_deref()
                .map(|value| contains_query(value, &path_filter_lower))
                .unwrap_or(false)
        })
        .collect()
}

fn filter_sessions_by_query_with_context(
    contexts: &SessionContextSet,
    sessions: Vec<SessionWithContext>,
    query: &str,
    include_message_content: bool,
) -> (Vec<SessionWithContext>, bool) {
    let query_lower = query.to_lowercase();
    let exact_session_id_matches: Vec<SessionWithContext> = sessions
        .iter()
        .filter(|session| session_id_exact_matches_query(&session.meta, &query_lower))
        .cloned()
        .collect();
    if !exact_session_id_matches.is_empty() {
        return (exact_session_id_matches, true);
    }

    let filtered_sessions = sessions
        .into_iter()
        .filter(|session| {
            if meta_matches_query(&session.meta, &query_lower) {
                return true;
            }

            if !include_message_content {
                return false;
            }

            contexts
                .entries
                .get(session.context_index)
                .map(|entry| {
                    scan_session_content_for_query(
                        &entry.context,
                        &session.meta.source_path,
                        &query_lower,
                    )
                    .unwrap_or(false)
                })
                .unwrap_or(false)
        })
        .collect();

    (filtered_sessions, false)
}

fn list_sessions_blocking(
    contexts: SessionContextSet,
    source_mode: SessionSourceMode,
    query: Option<String>,
    path_filter: Option<String>,
    page: usize,
    page_size: usize,
    force_refresh: bool,
    load_mode: SessionListLoadMode,
    time_range: SessionTimeRange,
    now_ms: i64,
) -> Result<SessionListPage, String> {
    let use_quick_initial_page = page == 1
        && page_size <= 10
        && query.is_none()
        && path_filter.is_none()
        && time_range == SessionTimeRange::All
        && !force_refresh;
    let (sessions, partial, cache_state, meta_complete) = match load_mode {
        SessionListLoadMode::CacheFirst => {
            let (mut cached_sessions, cache_partial, cache_state) =
                collect_any_cached_sessions_with_context(&contexts, source_mode);
            if cached_sessions.is_empty() && cache_partial {
                cached_sessions =
                    collect_quick_local_sessions_with_context(&contexts, source_mode, page_size);
            }
            (cached_sessions, cache_partial, cache_state, !cache_partial)
        }
        SessionListLoadMode::Full | SessionListLoadMode::Refresh => (
            collect_sessions_with_context(
                &contexts,
                source_mode,
                force_refresh || load_mode == SessionListLoadMode::Refresh,
            ),
            false,
            SessionListCacheState::Fresh,
            true,
        ),
        SessionListLoadMode::Auto => {
            if use_quick_initial_page {
                match collect_fresh_cached_sessions_with_context(&contexts, source_mode) {
                    Some(cached_sessions) => {
                        (cached_sessions, false, SessionListCacheState::Fresh, true)
                    }
                    None => (
                        collect_recent_sessions_with_context(&contexts, source_mode, page_size),
                        true,
                        SessionListCacheState::Quick,
                        false,
                    ),
                }
            } else {
                (
                    collect_sessions_with_context(&contexts, source_mode, force_refresh),
                    false,
                    SessionListCacheState::Fresh,
                    true,
                )
            }
        }
    };
    let include_message_content = query.is_some()
        && matches!(
            load_mode,
            SessionListLoadMode::Auto | SessionListLoadMode::Full | SessionListLoadMode::Refresh
        );

    // One logical session can be several on-disk artifacts; collapse before
    // anything sorts, filters, counts or returns rows, so the count the UI shows
    // matches the rows it renders.
    let mut sessions = collapse_sessions_by_identity(sessions, &codex_authorities(&contexts));

    sessions.sort_by(|left, right| {
        session_activity_ts(&right.meta).cmp(&session_activity_ts(&left.meta))
    });

    // Time filter runs before `available_paths` is derived, so the path
    // dropdown only offers directories that exist in the currently filtered
    // view.
    let time_bounds = time_range.bounds(now_ms);
    let time_filtered_sessions: Vec<SessionWithContext> = sessions
        .into_iter()
        .filter(|session| session_activity_in_range(&session.meta, time_bounds.as_ref()))
        .collect();

    let available_paths =
        build_session_paths_from_contexts(&time_filtered_sessions, DEFAULT_SESSION_PATH_LIMIT);
    let path_filtered_sessions = if let Some(path_filter_text) = path_filter.as_deref() {
        filter_sessions_by_path_with_context(time_filtered_sessions, path_filter_text)
    } else {
        time_filtered_sessions
    };
    let (filtered_sessions, exact_session_id_match) = if let Some(query_text) = query.as_deref() {
        filter_sessions_by_query_with_context(
            &contexts,
            path_filtered_sessions,
            query_text,
            include_message_content,
        )
    } else {
        (path_filtered_sessions, false)
    };
    let message_search_complete =
        query.is_none() || include_message_content || exact_session_id_match;

    let total = filtered_sessions.len();
    let items = filtered_sessions
        .iter()
        .map(|session| session.meta.clone())
        .collect();
    Ok(SessionListPage {
        items,
        page: page as u32,
        page_size: page_size as u32,
        total,
        has_more: false,
        partial,
        cache_state: Some(cache_state.as_str().to_string()),
        meta_complete,
        message_search_complete,
        available_paths: Some(available_paths),
        available_sources: contexts.available_sources,
    })
}

fn get_session_detail_blocking(
    contexts: SessionContextSet,
    source_path: String,
) -> Result<SessionDetail, String> {
    let (entry, meta) = find_session_with_context(&contexts, &source_path, false)?;
    let messages = load_messages(&entry.context, &meta.source_path)?;

    Ok(SessionDetail { meta, messages })
}

fn list_session_subagents_blocking(
    contexts: SessionContextSet,
    source_path: String,
) -> Result<Vec<SessionSubagentMeta>, String> {
    let (entry, meta) = find_session_with_context(&contexts, &source_path, false)?;
    let subagents = list_subagent_sessions(&entry.context, &meta.source_path);
    Ok(subagents)
}

fn get_subagent_session_detail_blocking(
    contexts: SessionContextSet,
    parent_source_path: String,
    subagent_source_path: String,
) -> Result<SessionDetail, String> {
    let (entry, parent) = find_session_with_context(&contexts, &parent_source_path, false)?;
    let subagent = list_subagent_sessions(&entry.context, &parent.source_path)
        .into_iter()
        .find(|item| item.source_path == subagent_source_path)
        .ok_or_else(|| "SubAgent session not found".to_string())?;

    let messages = load_messages(&entry.context, &subagent.source_path)?;
    let meta = SessionMeta {
        provider_id: parent.provider_id,
        session_id: subagent.id.clone(),
        title: Some(subagent.title),
        summary: subagent.summary,
        project_dir: parent.project_dir,
        created_at: subagent.first_message_time,
        last_active_at: subagent.last_message_time,
        source_path: subagent.source_path,
        resume_command: None,
        runtime_source: parent.runtime_source,
        runtime_distro: parent.runtime_distro,
    };

    Ok(SessionDetail { meta, messages })
}

fn list_session_paths_blocking(
    context: ToolSessionContext,
    limit: usize,
    force_refresh: bool,
) -> Result<Vec<String>, String> {
    let sessions = get_cached_sessions(&context, force_refresh);
    Ok(build_session_paths(&sessions, limit))
}

fn delete_session_blocking(
    contexts: SessionContextSet,
    source_path: String,
    cleanup: CodexCleanupOptions,
) -> Result<DeleteToolSessionResult, String> {
    match find_session_with_context(&contexts, &source_path, true) {
        Ok((entry, session)) => {
            let cleanup_requests = if cleanup.is_empty() {
                Vec::new()
            } else {
                codex_scratch::delete_requests(&contexts, std::slice::from_ref(&source_path))
            };

            delete_session_from_meta(&entry.context, &session)?;
            invalidate_cache(&entry.context);

            Ok(DeleteToolSessionResult {
                source_path: session.source_path,
                cleanup: run_codex_cleanup(cleanup_requests, cleanup),
            })
        }
        Err(error) => {
            let mut handled_by_opencode = false;
            for entry in &contexts.entries {
                if let ToolSessionContext::OpenCode { config_path, .. } = &entry.context {
                    open_code::delete_session(&source_path, opencode_reads_v2(config_path))?;
                    invalidate_cache(&entry.context);
                    handled_by_opencode = true;
                }
            }

            if handled_by_opencode {
                Ok(DeleteToolSessionResult {
                    source_path,
                    cleanup: None,
                })
            } else {
                Err(error)
            }
        }
    }
}

/// Run an auxiliary cleanup, reporting it only when it has something to say.
fn run_codex_cleanup(
    requests: Vec<codex_scratch::CodexCleanupRequest>,
    options: CodexCleanupOptions,
) -> Option<CodexCleanupSummary> {
    if options.is_empty() {
        return None;
    }

    let mut summary = CodexCleanupSummary::default();
    codex_scratch::run_cleanup(&requests, options, &mut summary);
    (!summary.is_empty()).then_some(summary)
}

fn matches_session_source(
    context: &ToolSessionContext,
    session_source_path: &str,
    requested_source_path: &str,
) -> bool {
    match context {
        ToolSessionContext::OpenCode { .. } => {
            open_code::same_session_source(session_source_path, requested_source_path)
        }
        _ => session_source_path == requested_source_path,
    }
}

fn session_dedupe_key(context: &ToolSessionContext, source_path: &str) -> String {
    let source_key = match context {
        ToolSessionContext::OpenCode { .. } => open_code::session_source_key(source_path)
            .unwrap_or_else(|_| source_path.to_ascii_lowercase()),
        _ => source_path.to_ascii_lowercase(),
    };

    format!("{}:{}", context.cache_key(), source_key)
}

fn delete_session_from_meta(
    context: &ToolSessionContext,
    session: &SessionMeta,
) -> Result<(), String> {
    match context {
        ToolSessionContext::Antigravity { .. } => {
            antigravity::delete_session(Path::new(&session.source_path))?;
        }
        // App sessions are read-only; never report a silent success.
        ToolSessionContext::AntigravityApp { .. } => {
            return Err("Antigravity App sessions are read-only".to_string());
        }
        ToolSessionContext::Codex { .. } => {
            codex::delete_session(Path::new(&session.source_path))?;
        }
        ToolSessionContext::ClaudeCode { .. } => {
            claude_code::delete_session(Path::new(&session.source_path))?;
        }
        ToolSessionContext::GeminiCli { .. } => {
            gemini_cli::delete_session(Path::new(&session.source_path))?;
        }
        ToolSessionContext::OpenClaw { .. } => {
            open_claw::delete_session(Path::new(&session.source_path))?;
        }
        ToolSessionContext::OpenCode { config_path, .. } => {
            open_code::delete_session(&session.source_path, opencode_reads_v2(config_path))?;
        }
        ToolSessionContext::Pi { .. } => {
            pi::delete_session(Path::new(&session.source_path))?;
        }
        ToolSessionContext::OhMyPi { .. } => {
            oh_my_pi::delete_session(Path::new(&session.source_path))?;
        }
        ToolSessionContext::OmoNative { .. } => {
            oh_my_pi::delete_session(Path::new(&session.source_path))?;
        }
        ToolSessionContext::Grok { sessions_root } => {
            grok::delete_session(sessions_root, Path::new(&session.source_path))?;
        }
        ToolSessionContext::Kimi { sessions_root } => {
            kimi::delete_session(sessions_root, Path::new(&session.source_path))?;
        }
        ToolSessionContext::Hermes { sessions_root } => {
            hermes::delete_session(sessions_root, &session.source_path)?;
        }
        // Claude Desktop deletion is not wired up yet; sessions are read-only.
        ToolSessionContext::ClaudeDesktop { .. } => {}
        // Dsh sessions are artifact directories under its sessions root.
        ToolSessionContext::Dsh { sessions_root } => {
            dsh::delete_session(sessions_root, &session.source_path)?;
        }
        // Both products keep one transcript per session plus a sibling
        // `<sessionId>/` directory for subagent runs.
        ToolSessionContext::WorkbuddyFamily { .. } => {
            workbuddy_family::delete_session(Path::new(&session.source_path))?;
        }
        // Desktop transcripts are plain files; CLI rows are OpenCode v1 sqlite
        // entries, which `open_code` already knows how to remove.
        ToolSessionContext::Zcode { .. } => {
            if session.source_path.starts_with("sqlite:") {
                open_code::delete_session(&session.source_path, false)?;
            } else {
                std::fs::remove_file(&session.source_path)
                    .map_err(|error| format!("Failed to delete ZCode session: {error}"))?;
            }
        }
    }

    Ok(())
}

fn delete_sessions_blocking(
    contexts: SessionContextSet,
    source_paths: Vec<String>,
    cleanup: CodexCleanupOptions,
) -> DeleteToolSessionsResult {
    let mut deleted_count = 0usize;
    let mut failed_items = Vec::new();
    let mut seen_paths = HashSet::new();
    let mut resolved = Vec::new();

    for source_path in source_paths {
        let trimmed_source_path = source_path.trim();
        if trimmed_source_path.is_empty() {
            continue;
        }

        let (entry, session) = match find_session_with_context(&contexts, trimmed_source_path, true)
        {
            Ok(found) => found,
            Err(error) => {
                failed_items.push(DeleteSessionFailure {
                    source_path: trimmed_source_path.to_string(),
                    error,
                });
                continue;
            }
        };

        let dedupe_key = session_dedupe_key(&entry.context, &session.source_path);
        if !seen_paths.insert(dedupe_key) {
            continue;
        }

        resolved.push((trimmed_source_path.to_string(), entry, session));
    }

    // A cleanup target is read from the very rollout that is about to be removed,
    // so it has to be resolved while those rollouts are still there. A session
    // whose deletion then fails needs no special case: its rollout stays on disk,
    // and the cleanup skips any directory a rollout still records.
    let cleanup_requests = if cleanup.is_empty() {
        Vec::new()
    } else {
        let source_paths: Vec<String> = resolved
            .iter()
            .map(|(_, _, session)| session.source_path.clone())
            .collect();
        codex_scratch::delete_requests(&contexts, &source_paths)
    };

    for (source_path, entry, session) in &resolved {
        match delete_session_from_meta(&entry.context, session) {
            Ok(()) => {
                deleted_count += 1;
                invalidate_cache(&entry.context);
            }
            Err(error) => {
                failed_items.push(DeleteSessionFailure {
                    source_path: source_path.clone(),
                    error,
                });
            }
        }
    }

    DeleteToolSessionsResult {
        deleted_count,
        failed_items,
        cleanup: run_codex_cleanup(cleanup_requests, cleanup),
    }
}

fn build_session_paths(sessions: &[SessionMeta], limit: usize) -> Vec<String> {
    let mut paths = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();

    for session in sessions {
        let Some(project_dir) = session.project_dir.as_deref() else {
            continue;
        };
        let normalized = project_dir.trim();
        if normalized.is_empty() {
            continue;
        }

        let dedupe_key = normalized.to_ascii_lowercase();
        if seen_paths.insert(dedupe_key) {
            paths.push(normalized.to_string());
        }

        if paths.len() >= limit {
            break;
        }
    }

    paths
}

fn export_session_blocking(
    contexts: SessionContextSet,
    tool: String,
    source_path: String,
    export_path: String,
    export_format: String,
) -> Result<(), String> {
    let (entry, meta) = find_session_with_context(&contexts, &source_path, false)?;
    export_session_to_path(
        &entry.context,
        &tool,
        &meta,
        &export_format,
        Path::new(&export_path),
    )
}

fn export_sessions_blocking(
    contexts: SessionContextSet,
    tool: String,
    source_paths: Vec<String>,
    export_dir: String,
    export_format: String,
) -> Result<ExportToolSessionsResult, String> {
    let export_dir_ref = Path::new(&export_dir);
    std::fs::create_dir_all(export_dir_ref).map_err(|error| {
        format!(
            "Failed to create export directory {}: {error}",
            export_dir_ref.display()
        )
    })?;

    let mut exported_items = Vec::new();
    let mut failed_items = Vec::new();
    let mut seen_paths = HashSet::new();
    let mut used_file_names = HashSet::new();

    for source_path in source_paths {
        let trimmed_source_path = source_path.trim();
        if trimmed_source_path.is_empty() {
            continue;
        }

        let (entry, session) =
            match find_session_with_context(&contexts, trimmed_source_path, false) {
                Ok(found) => found,
                Err(error) => {
                    failed_items.push(ExportSessionFailure {
                        source_path: trimmed_source_path.to_string(),
                        error,
                    });
                    continue;
                }
            };

        let dedupe_key = session_dedupe_key(&entry.context, &session.source_path);
        if !seen_paths.insert(dedupe_key) {
            continue;
        }

        let result = (|| -> Result<String, String> {
            let file_name = build_unique_export_file_name(
                &session,
                &tool,
                exported_items.len() + 1,
                &mut used_file_names,
                export_file_extension(&tool, &export_format)?,
            );
            let export_path = export_dir_ref.join(file_name);
            export_session_to_path(
                &entry.context,
                &tool,
                &session,
                &export_format,
                &export_path,
            )?;
            Ok(export_path.to_string_lossy().to_string())
        })();

        match result {
            Ok(export_path) => exported_items.push(ExportSessionItem {
                source_path: session.source_path.clone(),
                export_path,
            }),
            Err(error) => failed_items.push(ExportSessionFailure {
                source_path: trimmed_source_path.to_string(),
                error,
            }),
        }
    }

    Ok(ExportToolSessionsResult {
        exported_count: exported_items.len(),
        exported_items,
        failed_items,
    })
}

fn build_exported_session_file(
    context: &ToolSessionContext,
    tool: String,
    session_detail: SessionDetail,
) -> Result<ExportedSessionFile, String> {
    let native_snapshot = build_native_snapshot(
        &session_detail.meta.source_path,
        &session_detail.meta,
        &session_detail.messages,
        context,
    )?;
    Ok(ExportedSessionFile {
        version: EXPORT_SCHEMA_VERSION,
        schema: EXPORT_SCHEMA_NAME.to_string(),
        tool,
        exported_at: Utc::now().to_rfc3339(),
        meta: session_detail.meta,
        normalized_messages: session_detail.messages,
        native_snapshot,
    })
}

fn export_file_extension<'a>(tool: &str, export_format: &'a str) -> Result<&'a str, String> {
    match export_format {
        "ai_toolbox" => Ok("json"),
        "grok_markdown" if tool == "grok" => Ok("md"),
        "grok_native" if tool == "grok" => Ok("json"),
        "grok_markdown" | "grok_native" => {
            Err("Grok-specific export formats are only available for Grok sessions".to_string())
        }
        _ => Err(format!(
            "Unsupported session export format: {export_format}"
        )),
    }
}

fn export_session_to_path(
    context: &ToolSessionContext,
    tool: &str,
    meta: &SessionMeta,
    export_format: &str,
    export_path: &Path,
) -> Result<(), String> {
    export_file_extension(tool, export_format)?;
    match export_format {
        "ai_toolbox" => {
            let messages = load_messages(context, &meta.source_path)?;
            let session_detail = SessionDetail {
                meta: meta.clone(),
                messages,
            };
            let exported_file =
                build_exported_session_file(context, tool.to_string(), session_detail)?;
            write_exported_session_file(&exported_file, export_path)
        }
        "grok_markdown" => match context {
            ToolSessionContext::Grok { sessions_root } => {
                grok::export_markdown(sessions_root, &meta.session_id, export_path)
            }
            _ => Err("Grok Markdown export requires a Grok session context".to_string()),
        },
        "grok_native" => match context {
            ToolSessionContext::Grok { sessions_root } => {
                let payload =
                    grok::export_native_snapshot(sessions_root, Path::new(&meta.source_path))?;
                let exported = json!({
                    "schema": GROK_NATIVE_EXPORT_SCHEMA,
                    "tool": "grok",
                    "sessionId": meta.session_id,
                    "exportedAt": Utc::now().to_rfc3339(),
                    "nativeSnapshot": {
                        "format": SNAPSHOT_FORMAT_GROK,
                        "payload": payload,
                    }
                });
                write_json_value_to_path(&exported, export_path)
            }
            _ => Err("Grok native export requires a Grok session context".to_string()),
        },
        _ => Err(format!(
            "Unsupported session export format: {export_format}"
        )),
    }
}

fn write_json_value_to_path(value: &Value, path: &Path) -> Result<(), String> {
    let serialized = serde_json::to_string_pretty(value)
        .map_err(|error| format!("Failed to serialize session export: {error}"))?;
    if let Some(parent_dir) = path.parent() {
        std::fs::create_dir_all(parent_dir).map_err(|error| {
            format!(
                "Failed to create export directory {}: {error}",
                parent_dir.display()
            )
        })?;
    }
    std::fs::write(path, serialized).map_err(|error| {
        format!(
            "Failed to write exported session file {}: {error}",
            path.display()
        )
    })
}

fn write_exported_session_file(
    exported_file: &ExportedSessionFile,
    export_path_ref: &Path,
) -> Result<(), String> {
    let serialized = serde_json::to_string_pretty(&exported_file)
        .map_err(|error| format!("Failed to serialize session export: {error}"))?;

    if let Some(parent_dir) = export_path_ref.parent() {
        std::fs::create_dir_all(parent_dir).map_err(|error| {
            format!(
                "Failed to create export directory {}: {error}",
                parent_dir.display()
            )
        })?;
    }

    std::fs::write(export_path_ref, serialized).map_err(|error| {
        format!(
            "Failed to write exported session file {}: {error}",
            export_path_ref.display()
        )
    })?;

    Ok(())
}

fn build_unique_export_file_name(
    meta: &SessionMeta,
    tool: &str,
    index: usize,
    used_file_names: &mut HashSet<String>,
    extension: &str,
) -> String {
    let title = meta
        .title
        .as_deref()
        .or(meta.summary.as_deref())
        .map(sanitize_export_file_component)
        .filter(|value| !value.is_empty());
    let session_id = sanitize_export_file_component(&meta.session_id);
    let base_name = match title {
        Some(title) => format!("{index:03}-{tool}-{title}-{session_id}"),
        None => format!("{index:03}-{tool}-{session_id}"),
    };
    let mut file_name = format!("{base_name}.{extension}");
    let mut suffix = 2usize;
    while !used_file_names.insert(file_name.to_ascii_lowercase()) {
        file_name = format!("{base_name}-{suffix}.{extension}");
        suffix += 1;
    }
    file_name
}

fn sanitize_export_file_component(value: &str) -> String {
    let mut sanitized = String::new();
    let mut last_was_separator = false;

    for character in value.chars() {
        let next = if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
            last_was_separator = false;
            Some(character)
        } else if character.is_whitespace()
            || matches!(
                character,
                '.' | '/'
                    | '\\'
                    | ':'
                    | '*'
                    | '?'
                    | '"'
                    | '<'
                    | '>'
                    | '|'
                    | '['
                    | ']'
                    | '('
                    | ')'
                    | '{'
                    | '}'
            )
        {
            if last_was_separator {
                None
            } else {
                last_was_separator = true;
                Some('-')
            }
        } else if character.is_alphanumeric() {
            last_was_separator = false;
            Some(character)
        } else if last_was_separator {
            None
        } else {
            last_was_separator = true;
            Some('-')
        };

        if let Some(character) = next {
            sanitized.push(character);
        }

        if sanitized.len() >= 80 {
            break;
        }
    }

    sanitized.trim_matches('-').to_string()
}

fn import_session_blocking(
    context: ToolSessionContext,
    tool: String,
    import_path: String,
) -> Result<(), String> {
    if tool == "grok" && try_import_grok_native_snapshot(&context, &import_path)? {
        invalidate_cache(&context);
        return Ok(());
    }
    let exported_file = read_exported_session_file(&import_path)?;
    validate_exported_session_file(&exported_file, &tool)?;

    let duplicate_exists = get_cached_sessions(&context, true)
        .into_iter()
        .any(|session| session.session_id == exported_file.meta.session_id);
    if duplicate_exists {
        return Err(format!(
            "Session {} already exists for {}",
            exported_file.meta.session_id, tool
        ));
    }

    match &context {
        ToolSessionContext::Codex { sessions_root, .. } => {
            ensure_snapshot_format(&exported_file.native_snapshot, SNAPSHOT_FORMAT_CODEX)?;
            codex::import_native_snapshot(
                sessions_root,
                &exported_file.meta.session_id,
                &exported_file.native_snapshot.payload,
            )?;
        }
        ToolSessionContext::ClaudeCode { projects_root } => {
            ensure_snapshot_format(&exported_file.native_snapshot, SNAPSHOT_FORMAT_CLAUDE_CODE)?;
            claude_code::import_native_snapshot(
                projects_root,
                &exported_file.meta.session_id,
                &exported_file.native_snapshot.payload,
            )?;
        }
        ToolSessionContext::GeminiCli { tmp_root } => {
            ensure_snapshot_format(&exported_file.native_snapshot, SNAPSHOT_FORMAT_GEMINI_CLI)?;
            gemini_cli::import_native_snapshot(
                tmp_root,
                &exported_file.meta.session_id,
                &exported_file.native_snapshot.payload,
            )?;
        }
        ToolSessionContext::OpenClaw { .. } => {
            ensure_snapshot_format(&exported_file.native_snapshot, SNAPSHOT_FORMAT_OPENCLAW)?;
            if let ToolSessionContext::OpenClaw { agents_root } = &context {
                open_claw::import_native_snapshot(
                    agents_root,
                    &exported_file.meta.session_id,
                    &exported_file.native_snapshot.payload,
                )?;
            }
        }
        ToolSessionContext::OpenCode {
            runtime_location,
            config_path,
            data_root,
            state_root,
            ..
        } => {
            ensure_snapshot_format(&exported_file.native_snapshot, SNAPSHOT_FORMAT_OPENCODE)?;
            open_code::import_native_snapshot(
                &exported_file.native_snapshot.payload,
                Some(&exported_file.meta),
                Some(&exported_file.normalized_messages),
                exported_file.meta.project_dir.as_deref(),
                runtime_location,
                Some(config_path),
                Some(data_root),
                Some(state_root),
            )?;
        }
        ToolSessionContext::Pi { sessions_root } => {
            ensure_snapshot_format(&exported_file.native_snapshot, SNAPSHOT_FORMAT_PI)?;
            pi::import_native_snapshot(
                sessions_root,
                &exported_file.meta.session_id,
                &exported_file.native_snapshot.payload,
            )?;
        }
        ToolSessionContext::OhMyPi { sessions_root } => {
            ensure_snapshot_format(&exported_file.native_snapshot, SNAPSHOT_FORMAT_OMP)?;
            oh_my_pi::import_native_snapshot(
                sessions_root,
                &exported_file.meta.session_id,
                &exported_file.native_snapshot.payload,
            )?;
        }
        ToolSessionContext::OmoNative { sessions_root } => {
            ensure_snapshot_format(&exported_file.native_snapshot, SNAPSHOT_FORMAT_OMP)?;
            oh_my_pi::import_native_snapshot(
                sessions_root,
                &exported_file.meta.session_id,
                &exported_file.native_snapshot.payload,
            )?;
        }
        ToolSessionContext::Grok { sessions_root } => {
            ensure_snapshot_format(&exported_file.native_snapshot, SNAPSHOT_FORMAT_GROK)?;
            grok::import_native_snapshot(
                sessions_root,
                &exported_file.meta.session_id,
                &exported_file.native_snapshot.payload,
            )?;
        }
        ToolSessionContext::Kimi { sessions_root } => {
            ensure_snapshot_format(&exported_file.native_snapshot, SNAPSHOT_FORMAT_KIMI)?;
            kimi::import_native_snapshot(
                sessions_root,
                &exported_file.meta.session_id,
                &exported_file.native_snapshot.payload,
            )?;
        }
        ToolSessionContext::ClaudeDesktop { .. }
        | ToolSessionContext::Antigravity { .. }
        | ToolSessionContext::AntigravityApp { .. }
        | ToolSessionContext::Hermes { .. }
        | ToolSessionContext::Dsh { .. }
        | ToolSessionContext::WorkbuddyFamily { .. }
        | ToolSessionContext::Zcode { .. } => {
            return Err("Session import is not supported for this tool".to_string());
        }
    }

    invalidate_cache(&context);
    Ok(())
}

fn try_import_grok_native_snapshot(
    context: &ToolSessionContext,
    import_path: &str,
) -> Result<bool, String> {
    let data = std::fs::read_to_string(import_path)
        .map_err(|error| format!("Failed to read imported session file {import_path}: {error}"))?;
    let value: Value = serde_json::from_str(&data)
        .map_err(|error| format!("Invalid session export file {import_path}: {error}"))?;
    if value.get("schema").and_then(Value::as_str) != Some(GROK_NATIVE_EXPORT_SCHEMA) {
        return Ok(false);
    }
    let ToolSessionContext::Grok { sessions_root } = context else {
        return Err("Grok native snapshot requires a Grok session context".to_string());
    };
    if value.get("tool").and_then(Value::as_str) != Some("grok") {
        return Err("Invalid Grok native snapshot tool".to_string());
    }
    let session_id = value
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Grok native snapshot is missing sessionId".to_string())?;
    let native_snapshot = value
        .get("nativeSnapshot")
        .ok_or_else(|| "Grok native snapshot payload is missing".to_string())?;
    if native_snapshot.get("format").and_then(Value::as_str) != Some(SNAPSHOT_FORMAT_GROK) {
        return Err("Unexpected Grok native snapshot format".to_string());
    }
    let payload = native_snapshot
        .get("payload")
        .ok_or_else(|| "Grok native snapshot payload is missing".to_string())?;
    grok::import_native_snapshot(sessions_root, session_id, payload)?;
    Ok(true)
}

fn rename_session_blocking(
    contexts: SessionContextSet,
    _tool: String,
    source_path: String,
    title: String,
) -> Result<(), String> {
    let (entry, session) = find_session_with_context(&contexts, &source_path, true)?;
    let context = entry.context;
    match &context {
        ToolSessionContext::Codex { .. } => {
            codex::rename_session(&session.source_path, &title)?;
            invalidate_cache(&context);
            Ok(())
        }
        ToolSessionContext::OpenCode { config_path, .. } => {
            open_code::rename_session(
                &session.source_path,
                &title,
                opencode_reads_v2(config_path),
            )?;
            invalidate_cache(&context);
            Ok(())
        }
        ToolSessionContext::Pi { .. } => {
            pi::rename_session(&session.source_path, &title)?;
            invalidate_cache(&context);
            Ok(())
        }
        ToolSessionContext::OhMyPi { .. } => {
            oh_my_pi::rename_session(&session.source_path, &title)?;
            invalidate_cache(&context);
            Ok(())
        }
        _ => Err("This session tool does not support title editing".to_string()),
    }
}

fn build_native_snapshot(
    source_path: &str,
    meta: &SessionMeta,
    _messages: &[SessionMessage],
    context: &ToolSessionContext,
) -> Result<NativeSnapshot, String> {
    match context {
        ToolSessionContext::Codex { sessions_root, .. } => Ok(NativeSnapshot {
            format: SNAPSHOT_FORMAT_CODEX.to_string(),
            payload: codex::export_native_snapshot(sessions_root, Path::new(source_path))?,
        }),
        ToolSessionContext::ClaudeCode { projects_root } => Ok(NativeSnapshot {
            format: SNAPSHOT_FORMAT_CLAUDE_CODE.to_string(),
            payload: claude_code::export_native_snapshot(projects_root, Path::new(source_path))?,
        }),
        ToolSessionContext::GeminiCli { tmp_root } => Ok(NativeSnapshot {
            format: SNAPSHOT_FORMAT_GEMINI_CLI.to_string(),
            payload: gemini_cli::export_native_snapshot(tmp_root, Path::new(source_path))?,
        }),
        ToolSessionContext::OpenClaw { agents_root } => Ok(NativeSnapshot {
            format: SNAPSHOT_FORMAT_OPENCLAW.to_string(),
            payload: open_claw::export_native_snapshot(agents_root, Path::new(source_path))?,
        }),
        ToolSessionContext::OpenCode {
            runtime_location,
            config_path,
            data_root,
            state_root,
            ..
        } => Ok(NativeSnapshot {
            format: SNAPSHOT_FORMAT_OPENCODE.to_string(),
            payload: open_code::export_native_snapshot(
                &meta.source_path,
                meta,
                _messages,
                runtime_location,
                Some(config_path),
                Some(data_root),
                Some(state_root),
            )?,
        }),
        ToolSessionContext::Pi { sessions_root } => Ok(NativeSnapshot {
            format: SNAPSHOT_FORMAT_PI.to_string(),
            payload: pi::export_native_snapshot(sessions_root, Path::new(source_path))?,
        }),
        ToolSessionContext::OhMyPi { sessions_root } => Ok(NativeSnapshot {
            format: SNAPSHOT_FORMAT_OMP.to_string(),
            payload: oh_my_pi::export_native_snapshot(sessions_root, Path::new(source_path))?,
        }),
        ToolSessionContext::OmoNative { sessions_root } => Ok(NativeSnapshot {
            // 同一 senpi 引擎的 JSONL 快照格式，与 Oh My Pi 完全一致。
            format: SNAPSHOT_FORMAT_OMP.to_string(),
            payload: oh_my_pi::export_native_snapshot(sessions_root, Path::new(source_path))?,
        }),
        ToolSessionContext::Grok { sessions_root } => Ok(NativeSnapshot {
            format: SNAPSHOT_FORMAT_GROK.to_string(),
            payload: grok::export_native_snapshot(sessions_root, Path::new(source_path))?,
        }),
        ToolSessionContext::Kimi { sessions_root } => Ok(NativeSnapshot {
            format: SNAPSHOT_FORMAT_KIMI.to_string(),
            payload: kimi::export_native_snapshot(sessions_root, Path::new(source_path))?,
        }),
        ToolSessionContext::ClaudeDesktop { .. }
        | ToolSessionContext::Antigravity { .. }
        | ToolSessionContext::AntigravityApp { .. }
        | ToolSessionContext::Hermes { .. }
        | ToolSessionContext::Dsh { .. }
        | ToolSessionContext::WorkbuddyFamily { .. }
        | ToolSessionContext::Zcode { .. } => {
            Err("Session export is not supported for this tool".to_string())
        }
    }
}

fn read_exported_session_file(import_path: &str) -> Result<ExportedSessionFile, String> {
    let import_path_ref = Path::new(import_path);
    let data = std::fs::read_to_string(import_path_ref).map_err(|error| {
        format!(
            "Failed to read imported session file {}: {error}",
            import_path_ref.display()
        )
    })?;

    serde_json::from_str::<ExportedSessionFile>(&data).map_err(|error| {
        format!(
            "Invalid session export file {}: {error}",
            import_path_ref.display()
        )
    })
}

fn validate_exported_session_file(
    exported_file: &ExportedSessionFile,
    tool: &str,
) -> Result<(), String> {
    if exported_file.version != EXPORT_SCHEMA_VERSION {
        return Err(format!(
            "Unsupported session export version: {}",
            exported_file.version
        ));
    }

    if exported_file.schema.trim() != EXPORT_SCHEMA_NAME {
        return Err(format!(
            "Unsupported session export schema: {}",
            exported_file.schema
        ));
    }

    let exported_tool = SessionTool::parse(exported_file.tool.trim())?
        .as_str()
        .to_string();

    if exported_tool != tool {
        return Err(format!(
            "Session export belongs to {}, but current tool is {}",
            exported_tool, tool
        ));
    }

    if exported_file.meta.session_id.trim().is_empty() {
        return Err("Session export is missing sessionId".to_string());
    }

    Ok(())
}

fn ensure_snapshot_format(snapshot: &NativeSnapshot, expected: &str) -> Result<(), String> {
    if snapshot.format == expected {
        return Ok(());
    }

    Err(format!(
        "Unexpected native snapshot format: expected {}, got {}",
        expected, snapshot.format
    ))
}

fn scan_sessions(context: &ToolSessionContext) -> Vec<SessionMeta> {
    let mut sessions = match context {
        ToolSessionContext::Antigravity { cli_root } => antigravity::scan_sessions(cli_root),
        ToolSessionContext::AntigravityApp { db_path } => antigravity_app::scan_sessions(db_path),
        ToolSessionContext::Codex { sessions_root, .. } => codex::scan_sessions(sessions_root),
        ToolSessionContext::ClaudeCode { projects_root } => {
            claude_code::scan_sessions(projects_root)
        }
        ToolSessionContext::GeminiCli { tmp_root } => gemini_cli::scan_sessions(tmp_root),
        ToolSessionContext::OpenClaw { agents_root } => open_claw::scan_sessions(agents_root),
        ToolSessionContext::OpenCode {
            config_path,
            data_root,
            sqlite_db_path,
            ..
        } => open_code::scan_sessions(data_root, sqlite_db_path, opencode_reads_v2(config_path)),
        ToolSessionContext::Pi { sessions_root } => pi::scan_sessions(sessions_root),
        ToolSessionContext::OhMyPi { sessions_root } => oh_my_pi::scan_sessions(sessions_root),
        ToolSessionContext::OmoNative { sessions_root } => {
            oh_my_pi::scan_sessions_for(sessions_root, oh_my_pi::OMO_NATIVE_IDENTITY)
        }
        ToolSessionContext::Grok { sessions_root } => grok::scan_sessions(sessions_root),
        ToolSessionContext::Kimi { sessions_root } => kimi::scan_sessions(sessions_root),
        ToolSessionContext::Hermes { sessions_root } => hermes::scan_sessions(sessions_root),
        ToolSessionContext::Dsh { sessions_root } => dsh::scan_sessions(sessions_root),
        ToolSessionContext::WorkbuddyFamily {
            projects_root,
            product,
        } => workbuddy_family::scan_sessions(projects_root, *product),
        ToolSessionContext::ClaudeDesktop { sessions_root } => {
            claude_desktop::scan_sessions(sessions_root)
        }
        ToolSessionContext::Zcode {
            sqlite_db_path,
            desktop_sessions_root,
            ..
        } => {
            // The CLI database is OpenCode v1 shaped, so its reader is reused;
            // desktop transcripts come from our own parser.
            let mut merged =
                open_code::scan_sessions(desktop_sessions_root, sqlite_db_path, false);
            let known: std::collections::HashSet<String> = merged
                .iter()
                .map(|session| session.session_id.clone())
                .collect();
            for session in zcode::scan_desktop_sessions(desktop_sessions_root) {
                if !known.contains(&session.session_id) {
                    merged.push(session);
                }
            }
            merged
        }
    };

    sessions.sort_by(|left, right| {
        let left_ts = left.last_active_at.or(left.created_at).unwrap_or(0);
        let right_ts = right.last_active_at.or(right.created_at).unwrap_or(0);
        right_ts.cmp(&left_ts)
    });
    sessions
}

fn scan_recent_sessions(context: &ToolSessionContext, limit: usize) -> Vec<SessionMeta> {
    let mut sessions = match context {
        ToolSessionContext::Antigravity { cli_root } => {
            antigravity::scan_recent_sessions(cli_root, limit)
        }
        ToolSessionContext::AntigravityApp { db_path } => {
            antigravity_app::scan_recent_sessions(db_path, limit)
        }
        ToolSessionContext::Codex { sessions_root, .. } => {
            codex::scan_recent_sessions(sessions_root, limit)
        }
        ToolSessionContext::ClaudeCode { projects_root } => {
            claude_code::scan_recent_sessions(projects_root, limit)
        }
        ToolSessionContext::GeminiCli { tmp_root } => {
            gemini_cli::scan_recent_sessions(tmp_root, limit)
        }
        ToolSessionContext::OpenClaw { agents_root } => {
            open_claw::scan_recent_sessions(agents_root, limit)
        }
        ToolSessionContext::OpenCode {
            config_path,
            data_root,
            sqlite_db_path,
            ..
        } => open_code::scan_recent_sessions(
            data_root,
            sqlite_db_path,
            limit,
            opencode_reads_v2(config_path),
        ),
        ToolSessionContext::Pi { sessions_root } => pi::scan_recent_sessions(sessions_root, limit),
        ToolSessionContext::OhMyPi { sessions_root } => {
            oh_my_pi::scan_recent_sessions(sessions_root, limit)
        }
        ToolSessionContext::OmoNative { sessions_root } => {
            oh_my_pi::scan_recent_sessions_for(sessions_root, limit, oh_my_pi::OMO_NATIVE_IDENTITY)
        }
        ToolSessionContext::Grok { sessions_root } => {
            grok::scan_recent_sessions(sessions_root, limit)
        }
        ToolSessionContext::Kimi { sessions_root } => {
            kimi::scan_recent_sessions(sessions_root, limit)
        }
        ToolSessionContext::Hermes { sessions_root } => {
            hermes::scan_recent_sessions(sessions_root, limit)
        }
        ToolSessionContext::Dsh { sessions_root } => {
            dsh::scan_recent_sessions(sessions_root, limit)
        }
        ToolSessionContext::WorkbuddyFamily {
            projects_root,
            product,
        } => workbuddy_family::scan_recent_sessions(projects_root, limit, *product),
        ToolSessionContext::ClaudeDesktop { sessions_root } => {
            claude_desktop::scan_recent_sessions(sessions_root, limit)
        }
        ToolSessionContext::Zcode {
            sqlite_db_path,
            desktop_sessions_root,
            ..
        } => {
            let mut merged = open_code::scan_recent_sessions(
                desktop_sessions_root,
                sqlite_db_path,
                limit,
                false,
            );
            let known: std::collections::HashSet<String> = merged
                .iter()
                .map(|session| session.session_id.clone())
                .collect();
            for session in zcode::scan_desktop_sessions(desktop_sessions_root) {
                if !known.contains(&session.session_id) {
                    merged.push(session);
                }
            }
            merged
        }
    };

    sessions.sort_by(|left, right| {
        let left_ts = left.last_active_at.or(left.created_at).unwrap_or(0);
        let right_ts = right.last_active_at.or(right.created_at).unwrap_or(0);
        right_ts.cmp(&left_ts)
    });
    sessions.truncate(limit);
    sessions
}

fn load_messages(
    context: &ToolSessionContext,
    source_path: &str,
) -> Result<Vec<SessionMessage>, String> {
    match context {
        ToolSessionContext::Antigravity { .. } => {
            antigravity::load_messages(Path::new(source_path))
        }
        ToolSessionContext::AntigravityApp { db_path } => {
            antigravity_app::load_messages(db_path, source_path)
        }
        ToolSessionContext::Codex { .. } => codex::load_messages(Path::new(source_path)),
        ToolSessionContext::ClaudeCode { .. } => claude_code::load_messages(Path::new(source_path)),
        ToolSessionContext::GeminiCli { .. } => gemini_cli::load_messages(Path::new(source_path)),
        ToolSessionContext::OpenClaw { .. } => open_claw::load_messages(Path::new(source_path)),
        ToolSessionContext::OpenCode { config_path, .. } => {
            open_code::load_messages(source_path, opencode_reads_v2(config_path))
        }
        ToolSessionContext::Pi { .. } => pi::load_messages(Path::new(source_path)),
        ToolSessionContext::OhMyPi { .. } => oh_my_pi::load_messages(Path::new(source_path)),
        ToolSessionContext::OmoNative { .. } => {
            oh_my_pi::load_messages_for(Path::new(source_path), oh_my_pi::OMO_NATIVE_IDENTITY)
        }
        ToolSessionContext::Grok { .. } => grok::load_messages(Path::new(source_path)),
        ToolSessionContext::Kimi { .. } => kimi::load_messages(Path::new(source_path)),
        ToolSessionContext::Hermes { .. } => hermes::load_messages(source_path),
        ToolSessionContext::Dsh { .. } => dsh::load_messages(source_path),
        ToolSessionContext::WorkbuddyFamily { product, .. } => {
            workbuddy_family::load_messages(Path::new(source_path), *product)
        }
        ToolSessionContext::ClaudeDesktop { .. } => {
            claude_desktop::load_messages(Path::new(source_path))
        }
        // Desktop transcripts are self-contained JSON; CLI rows are OpenCode v1
        // sqlite entries keyed by a `sqlite:` source reference.
        ToolSessionContext::Zcode { .. } => {
            if source_path.starts_with("sqlite:") {
                open_code::load_messages(source_path, false)
            } else {
                zcode::load_desktop_messages(source_path)
            }
        }
    }
}

fn list_subagent_sessions(
    context: &ToolSessionContext,
    source_path: &str,
) -> Vec<SessionSubagentMeta> {
    match context {
        ToolSessionContext::ClaudeCode { .. } => {
            claude_code::list_subagent_sessions(Path::new(source_path))
        }
        ToolSessionContext::GeminiCli { .. } => {
            gemini_cli::list_subagent_sessions(Path::new(source_path))
        }
        ToolSessionContext::WorkbuddyFamily { .. } => {
            workbuddy_family::list_subagent_sessions(Path::new(source_path))
        }
        ToolSessionContext::Antigravity { .. } => {
            antigravity::list_subagent_sessions(Path::new(source_path))
        }
        ToolSessionContext::AntigravityApp { .. }
        | ToolSessionContext::Codex { .. }
        | ToolSessionContext::OpenClaw { .. }
        | ToolSessionContext::OpenCode { .. }
        | ToolSessionContext::Pi { .. }
        | ToolSessionContext::OhMyPi { .. }
        | ToolSessionContext::OmoNative { .. }
        | ToolSessionContext::Grok { .. }
        | ToolSessionContext::Kimi { .. }
        | ToolSessionContext::ClaudeDesktop { .. }
        | ToolSessionContext::Hermes { .. }
        | ToolSessionContext::Dsh { .. }
        | ToolSessionContext::Zcode { .. } => Vec::new(),
    }
}

fn get_cached_sessions(context: &ToolSessionContext, force_refresh: bool) -> Vec<SessionMeta> {
    let cache_key = context.cache_key();

    if let Ok(mut cache) = SESSION_LIST_CACHE.lock() {
        if force_refresh {
            cache.remove(&cache_key);
        } else if let Some(entry) = cache.get(&cache_key) {
            if entry.created_at.elapsed() <= SESSION_CACHE_TTL {
                return entry.sessions.clone();
            }

            cache.remove(&cache_key);
        }
    }

    let sessions = scan_sessions(context);

    if let Ok(mut cache) = SESSION_LIST_CACHE.lock() {
        if cache.len() >= MAX_SESSION_CACHE_ENTRIES {
            let oldest_key = cache
                .iter()
                .min_by_key(|(_, entry)| entry.created_at)
                .map(|(key, _)| key.clone());
            if let Some(oldest_key) = oldest_key {
                cache.remove(&oldest_key);
            }
        }

        cache.insert(
            cache_key,
            SessionCacheEntry {
                created_at: Instant::now(),
                sessions: sessions.clone(),
            },
        );
    }

    sessions
}

fn get_fresh_cached_sessions(context: &ToolSessionContext) -> Option<Vec<SessionMeta>> {
    let cache_key = context.cache_key();

    let Ok(cache) = SESSION_LIST_CACHE.lock() else {
        return None;
    };

    if let Some(entry) = cache.get(&cache_key) {
        if entry.created_at.elapsed() <= SESSION_CACHE_TTL {
            return Some(entry.sessions.clone());
        }
    }

    None
}

fn get_any_cached_sessions(
    context: &ToolSessionContext,
) -> Option<(Vec<SessionMeta>, SessionListCacheState)> {
    let cache_key = context.cache_key();

    let Ok(cache) = SESSION_LIST_CACHE.lock() else {
        return None;
    };

    let entry = cache.get(&cache_key)?;
    let cache_state = if entry.created_at.elapsed() <= SESSION_CACHE_TTL {
        SessionListCacheState::Fresh
    } else {
        SessionListCacheState::Stale
    };

    Some((entry.sessions.clone(), cache_state))
}

fn invalidate_cache(context: &ToolSessionContext) {
    let cache_key = context.cache_key();
    if let Ok(mut cache) = SESSION_LIST_CACHE.lock() {
        cache.remove(&cache_key);
    }
}

fn scan_session_content_for_query(
    context: &ToolSessionContext,
    source_path: &str,
    query_lower: &str,
) -> Result<bool, String> {
    match context {
        ToolSessionContext::Antigravity { .. } => {
            antigravity::scan_messages_for_query(Path::new(source_path), query_lower)
        }
        ToolSessionContext::AntigravityApp { db_path } => {
            antigravity_app::scan_messages_for_query(db_path, source_path, query_lower)
        }
        ToolSessionContext::Codex { .. } => {
            codex::scan_messages_for_query(Path::new(source_path), query_lower)
        }
        ToolSessionContext::ClaudeCode { .. } => {
            claude_code::scan_messages_for_query(Path::new(source_path), query_lower)
        }
        ToolSessionContext::GeminiCli { .. } => {
            gemini_cli::scan_messages_for_query(Path::new(source_path), query_lower)
        }
        ToolSessionContext::OpenClaw { .. } => {
            open_claw::scan_messages_for_query(Path::new(source_path), query_lower)
        }
        ToolSessionContext::OpenCode { config_path, .. } => open_code::scan_messages_for_query(
            source_path,
            query_lower,
            opencode_reads_v2(config_path),
        ),
        ToolSessionContext::Pi { .. } => {
            pi::scan_messages_for_query(Path::new(source_path), query_lower)
        }
        ToolSessionContext::OhMyPi { .. } => {
            oh_my_pi::scan_messages_for_query(Path::new(source_path), query_lower)
        }
        ToolSessionContext::OmoNative { .. } => {
            oh_my_pi::scan_messages_for_query(Path::new(source_path), query_lower)
        }
        ToolSessionContext::Grok { .. } => {
            grok::scan_messages_for_query(Path::new(source_path), query_lower)
        }
        ToolSessionContext::Kimi { .. } => {
            kimi::scan_messages_for_query(Path::new(source_path), query_lower)
        }
        ToolSessionContext::Hermes { .. } => {
            hermes::scan_messages_for_query(source_path, query_lower)
        }
        ToolSessionContext::Dsh { .. } => dsh::scan_messages_for_query(source_path, query_lower),
        ToolSessionContext::WorkbuddyFamily { .. } => {
            workbuddy_family::scan_messages_for_query(Path::new(source_path), query_lower)
        }
        ToolSessionContext::ClaudeDesktop { .. } => Ok(false),
        ToolSessionContext::Zcode { .. } => {
            if source_path.starts_with("sqlite:") {
                open_code::scan_messages_for_query(source_path, query_lower, false)
            } else {
                let messages = zcode::load_desktop_messages(source_path)?;
                Ok(messages
                    .iter()
                    .any(|message| contains_query(&message.content, query_lower)))
            }
        }
    }
}

fn meta_matches_query(session: &SessionMeta, query_lower: &str) -> bool {
    contains_query(&session.session_id, query_lower)
        || contains_query(&session.source_path, query_lower)
        || session
            .title
            .as_deref()
            .map(|value| contains_query(value, query_lower))
            .unwrap_or(false)
        || session
            .summary
            .as_deref()
            .map(|value| contains_query(value, query_lower))
            .unwrap_or(false)
        || session
            .project_dir
            .as_deref()
            .map(|value| contains_query(value, query_lower))
            .unwrap_or(false)
        || session
            .runtime_source
            .as_deref()
            .map(|value| contains_query(value, query_lower))
            .unwrap_or(false)
        || session
            .runtime_distro
            .as_deref()
            .map(|value| contains_query(value, query_lower))
            .unwrap_or(false)
}

fn session_id_exact_matches_query(session: &SessionMeta, query_lower: &str) -> bool {
    session.session_id.to_lowercase() == query_lower
}

fn contains_query(value: &str, query_lower: &str) -> bool {
    value.to_lowercase().contains(query_lower)
}

fn normalize_query(query: Option<String>) -> Option<String> {
    query
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

async fn resolve_session_contexts(
    db: &crate::db::SqliteDbState,
    tool: SessionTool,
) -> Result<SessionContextSet, String> {
    let primary_context = resolve_context(db, tool).await?;
    let primary_entry = session_context_entry(primary_context);

    let mut entries = vec![primary_entry.clone()];

    if primary_entry.source == SessionRuntimeSource::Local {
        if let Some(wsl_entry) = resolve_wsl_sync_session_context(db, tool).await {
            entries.push(wsl_entry);
        }
    }

    Ok(session_context_set(entries))
}

fn session_context_entry(context: ToolSessionContext) -> SessionContextEntry {
    if let Some(wsl) = context_wsl_info(&context) {
        return SessionContextEntry {
            context,
            source: SessionRuntimeSource::Wsl,
            distro: Some(wsl.distro),
        };
    }

    SessionContextEntry {
        context,
        source: SessionRuntimeSource::Local,
        distro: None,
    }
}

fn context_wsl_info(context: &ToolSessionContext) -> Option<WslLocationInfo> {
    match context {
        ToolSessionContext::Antigravity { cli_root } => path_wsl_info(cli_root),
        ToolSessionContext::AntigravityApp { db_path } => path_wsl_info(db_path),
        ToolSessionContext::Codex { sessions_root, .. } => path_wsl_info(sessions_root),
        ToolSessionContext::ClaudeCode { projects_root } => path_wsl_info(projects_root),
        ToolSessionContext::GeminiCli { tmp_root } => path_wsl_info(tmp_root),
        ToolSessionContext::OpenClaw { agents_root } => path_wsl_info(agents_root),
        ToolSessionContext::OpenCode {
            runtime_location, ..
        } => runtime_location
            .wsl
            .clone()
            .or_else(|| path_wsl_info(&runtime_location.host_path)),
        ToolSessionContext::Pi { sessions_root } => path_wsl_info(sessions_root),
        ToolSessionContext::OhMyPi { sessions_root } => path_wsl_info(sessions_root),
        ToolSessionContext::OmoNative { sessions_root } => path_wsl_info(sessions_root),
        ToolSessionContext::Grok { sessions_root } => path_wsl_info(sessions_root),
        ToolSessionContext::Kimi { sessions_root } => path_wsl_info(sessions_root),
        ToolSessionContext::ClaudeDesktop { sessions_root } => path_wsl_info(sessions_root),
        ToolSessionContext::Hermes { sessions_root } => path_wsl_info(sessions_root),
        ToolSessionContext::Dsh { sessions_root } => path_wsl_info(sessions_root),
        ToolSessionContext::WorkbuddyFamily { projects_root, .. } => {
            path_wsl_info(projects_root)
        }
        ToolSessionContext::Zcode { data_root, .. } => path_wsl_info(data_root),
    }
}

fn path_wsl_info(path: &Path) -> Option<WslLocationInfo> {
    path.to_str()
        .and_then(crate::coding::runtime_location::parse_wsl_unc_path)
}

async fn resolve_wsl_sync_session_context(
    db: &crate::db::SqliteDbState,
    tool: SessionTool,
) -> Option<SessionContextEntry> {
    let distro = enabled_wsl_distro(db)?;
    let linux_home = crate::coding::wsl::get_wsl_user_home(&distro).ok()?;
    let context = build_default_wsl_session_context(tool, &distro, &linux_home)?;

    Some(SessionContextEntry {
        context,
        source: SessionRuntimeSource::Wsl,
        distro: Some(distro),
    })
}

fn enabled_wsl_distro(db: &crate::db::SqliteDbState) -> Option<String> {
    let config = db
        .with_conn(|conn| db_get(conn, DbTable::SyncEntity(SyncEntityKind::WslConfig), "config"))
        .ok()??;

    if config.get("enabled").and_then(Value::as_bool) != Some(true) {
        return None;
    }

    let configured_distro = config
        .get("distro")
        .and_then(Value::as_str)
        .unwrap_or_default();

    crate::coding::wsl::get_effective_distro(configured_distro).ok()
}

fn build_default_wsl_session_context(
    tool: SessionTool,
    distro: &str,
    linux_home: &str,
) -> Option<ToolSessionContext> {
    let linux_user_root = Some(linux_home.to_string());

    match tool {
        SessionTool::Antigravity => Some(ToolSessionContext::Antigravity {
            cli_root: wsl_home_path(distro, linux_home, ".gemini/antigravity-cli"),
        }),
        // The desktop App only runs locally, so it has no WSL store.
        SessionTool::AntigravityApp => None,
        SessionTool::Codex => {
            let sessions_root = wsl_home_path(distro, linux_home, ".codex/sessions");
            Some(ToolSessionContext::Codex {
                codex_home: sessions_root.parent().map(Path::to_path_buf),
                sessions_root,
            })
        }
        SessionTool::ClaudeCode => Some(ToolSessionContext::ClaudeCode {
            projects_root: wsl_home_path(distro, linux_home, ".claude/projects"),
        }),
        SessionTool::GeminiCli => Some(ToolSessionContext::GeminiCli {
            tmp_root: wsl_home_path(distro, linux_home, ".gemini/tmp"),
        }),
        SessionTool::OpenClaw => Some(ToolSessionContext::OpenClaw {
            agents_root: wsl_home_path(distro, linux_home, ".openclaw/agents"),
        }),
        SessionTool::OpenCode => {
            let config_linux_path = linux_join(linux_home, ".config/opencode/opencode.jsonc");
            let data_linux_path = linux_join(linux_home, ".local/share/opencode");
            let state_linux_path = linux_join(linux_home, ".local/state/opencode");
            let config_path = build_windows_unc_path(distro, &config_linux_path);
            let data_root = build_windows_unc_path(distro, &data_linux_path);
            let state_root = build_windows_unc_path(distro, &state_linux_path);
            Some(ToolSessionContext::OpenCode {
                runtime_location: RuntimeLocationInfo {
                    mode: RuntimeLocationMode::WslDirect,
                    source: "wsl_sync".to_string(),
                    host_path: config_path.clone(),
                    wsl: Some(WslLocationInfo {
                        distro: distro.to_string(),
                        linux_path: config_linux_path,
                        linux_user_root,
                    }),
                },
                config_path,
                sqlite_db_path: data_root.join("opencode.db"),
                data_root,
                state_root,
            })
        }
        SessionTool::Pi => Some(ToolSessionContext::Pi {
            sessions_root: wsl_home_path(distro, linux_home, ".pi/agent/sessions"),
        }),
        SessionTool::OhMyPi => Some(ToolSessionContext::OhMyPi {
            sessions_root: wsl_home_path(distro, linux_home, ".omp/agent/sessions"),
        }),
        SessionTool::OmoNative => Some(ToolSessionContext::OmoNative {
            sessions_root: wsl_home_path(distro, linux_home, ".omo/agent/sessions"),
        }),
        SessionTool::Grok => Some(ToolSessionContext::Grok {
            sessions_root: wsl_home_path(distro, linux_home, ".grok/sessions"),
        }),
        SessionTool::Kimi => Some(ToolSessionContext::Kimi {
            sessions_root: wsl_home_path(distro, linux_home, ".kimi-code/sessions"),
        }),
        // Claude Desktop GUI / Hermes have no WSL session dirs; keep minimal empty scans.
        SessionTool::ClaudeDesktop => Some(ToolSessionContext::ClaudeDesktop {
            sessions_root: wsl_home_path(distro, linux_home, ".claude/desktop"),
        }),
        SessionTool::Hermes => Some(ToolSessionContext::Hermes {
            // Hermes session root is its config directory (holds state.db + sessions/).
            sessions_root: wsl_home_path(distro, linux_home, ".hermes"),
        }),
        SessionTool::Dsh => Some(ToolSessionContext::Dsh {
            sessions_root: wsl_home_path(distro, linux_home, ".dsh/sessions"),
        }),
        SessionTool::Workbuddy => Some(ToolSessionContext::WorkbuddyFamily {
            projects_root: wsl_home_path(distro, linux_home, ".workbuddy/projects"),
            product: workbuddy_family::FamilyProduct::Workbuddy,
        }),
        SessionTool::Codebuddy => Some(ToolSessionContext::WorkbuddyFamily {
            projects_root: wsl_home_path(distro, linux_home, ".codebuddy/projects"),
            product: workbuddy_family::FamilyProduct::Codebuddy,
        }),
        SessionTool::Zcode => {
            let data_root = wsl_home_path(distro, linux_home, ".zcode");
            Some(ToolSessionContext::Zcode {
                sqlite_db_path: data_root.join("cli/db/db.sqlite"),
                desktop_sessions_root: data_root.join("v2/sessions"),
                data_root,
            })
        }
    }
}

fn linux_join(root: &str, suffix: &str) -> String {
    format!(
        "{}/{}",
        root.trim_end_matches('/'),
        suffix.trim_start_matches('/')
    )
}

fn wsl_home_path(distro: &str, linux_home: &str, suffix: &str) -> PathBuf {
    build_windows_unc_path(distro, &linux_join(linux_home, suffix))
}

fn build_available_sources(entries: &[SessionContextEntry]) -> Vec<SessionSourceOption> {
    let mut sources = Vec::new();
    let mut seen = HashSet::new();

    for source in [SessionRuntimeSource::Local, SessionRuntimeSource::Wsl] {
        let Some(entry) = entries.iter().find(|entry| entry.source == source) else {
            continue;
        };

        if seen.insert(source.as_str()) {
            sources.push(SessionSourceOption {
                source: source.as_str().to_string(),
                distro: entry.distro.clone(),
            });
        }
    }

    sources
}

fn session_context_set(entries: Vec<SessionContextEntry>) -> SessionContextSet {
    let available_sources = build_available_sources(&entries);
    SessionContextSet {
        entries,
        available_sources,
    }
}

#[cfg(test)]
fn single_context_set(context: ToolSessionContext) -> SessionContextSet {
    session_context_set(vec![session_context_entry(context)])
}

async fn resolve_context(
    db: &crate::db::SqliteDbState,
    tool: SessionTool,
) -> Result<ToolSessionContext, String> {
    match tool {
        SessionTool::Antigravity => {
            let runtime_location = get_antigravity_runtime_location_async(db).await?;
            Ok(ToolSessionContext::Antigravity {
                cli_root: runtime_location.host_path,
            })
        }
        SessionTool::AntigravityApp => {
            // The App always keeps its conversation index under the local home.
            let db_path = get_home_dir()?
                .join(".gemini")
                .join("antigravity")
                .join("conversation_summaries.db");
            Ok(ToolSessionContext::AntigravityApp { db_path })
        }
        SessionTool::Codex => {
            let runtime_location = get_codex_runtime_location_async(db).await?;
            Ok(ToolSessionContext::Codex {
                sessions_root: runtime_location.host_path.join("sessions"),
                // `runtime_location.host_path` is the Codex home; its state
                // database sits next to `sessions/`.
                codex_home: Some(runtime_location.host_path),
            })
        }
        SessionTool::ClaudeCode => {
            let runtime_location = get_claude_runtime_location_async(db).await?;
            Ok(ToolSessionContext::ClaudeCode {
                projects_root: runtime_location.host_path.join("projects"),
            })
        }
        SessionTool::GeminiCli => {
            let runtime_location = get_gemini_cli_runtime_location_async(db).await?;
            Ok(ToolSessionContext::GeminiCli {
                tmp_root: runtime_location.host_path.join("tmp"),
            })
        }
        SessionTool::OpenClaw => {
            let runtime_location = get_openclaw_runtime_location_async(db).await?;
            let config_dir = runtime_location
                .host_path
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| "Failed to determine OpenClaw config directory".to_string())?;
            Ok(ToolSessionContext::OpenClaw {
                agents_root: config_dir.join("agents"),
            })
        }
        SessionTool::OpenCode => {
            let runtime_location = get_opencode_runtime_location_async(db).await?;
            let data_root = resolve_opencode_data_root(&runtime_location)?;
            let state_root = resolve_opencode_state_root(&runtime_location)?;
            Ok(ToolSessionContext::OpenCode {
                runtime_location: runtime_location.clone(),
                config_path: runtime_location.host_path,
                sqlite_db_path: data_root.join("opencode.db"),
                data_root,
                state_root,
            })
        }
        SessionTool::Pi => {
            let runtime_location = get_pi_runtime_location_async(db).await?;
            let sessions_root = resolve_pi_sessions_root(&runtime_location)?;
            Ok(ToolSessionContext::Pi { sessions_root })
        }
        SessionTool::OhMyPi => {
            let runtime_location = get_oh_my_pi_runtime_location_async(db).await?;
            Ok(ToolSessionContext::OhMyPi {
                sessions_root: runtime_location.host_path.join("sessions"),
            })
        }
        SessionTool::OmoNative => {
            let runtime_location = get_omo_native_runtime_location_async(db).await?;
            Ok(ToolSessionContext::OmoNative {
                sessions_root: runtime_location.host_path.join("sessions"),
            })
        }
        SessionTool::Grok => {
            let runtime_location = get_grok_runtime_location_async(db).await?;
            Ok(ToolSessionContext::Grok {
                sessions_root: runtime_location.host_path.join("sessions"),
            })
        }
        SessionTool::Kimi => {
            let runtime_location = get_kimi_runtime_location_async(db).await?;
            Ok(ToolSessionContext::Kimi {
                sessions_root: runtime_location.host_path.join("sessions"),
            })
        }
        SessionTool::ClaudeDesktop => {
            // Claude Desktop (3P/local-agent mode) persists sessions under
            // `<Claude-3p>/local-agent-mode-sessions/**`. The paths struct only
            // exposes configLibrary; its parent is the Claude-3p data root.
            let root = crate::coding::claude_desktop::config_writer::current_platform_paths()
                .map(|paths| {
                    paths
                        .config_library_path
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_default()
                        .join("local-agent-mode-sessions")
                })
                .unwrap_or_default();
            Ok(ToolSessionContext::ClaudeDesktop {
                sessions_root: root,
            })
        }
        SessionTool::Hermes => {
            let config_dir = crate::coding::hermes::get_hermes_config_dir_from_db_async(db)
                .await
                .map(|(dir, _)| dir)
                .unwrap_or_default();
            // Hermes keeps `state.db` and `sessions/` directly under its config
            // root, so the session root maps to the config directory itself.
            Ok(ToolSessionContext::Hermes {
                sessions_root: config_dir,
            })
        }
        SessionTool::Dsh => {
            let config_dir = crate::coding::dsh::get_dsh_config_dir_from_db_async(db)
                .await
                .map(|(dir, _)| dir)
                .unwrap_or_default();
            Ok(ToolSessionContext::Dsh {
                sessions_root: config_dir.join("sessions"),
            })
        }
        SessionTool::Workbuddy => {
            let location =
                crate::coding::runtime_location::get_workbuddy_runtime_location_async(db).await?;
            Ok(ToolSessionContext::WorkbuddyFamily {
                projects_root: location.host_path.join("projects"),
                product: workbuddy_family::FamilyProduct::Workbuddy,
            })
        }
        SessionTool::Codebuddy => {
            let location =
                crate::coding::runtime_location::get_codebuddy_runtime_location_async(db).await?;
            Ok(ToolSessionContext::WorkbuddyFamily {
                projects_root: location.host_path.join("projects"),
                product: workbuddy_family::FamilyProduct::Codebuddy,
            })
        }
        SessionTool::Zcode => {
            let runtime_location = crate::coding::runtime_location::get_zcode_runtime_location_async(db)
                .await?;
            let data_root = runtime_location.host_path;
            Ok(ToolSessionContext::Zcode {
                sqlite_db_path: data_root
                    .join(crate::coding::zcode::constants::ZCODE_CLI_DB_RELATIVE_PATH),
                desktop_sessions_root: data_root
                    .join(crate::coding::zcode::constants::ZCODE_SESSIONS_RELATIVE_PATH),
                data_root,
            })
        }
    }
}

/// Resolves ZCode's CLI session database — `cli/db/db.sqlite`.
///
/// ZCode keeps one SQLite database rather than a tree of transcripts, and the
/// gateway's local-usage importer needs to point at the file itself rather than
/// at a directory to walk.
pub(crate) fn resolve_zcode_cli_db_path(
    location: &RuntimeLocationInfo,
) -> Result<PathBuf, String> {
    if let Some(wsl) = &location.wsl {
        let linux_path = expand_home_from_user_root(wsl.linux_user_root.as_deref(), "~/.zcode");
        return Ok(build_windows_unc_path(&wsl.distro, &linux_path)
            .join(crate::coding::zcode::constants::ZCODE_CLI_DB_RELATIVE_PATH));
    }
    Ok(location
        .host_path
        .join(crate::coding::zcode::constants::ZCODE_CLI_DB_RELATIVE_PATH))
}

pub(crate) fn resolve_opencode_data_root(
    location: &RuntimeLocationInfo,
) -> Result<PathBuf, String> {
    if let Some(wsl) = &location.wsl {
        let linux_path =
            expand_home_from_user_root(wsl.linux_user_root.as_deref(), "~/.local/share/opencode");
        return Ok(build_windows_unc_path(&wsl.distro, &linux_path));
    }

    if let Ok(data_home) = std::env::var("XDG_DATA_HOME") {
        if !data_home.trim().is_empty() {
            return Ok(PathBuf::from(data_home).join("opencode"));
        }
    }

    Ok(get_home_dir()?
        .join(".local")
        .join("share")
        .join("opencode"))
}

fn resolve_opencode_state_root(location: &RuntimeLocationInfo) -> Result<PathBuf, String> {
    if let Some(wsl) = &location.wsl {
        let linux_path =
            expand_home_from_user_root(wsl.linux_user_root.as_deref(), "~/.local/state/opencode");
        return Ok(build_windows_unc_path(&wsl.distro, &linux_path));
    }

    if let Ok(state_home) = std::env::var("XDG_STATE_HOME") {
        if !state_home.trim().is_empty() {
            return Ok(PathBuf::from(state_home).join("opencode"));
        }
    }

    Ok(get_home_dir()?
        .join(".local")
        .join("state")
        .join("opencode"))
}

pub(crate) fn resolve_pi_sessions_root(location: &RuntimeLocationInfo) -> Result<PathBuf, String> {
    const SESSION_DIR_ENV_KEY: &str = "PI_CODING_AGENT_SESSION_DIR";

    if let Ok(session_dir) = std::env::var(SESSION_DIR_ENV_KEY) {
        if !session_dir.trim().is_empty() {
            return resolve_pi_session_dir_value(location, session_dir.trim());
        }
    }

    let settings_path = location.host_path.join("settings.json");
    if let Ok(content) = std::fs::read_to_string(&settings_path) {
        if !content.trim().is_empty() {
            let settings: Value = serde_json::from_str(&content).map_err(|error| {
                format!(
                    "Failed to parse Pi settings for sessionDir {}: {error}",
                    settings_path.display()
                )
            })?;
            if let Some(session_dir) = settings
                .get("sessionDir")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                return resolve_pi_session_dir_value(location, session_dir);
            }
        }
    }

    Ok(location.host_path.join("sessions"))
}

fn resolve_pi_session_dir_value(
    location: &RuntimeLocationInfo,
    session_dir: &str,
) -> Result<PathBuf, String> {
    if let Some(wsl) = &location.wsl {
        if is_windows_style_path(session_dir) {
            return Err(format!(
                "Pi sessionDir '{}' is a Windows-style path but the current Pi runtime is WSL Direct. Use a Linux path such as ~/.pi/agent/sessions or /home/<user>/sessions.",
                session_dir
            ));
        }

        let linux_session_dir = session_dir.replace('\\', "/");
        if linux_session_dir == "~" || linux_session_dir.starts_with("~/") {
            let linux_path =
                expand_home_from_user_root(wsl.linux_user_root.as_deref(), &linux_session_dir);
            return Ok(build_windows_unc_path(&wsl.distro, &linux_path));
        }
        if linux_session_dir.starts_with('/') {
            return Ok(build_windows_unc_path(&wsl.distro, &linux_session_dir));
        }

        let linux_path = format!(
            "{}/{}",
            wsl.linux_path.trim_end_matches('/'),
            linux_session_dir.trim_start_matches('/')
        );
        return Ok(build_windows_unc_path(&wsl.distro, &linux_path));
    }

    if session_dir == "~" || session_dir.starts_with("~/") || session_dir.starts_with("~\\") {
        let home = get_home_dir()?;
        let rest = session_dir
            .trim_start_matches('~')
            .trim_start_matches(['/', '\\']);
        return Ok(if rest.is_empty() {
            home
        } else {
            home.join(rest)
        });
    }

    let path = PathBuf::from(session_dir);
    if path.is_absolute() {
        return Ok(path);
    }

    Ok(location.host_path.join(path))
}

fn is_windows_style_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with("\\\\")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/'))
}

fn get_home_dir() -> Result<PathBuf, String> {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .map_err(|_| "Failed to get home directory".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;
    use std::process::Command;

    use serde_json::{json, Value};

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ai-toolbox-session-manager-{label}-{}",
                uuid::Uuid::new_v4().simple()
            ));
            fs::create_dir_all(&path).expect("failed to create test directory");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct EnvVarGuard {
        key: String,
        previous: Option<String>,
    }

    impl EnvVarGuard {
        fn set(key: &str, value: &Path) -> Self {
            let previous = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self {
                key: key.to_string(),
                previous,
            }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(previous) = &self.previous {
                std::env::set_var(&self.key, previous);
            } else {
                std::env::remove_var(&self.key);
            }
        }
    }

    fn pi_wsl_location() -> RuntimeLocationInfo {
        RuntimeLocationInfo {
            mode: crate::coding::runtime_location::RuntimeLocationMode::WslDirect,
            source: "test".to_string(),
            host_path: PathBuf::from(r"\\wsl.localhost\Ubuntu\home\tester\.pi\agent"),
            wsl: Some(crate::coding::runtime_location::WslLocationInfo {
                distro: "Ubuntu".to_string(),
                linux_path: "/home/tester/.pi/agent".to_string(),
                linux_user_root: Some("/home/tester".to_string()),
            }),
        }
    }

    #[test]
    fn resolve_pi_session_dir_value_wsl_expands_backslash_tilde() {
        let resolved =
            resolve_pi_session_dir_value(&pi_wsl_location(), r"~\sessions").expect("resolve");

        assert_eq!(
            resolved.to_string_lossy(),
            r"\\wsl.localhost\Ubuntu\home\tester\sessions"
        );
    }

    #[test]
    fn resolve_pi_session_dir_value_wsl_rejects_windows_drive_path() {
        let error = resolve_pi_session_dir_value(&pi_wsl_location(), r"D:\sessions")
            .expect_err("windows path should be rejected in WSL Direct");

        assert!(error.contains("Windows-style path"));
    }

    struct OpenCodeEnv {
        home: PathBuf,
        xdg_data_home: PathBuf,
        xdg_cache_home: PathBuf,
        xdg_config_home: PathBuf,
        xdg_state_home: PathBuf,
    }

    impl OpenCodeEnv {
        fn new(root: &Path, name: &str) -> Self {
            let base = root.join(name);
            let home = base.join("home");
            let xdg_data_home = base.join("xdg-data");
            let xdg_cache_home = base.join("xdg-cache");
            let xdg_config_home = base.join("xdg-config");
            let xdg_state_home = base.join("xdg-state");

            fs::create_dir_all(&home).expect("failed to create opencode home");
            fs::create_dir_all(&xdg_data_home).expect("failed to create opencode data root");
            fs::create_dir_all(&xdg_cache_home).expect("failed to create opencode cache root");
            fs::create_dir_all(&xdg_config_home).expect("failed to create opencode config root");
            fs::create_dir_all(&xdg_state_home).expect("failed to create opencode state root");

            Self {
                home,
                xdg_data_home,
                xdg_cache_home,
                xdg_config_home,
                xdg_state_home,
            }
        }

        fn data_root(&self) -> PathBuf {
            self.xdg_data_home.join("opencode")
        }

        fn sqlite_db_path(&self) -> PathBuf {
            self.data_root().join("opencode.db")
        }

        fn apply_process_env(&self) -> Vec<EnvVarGuard> {
            vec![
                EnvVarGuard::set("HOME", &self.home),
                EnvVarGuard::set("XDG_DATA_HOME", &self.xdg_data_home),
                EnvVarGuard::set("XDG_CACHE_HOME", &self.xdg_cache_home),
                EnvVarGuard::set("XDG_CONFIG_HOME", &self.xdg_config_home),
                EnvVarGuard::set("XDG_STATE_HOME", &self.xdg_state_home),
                EnvVarGuard::set("OPENCODE_TEST_HOME", &self.home),
            ]
        }
    }

    fn normalize_test_path(value: &str) -> String {
        value.replace('\\', "/")
    }

    fn assert_project_dir_eq(actual: Option<&str>, expected: &Path) {
        let actual = actual.map(|value| {
            let path = Path::new(value);
            let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            normalize_test_path(&canonical.to_string_lossy())
        });
        let canonical_expected =
            fs::canonicalize(expected).unwrap_or_else(|_| expected.to_path_buf());
        let expected = normalize_test_path(&canonical_expected.to_string_lossy());
        assert_eq!(actual.as_deref(), Some(expected.as_str()));
    }

    fn normalize_opencode_official_export_defaults(value: &mut Value) {
        let Some(info) = value.get_mut("info").and_then(Value::as_object_mut) else {
            return;
        };

        if info.get("cost") == Some(&json!(0)) {
            info.remove("cost");
        }

        let default_tokens = json!({
            "input": 0,
            "output": 0,
            "reasoning": 0,
            "cache": {
                "read": 0,
                "write": 0
            }
        });
        if info.get("tokens") == Some(&default_tokens) {
            info.remove("tokens");
        }

        for key in ["path", "directory"] {
            if let Some(raw) = info.get(key).and_then(Value::as_str) {
                let normalized_path = normalize_test_path(raw);
                let normalized_path = normalized_path
                    .find("ai-toolbox-session-manager-")
                    .map(|marker_index| normalized_path[marker_index..].to_string())
                    .unwrap_or(normalized_path);
                info.insert(key.to_string(), Value::String(normalized_path));
            }
        }
    }

    #[test]
    fn query_filter_short_circuits_exact_session_id_before_content_scan() {
        let test_root = TestDir::new("exact-session-id-query");
        let exact_session_id = "exact-session-id";
        let content_match_path = test_root.path().join("content-match.jsonl");
        fs::write(
            &content_match_path,
            json!({
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [
                        {
                            "type": "input_text",
                            "text": exact_session_id
                        }
                    ]
                }
            })
            .to_string(),
        )
        .expect("write content match session");

        let contexts = SessionContextSet {
            entries: vec![SessionContextEntry {
                context: ToolSessionContext::Codex {
                    sessions_root: test_root.path().to_path_buf(),
                    codex_home: None,
                },
                source: SessionRuntimeSource::Local,
                distro: None,
            }],
            available_sources: Vec::new(),
        };
        let sessions = vec![
            SessionWithContext {
                context_index: 0,
                meta: SessionMeta {
                    provider_id: "codex".to_string(),
                    session_id: exact_session_id.to_string(),
                    title: None,
                    summary: None,
                    project_dir: None,
                    created_at: None,
                    last_active_at: None,
                    source_path: test_root
                        .path()
                        .join("missing-exact-session.jsonl")
                        .to_string_lossy()
                        .to_string(),
                    resume_command: None,
                    runtime_source: None,
                    runtime_distro: None,
                },
            },
            SessionWithContext {
                context_index: 0,
                meta: SessionMeta {
                    provider_id: "codex".to_string(),
                    session_id: "content-match-session".to_string(),
                    title: None,
                    summary: None,
                    project_dir: None,
                    created_at: None,
                    last_active_at: None,
                    source_path: content_match_path.to_string_lossy().to_string(),
                    resume_command: None,
                    runtime_source: None,
                    runtime_distro: None,
                },
            },
        ];

        let (filtered, exact_session_id_match) =
            filter_sessions_by_query_with_context(&contexts, sessions, exact_session_id, true);

        assert!(exact_session_id_match);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].meta.session_id, exact_session_id);
    }

    fn time_filter_meta(last_active_at: Option<i64>) -> SessionMeta {
        SessionMeta {
            provider_id: "codex".to_string(),
            session_id: "time-filter-session".to_string(),
            title: None,
            summary: None,
            project_dir: None,
            created_at: None,
            last_active_at,
            source_path: "time-filter-session.jsonl".to_string(),
            resume_command: None,
            runtime_source: None,
            runtime_distro: None,
        }
    }

    #[test]
    fn session_time_range_parse_accepts_presets_and_rejects_unknown() {
        assert_eq!(
            SessionTimeRange::parse(None).unwrap(),
            SessionTimeRange::All
        );
        assert_eq!(
            SessionTimeRange::parse(Some(String::new())).unwrap(),
            SessionTimeRange::All
        );
        assert_eq!(
            SessionTimeRange::parse(Some("today".to_string())).unwrap(),
            SessionTimeRange::Today
        );
        assert_eq!(
            SessionTimeRange::parse(Some("7d".to_string())).unwrap(),
            SessionTimeRange::Last7Days
        );
        assert_eq!(
            SessionTimeRange::parse(Some("30d".to_string())).unwrap(),
            SessionTimeRange::Last30Days
        );
        assert_eq!(
            SessionTimeRange::parse(Some("older_30d".to_string())).unwrap(),
            SessionTimeRange::OlderThan30Days
        );
        assert!(SessionTimeRange::parse(Some("yesterday".to_string())).is_err());
    }

    #[test]
    fn session_time_range_last30_and_older30_partition_on_same_cutoff() {
        const DAY_MS: i64 = 86_400_000;
        let now_ms = 1_800_000_000_000;

        assert!(SessionTimeRange::All.bounds(now_ms).is_none());

        let last7 = SessionTimeRange::Last7Days
            .bounds(now_ms)
            .expect("7d should have bounds");
        assert_eq!(last7.min_ts, Some(now_ms - 7 * DAY_MS));
        assert!(last7.max_ts.is_none());

        let last30 = SessionTimeRange::Last30Days
            .bounds(now_ms)
            .expect("30d should have bounds");
        let older30 = SessionTimeRange::OlderThan30Days
            .bounds(now_ms)
            .expect("older_30d should have bounds");
        assert_eq!(last30.min_ts, Some(now_ms - 30 * DAY_MS));
        assert!(last30.max_ts.is_none());
        assert!(older30.min_ts.is_none());
        assert_eq!(
            older30.max_ts, last30.min_ts,
            "the two views share one cutoff"
        );
    }

    #[test]
    fn session_activity_in_range_keeps_boundary_and_excludes_missing_timestamp() {
        const DAY_MS: i64 = 86_400_000;
        let now_ms = 1_800_000_000_000;
        let cutoff = now_ms - 30 * DAY_MS;

        let last30 = SessionTimeRange::Last30Days.bounds(now_ms);
        let older30 = SessionTimeRange::OlderThan30Days.bounds(now_ms);

        // Exactly on the cutoff: inside "last 30 days", outside "older than 30 days".
        assert!(session_activity_in_range(
            &time_filter_meta(Some(cutoff)),
            last30.as_ref()
        ));
        assert!(!session_activity_in_range(
            &time_filter_meta(Some(cutoff)),
            older30.as_ref()
        ));
        assert!(!session_activity_in_range(
            &time_filter_meta(Some(cutoff - 1)),
            last30.as_ref()
        ));
        assert!(session_activity_in_range(
            &time_filter_meta(Some(cutoff - 1)),
            older30.as_ref()
        ));

        // Sessions without any parseable time are hidden from filtered views
        // and stay visible under `all`.
        assert!(session_activity_in_range(&time_filter_meta(None), None));
        assert!(session_activity_in_range(&time_filter_meta(Some(0)), None));
        assert!(!session_activity_in_range(
            &time_filter_meta(None),
            last30.as_ref()
        ));
        assert!(!session_activity_in_range(
            &time_filter_meta(Some(0)),
            older30.as_ref()
        ));
    }

    #[test]
    fn local_day_start_ms_lands_on_local_midnight_of_same_day() {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let day_start = local_day_start_ms(now_ms);

        assert!(day_start <= now_ms);
        assert!(now_ms - day_start < 86_400_000);
        assert_eq!(local_day_start_ms(day_start), day_start);

        let today_bounds = SessionTimeRange::Today
            .bounds(now_ms)
            .expect("today should have bounds");
        assert_eq!(today_bounds.min_ts, Some(day_start));
    }

    #[test]
    fn list_sessions_time_filter_scopes_items_and_paths_and_disables_quick_initial_page() {
        let test_root = TestDir::new("time-filter");
        let sessions_root = test_root.path().join("sessions");
        let recent_project_dir = test_root.path().join("recent-project");
        let old_project_dir = test_root.path().join("old-project");

        let now = Utc::now();
        let recent_rollout_dir = sessions_root
            .join(now.format("%Y").to_string())
            .join(now.format("%m").to_string())
            .join(now.format("%d").to_string());
        write_text_file(
            &recent_rollout_dir.join("rollout-2026-01-01T00-00-00-recent-session.jsonl"),
            &json!({
                "timestamp": now.to_rfc3339(),
                "type": "session_meta",
                "payload": {
                    "id": "recent-session",
                    "timestamp": now.to_rfc3339(),
                    "cwd": recent_project_dir.to_string_lossy().to_string(),
                }
            })
            .to_string(),
        );
        write_text_file(
            &sessions_root
                .join("2024")
                .join("01")
                .join("01")
                .join("rollout-2024-01-01T00-00-00-old-session.jsonl"),
            &json!({
                "timestamp": "2024-01-01T00:00:00Z",
                "type": "session_meta",
                "payload": {
                    "id": "old-session",
                    "timestamp": "2024-01-01T00:00:00Z",
                    "cwd": old_project_dir.to_string_lossy().to_string(),
                }
            })
            .to_string(),
        );

        let contexts = SessionContextSet {
            entries: vec![SessionContextEntry {
                context: ToolSessionContext::Codex {
                    sessions_root,
                    codex_home: None,
                },
                source: SessionRuntimeSource::Local,
                distro: None,
            }],
            available_sources: Vec::new(),
        };
        let now_ms = now.timestamp_millis();

        let last30 = list_sessions_blocking(
            contexts.clone(),
            SessionSourceMode::All,
            None,
            None,
            1,
            10,
            false,
            SessionListLoadMode::Full,
            SessionTimeRange::Last30Days,
            now_ms,
        )
        .expect("last-30d list should succeed");
        assert_eq!(last30.total, 1);
        assert_eq!(last30.items[0].session_id, "recent-session");
        assert_eq!(
            last30.available_paths,
            Some(vec![recent_project_dir.to_string_lossy().to_string()]),
            "path options must follow the time-filtered view"
        );

        let older30 = list_sessions_blocking(
            contexts.clone(),
            SessionSourceMode::All,
            None,
            None,
            1,
            10,
            false,
            SessionListLoadMode::Full,
            SessionTimeRange::OlderThan30Days,
            now_ms,
        )
        .expect("older-30d list should succeed");
        assert_eq!(older30.total, 1);
        assert_eq!(older30.items[0].session_id, "old-session");
        assert_eq!(
            older30.available_paths,
            Some(vec![old_project_dir.to_string_lossy().to_string()])
        );

        // The quick initial-page guard must not apply when a time range is set:
        // auto mode with a time filter behaves like a full collect.
        let auto_with_time = list_sessions_blocking(
            contexts,
            SessionSourceMode::All,
            None,
            None,
            1,
            10,
            false,
            SessionListLoadMode::Auto,
            SessionTimeRange::Last30Days,
            now_ms,
        )
        .expect("auto list with time filter should succeed");
        assert!(!auto_with_time.partial);
        assert!(auto_with_time.meta_complete);
        assert_eq!(auto_with_time.total, 1);
    }

    #[test]
    fn cache_first_skips_uncached_wsl_context_for_initial_page() {
        let test_root = TestDir::new("cache-first-skips-uncached-wsl");
        let local_root = test_root.path().join("local").join("sessions");
        let wsl_root = test_root.path().join("wsl").join("sessions");
        let local_project_dir = test_root.path().join("local-project");
        let wsl_project_dir = test_root.path().join("wsl-project");

        write_text_file(
            &local_root
                .join("2026")
                .join("07")
                .join("04")
                .join("rollout-2026-07-04T08-00-00-local-session.jsonl"),
            &json!({
                "timestamp": "2026-07-04T08:00:00Z",
                "type": "session_meta",
                "payload": {
                    "id": "local-session",
                    "timestamp": "2026-07-04T08:00:00Z",
                    "cwd": local_project_dir.to_string_lossy().to_string(),
                }
            })
            .to_string(),
        );
        write_text_file(
            &wsl_root
                .join("2026")
                .join("07")
                .join("04")
                .join("rollout-2026-07-04T08-01-00-wsl-session.jsonl"),
            &json!({
                "timestamp": "2026-07-04T08:01:00Z",
                "type": "session_meta",
                "payload": {
                    "id": "wsl-session",
                    "timestamp": "2026-07-04T08:01:00Z",
                    "cwd": wsl_project_dir.to_string_lossy().to_string(),
                }
            })
            .to_string(),
        );

        let contexts = SessionContextSet {
            entries: vec![
                SessionContextEntry {
                    context: ToolSessionContext::Codex {
                        sessions_root: local_root,
                        codex_home: None,
                    },
                    source: SessionRuntimeSource::Local,
                    distro: None,
                },
                SessionContextEntry {
                    context: ToolSessionContext::Codex {
                        sessions_root: wsl_root,
                        codex_home: None,
                    },
                    source: SessionRuntimeSource::Wsl,
                    distro: Some("Debian".to_string()),
                },
            ],
            available_sources: Vec::new(),
        };
        let full_contexts = contexts.clone();

        let result = list_sessions_blocking(
            contexts,
            SessionSourceMode::All,
            None,
            None,
            1,
            10,
            false,
            SessionListLoadMode::CacheFirst,
            SessionTimeRange::All,
            0,
        )
        .expect("cache-first list should succeed");

        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].session_id, "local-session");
        assert_eq!(result.items[0].runtime_source.as_deref(), Some("local"));
        assert!(result.partial);
        assert_eq!(result.cache_state.as_deref(), Some("quick"));
        assert!(!result.has_more);
        assert!(!result.meta_complete);
        assert!(result.message_search_complete);

        let full_result = list_sessions_blocking(
            full_contexts,
            SessionSourceMode::All,
            None,
            None,
            1,
            10,
            false,
            SessionListLoadMode::Full,
            SessionTimeRange::All,
            0,
        )
        .expect("full list should succeed");

        let full_session_ids: Vec<&str> = full_result
            .items
            .iter()
            .map(|session| session.session_id.as_str())
            .collect();
        assert_eq!(full_session_ids, vec!["wsl-session", "local-session"]);
        assert!(!full_result.partial);
        assert!(!full_result.has_more);
        assert!(full_result.meta_complete);
    }

    fn write_codex_rollout(path: &Path, session_id: &str, timestamp: &str) {
        write_text_file(
            path,
            &json!({
                "timestamp": timestamp,
                "type": "session_meta",
                "payload": {
                    "id": session_id,
                    "timestamp": timestamp,
                    "cwd": "/tmp/project",
                }
            })
            .to_string(),
        );
    }

    fn test_session_at(
        context_index: usize,
        session_id: &str,
        source_path: &str,
        ts: i64,
    ) -> SessionWithContext {
        SessionWithContext {
            context_index,
            meta: SessionMeta {
                provider_id: "codex".to_string(),
                session_id: session_id.to_string(),
                title: None,
                summary: None,
                project_dir: None,
                created_at: Some(ts),
                last_active_at: Some(ts),
                source_path: source_path.to_string(),
                resume_command: None,
                runtime_source: None,
                runtime_distro: None,
            },
        }
    }

    /// No Codex state database, i.e. the scan-based heuristic decides.
    fn no_authorities() -> HashMap<usize, codex_rollout::CodexStateIndex> {
        HashMap::new()
    }

    /// Codex opens a fresh rollout file per resume while keeping the thread id in
    /// `session_meta`, so one session owns several artifacts. The list showed one
    /// row per artifact; it must show one row per session, from the live artifact.
    #[test]
    fn list_shows_one_row_per_session_when_rollouts_share_a_thread_id() {
        let test_root = TestDir::new("collapse-shared-thread-id");
        let sessions_root = test_root.path().join("sessions");
        let shared_id = "01a08e7d-5f4b-7c31-9a20-6d3f11b91882";
        let other_id = "01a08e11-2c7d-7b55-8e10-4a9c77d20453";
        let superseded = sessions_root
            .join("2026")
            .join("09")
            .join("11")
            .join(format!("rollout-2026-09-11T10-00-00-{shared_id}.jsonl"));
        let live = sessions_root
            .join("2026")
            .join("09")
            .join("17")
            .join(format!("rollout-2026-09-17T09-00-00-{shared_id}.jsonl"));
        let unrelated = sessions_root
            .join("2026")
            .join("09")
            .join("17")
            .join(format!("rollout-2026-09-17T10-00-00-{other_id}.jsonl"));

        write_codex_rollout(&superseded, shared_id, "2026-09-11T10:00:00Z");
        write_codex_rollout(&live, shared_id, "2026-09-17T09:00:00Z");
        write_codex_rollout(&unrelated, other_id, "2026-09-17T10:00:00Z");

        let contexts = SessionContextSet {
            entries: vec![SessionContextEntry {
                context: ToolSessionContext::Codex {
                    sessions_root: sessions_root.clone(),
                    codex_home: None,
                },
                source: SessionRuntimeSource::Local,
                distro: None,
            }],
            available_sources: Vec::new(),
        };

        let result = list_sessions_blocking(
            contexts,
            SessionSourceMode::All,
            None,
            None,
            1,
            10,
            false,
            SessionListLoadMode::Full,
            SessionTimeRange::All,
            0,
        )
        .expect("full list should succeed");

        let session_ids: Vec<&str> = result
            .items
            .iter()
            .map(|session| session.session_id.as_str())
            .collect();
        assert_eq!(session_ids, vec![other_id, shared_id]);
        assert_eq!(result.total, 2);

        let shared = result
            .items
            .iter()
            .find(|session| session.session_id == shared_id)
            .expect("shared session should be listed");
        assert_eq!(shared.source_path, live.to_string_lossy().to_string());
    }

    fn write_codex_state_db(home: &Path, rows: &[(&str, &str)]) {
        let connection = rusqlite::Connection::open(home.join("state_5.sqlite"))
            .expect("failed to create Codex state db");
        connection
            .execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT)")
            .expect("failed to create threads table");
        for (id, rollout_path) in rows {
            connection
                .execute(
                    "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
                    rusqlite::params![id, rollout_path],
                )
                .expect("failed to insert thread row");
        }
    }

    /// After `thread/revert` a thread owns several rollouts and a scan cannot tell
    /// which one is live — Codex's own resolver says so — so its state database
    /// decides. Without this the list would show the newest file, which is the
    /// reverted-away branch rather than the thread the user is actually in.
    #[test]
    fn list_prefers_the_rollout_codex_selected_over_the_newest_file() {
        let test_root = TestDir::new("codex-state-db-selection");
        let sessions_root = test_root.path().join("sessions");
        let selected_id = "01a08e7d-5f4b-7c31-9a20-6d3f11b91882";
        let other_id = "01a08e11-2c7d-7b55-8e10-4a9c77d20453";
        // The thread's live rollout is the older file; the newer one belongs to a
        // branch that was reverted away.
        let selected = sessions_root
            .join("2026")
            .join("09")
            .join("11")
            .join(format!("rollout-2026-09-11T10-00-00-{selected_id}.jsonl"));
        let newer = sessions_root
            .join("2026")
            .join("09")
            .join("17")
            .join(format!("rollout-2026-09-17T09-00-00-{selected_id}.jsonl"));
        let unrelated = sessions_root
            .join("2026")
            .join("09")
            .join("17")
            .join(format!("rollout-2026-09-17T10-00-00-{other_id}.jsonl"));

        write_codex_rollout(&selected, selected_id, "2026-09-11T10:00:00Z");
        write_codex_rollout(&newer, selected_id, "2026-09-17T09:00:00Z");
        write_codex_rollout(&unrelated, other_id, "2026-09-17T10:00:00Z");
        write_codex_state_db(
            test_root.path(),
            &[(selected_id, selected.to_string_lossy().as_ref())],
        );

        let contexts = SessionContextSet {
            entries: vec![SessionContextEntry {
                context: ToolSessionContext::Codex {
                    sessions_root: sessions_root.clone(),
                    codex_home: Some(test_root.path().to_path_buf()),
                },
                source: SessionRuntimeSource::Local,
                distro: None,
            }],
            available_sources: Vec::new(),
        };

        let result = list_sessions_blocking(
            contexts,
            SessionSourceMode::All,
            None,
            None,
            1,
            10,
            false,
            SessionListLoadMode::Full,
            SessionTimeRange::All,
            0,
        )
        .expect("full list should succeed");

        assert_eq!(result.total, 2, "still one row per logical session");
        let shared = result
            .items
            .iter()
            .find(|session| session.session_id == selected_id)
            .expect("the reverted thread should be listed");
        assert_eq!(
            shared.source_path,
            selected.to_string_lossy().to_string(),
            "the database's selected rollout wins over the newest file"
        );
    }

    /// A state database that disagrees with the disk must not hide a session.
    #[test]
    fn list_falls_back_when_the_state_database_names_a_missing_rollout() {
        let test_root = TestDir::new("codex-state-db-stale");
        let sessions_root = test_root.path().join("sessions");
        let shared_id = "01a08e7d-5f4b-7c31-9a20-6d3f11b91882";
        let older = sessions_root
            .join("2026")
            .join("09")
            .join("11")
            .join(format!("rollout-2026-09-11T10-00-00-{shared_id}.jsonl"));
        let newer = sessions_root
            .join("2026")
            .join("09")
            .join("17")
            .join(format!("rollout-2026-09-17T09-00-00-{shared_id}.jsonl"));

        write_codex_rollout(&older, shared_id, "2026-09-11T10:00:00Z");
        write_codex_rollout(&newer, shared_id, "2026-09-17T09:00:00Z");
        write_codex_state_db(
            test_root.path(),
            &[(shared_id, "/codex/sessions/gone/rollout-missing.jsonl")],
        );

        let contexts = SessionContextSet {
            entries: vec![SessionContextEntry {
                context: ToolSessionContext::Codex {
                    sessions_root: sessions_root.clone(),
                    codex_home: Some(test_root.path().to_path_buf()),
                },
                source: SessionRuntimeSource::Local,
                distro: None,
            }],
            available_sources: Vec::new(),
        };

        let result = list_sessions_blocking(
            contexts,
            SessionSourceMode::All,
            None,
            None,
            1,
            10,
            false,
            SessionListLoadMode::Full,
            SessionTimeRange::All,
            0,
        )
        .expect("full list should succeed");

        assert_eq!(result.total, 1);
        assert_eq!(
            result.items[0].source_path,
            newer.to_string_lossy().to_string(),
            "Codex repairs a stale row; we must not hide the session instead"
        );
    }

    /// The Codex cache key must move with the state database, as the OpenCode arm
    /// already does with its sqlite path — otherwise a `CODEX_SQLITE_HOME` change
    /// keeps serving rows picked by the old database for the whole TTL.
    #[test]
    fn codex_cache_key_tracks_the_state_database_path() {
        let test_root = TestDir::new("codex-cache-key");
        let sessions_root = test_root.path().join("sessions");

        let context = ToolSessionContext::Codex {
            sessions_root,
            codex_home: Some(test_root.path().to_path_buf()),
        };
        let without_db = context.cache_key();

        write_codex_state_db(test_root.path(), &[]);
        let with_db = context.cache_key();

        assert_ne!(without_db, with_db);
    }

    /// Smoke test over a real Codex home: point `CODEX_SMOKE_HOME` at a
    /// `<home>` that holds `sessions/` and the state database, then run
    /// `cargo test --lib -- --ignored codex_state_db_smoke`.
    ///
    /// The database decides the winner, so the failure worth catching is a
    /// regression that makes rows vanish or duplicate once the authority is in
    /// play: the list must still show exactly one row per thread id, and every
    /// row's `source_path` must be a file the database actually selected.
    #[test]
    #[ignore]
    fn codex_state_db_smoke() {
        let Ok(home) = std::env::var("CODEX_SMOKE_HOME") else {
            return;
        };
        let home = PathBuf::from(home);
        let sessions_root = home.join("sessions");
        let contexts = SessionContextSet {
            entries: vec![SessionContextEntry {
                context: ToolSessionContext::Codex {
                    sessions_root: sessions_root.clone(),
                    codex_home: Some(home.clone()),
                },
                source: SessionRuntimeSource::Local,
                distro: None,
            }],
            available_sources: Vec::new(),
        };

        let result = list_sessions_blocking(
            contexts,
            SessionSourceMode::All,
            None,
            None,
            1,
            500,
            false,
            SessionListLoadMode::Full,
            SessionTimeRange::All,
            0,
        )
        .expect("full list should succeed");

        println!("threads listed: {}", result.total);
        println!(
            "state database: {:?}",
            codex_rollout::resolve_state_db_path(&home)
        );

        let mut ids: Vec<&str> = result
            .items
            .iter()
            .map(|session| session.session_id.as_str())
            .collect();
        let before = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(before, ids.len(), "one row per session id");
        assert_eq!(
            result.total,
            result.items.len(),
            "the reported total must match the rows rendered"
        );

        // A row count alone would not prove the authority is wired up: a broken
        // path comparison silently falls back to the heuristic and still lists
        // every thread. So count how many rows the database actually decided and
        // require the authority to be doing work when a database exists.
        if let Some(index) = codex_rollout::CodexStateIndex::load(&home) {
            let database_decided = result
                .items
                .iter()
                .filter(|session| {
                    index
                        .selected_path(&session.session_id)
                        .is_some_and(|selected| {
                            codex_rollout::same_rollout_path(selected, &session.source_path)
                        })
                })
                .count();
            println!("rows whose path came from the database: {database_decided}");
            assert!(
                database_decided > 0,
                "a readable state database must select the listed rollout, not be ignored"
            );
        }
        for session in &result.items {
            let path = Path::new(&session.source_path);
            assert!(
                path.exists(),
                "a listed row must point at a real rollout: {}",
                session.source_path
            );
            assert!(
                codex_rollout::parse_rollout_path(path).is_some(),
                "a listed row must be a rollout file: {}",
                session.source_path
            );
        }
    }

    #[test]
    fn collapse_keeps_the_same_session_id_under_two_runtime_contexts() {
        // The local and WSL/SSH copies of an id are different sessions.
        let collapsed = collapse_sessions_by_identity(
            vec![
                test_session_at(0, "shared", "/local/rollout-shared.jsonl", 100),
                test_session_at(1, "shared", "//wsl/rollout-shared.jsonl", 900),
            ],
            &no_authorities(),
        );

        assert_eq!(collapsed.len(), 2);
    }

    #[test]
    fn collapse_keeps_id_less_sessions_apart() {
        // An absent id carries no identity; merging them would hide real sessions.
        let collapsed = collapse_sessions_by_identity(
            vec![
                test_session_at(0, "", "/sessions/a.jsonl", 100),
                test_session_at(0, "", "/sessions/b.jsonl", 900),
            ],
            &no_authorities(),
        );

        assert_eq!(collapsed.len(), 2);
    }

    #[test]
    fn collapse_breaks_activity_ties_on_the_greater_source_path() {
        // Dated rollout layouts sort chronologically by name, so the later path is
        // the live artifact and the pick must not depend on scan order.
        let collapsed = collapse_sessions_by_identity(
            vec![
                test_session_at(0, "shared", "/sessions/2026/09/16/rollout-a.jsonl", 900),
                test_session_at(0, "shared", "/sessions/2026/09/17/rollout-b.jsonl", 900),
            ],
            &no_authorities(),
        );

        assert_eq!(collapsed.len(), 1);
        assert_eq!(
            collapsed[0].meta.source_path,
            "/sessions/2026/09/17/rollout-b.jsonl"
        );
    }

    #[test]
    fn round_trip_export_import_for_codex_claude_and_opencode() {
        let test_root = TestDir::new("round-trip");

        verify_codex_round_trip(test_root.path());
        verify_claude_code_round_trip(test_root.path());
        if skip_when_opencode_cli_missing("round_trip_export_import_for_codex_claude_and_opencode")
        {
            return;
        }
        verify_opencode_round_trip(test_root.path());
    }

    #[test]
    fn grok_native_standalone_export_import_round_trip() {
        let test_root = TestDir::new("grok-native-round-trip");
        let source_root = test_root.path().join("source").join("sessions");
        let source_session = source_root.join("encoded-project").join("grok-session-1");
        fs::create_dir_all(source_session.join("subagents")).expect("create source session");
        fs::write(
            source_session.join("summary.json"),
            r#"{"info":{"id":"grok-session-1","cwd":"/workspace/demo"},"generated_title":"Grok native round trip"}"#,
        )
        .expect("write Grok summary");
        fs::write(
            source_session.join("chat_history.jsonl"),
            "{\"type\":\"user\",\"content\":\"hello\"}\n",
        )
        .expect("write Grok history");
        fs::write(source_session.join("subagents/state.bin"), [0_u8, 255, 10])
            .expect("write Grok binary state");

        let source_context = ToolSessionContext::Grok {
            sessions_root: source_root.clone(),
        };
        let meta = grok::scan_sessions(&source_root)
            .into_iter()
            .next()
            .expect("scan Grok session");
        let export_path = test_root.path().join("grok-native.json");
        export_session_to_path(&source_context, "grok", &meta, "grok_native", &export_path)
            .expect("export Grok native snapshot");
        let exported = read_json_file(&export_path);
        assert_eq!(
            exported.get("schema").and_then(Value::as_str),
            Some(GROK_NATIVE_EXPORT_SCHEMA)
        );

        let target_root = test_root.path().join("target").join("sessions");
        fs::create_dir_all(&target_root).expect("create target sessions root");
        import_session_blocking(
            ToolSessionContext::Grok {
                sessions_root: target_root.clone(),
            },
            "grok".to_string(),
            export_path.to_string_lossy().to_string(),
        )
        .expect("import Grok native snapshot");

        assert_eq!(
            fs::read(target_root.join("encoded-project/grok-session-1/subagents/state.bin"))
                .expect("read imported binary state"),
            [0_u8, 255, 10]
        );
    }

    #[test]
    fn codex_round_trip_preserves_thread_name_index() {
        let test_root = TestDir::new("codex-thread-name");
        verify_codex_round_trip(test_root.path());
    }

    #[test]
    fn codex_rename_updates_session_index_and_scanned_title() {
        let test_root = TestDir::new("codex-rename");
        let session_id = "11111111-2222-3333-4444-555555555555";
        let original_thread_name = "Original Codex Session";
        let renamed_thread_name = "Renamed Codex Session";
        let project_dir = test_root.path().join("codex-project");
        fs::create_dir_all(&project_dir).expect("failed to create codex project dir");

        let codex_home = test_root.path().join("codex-home");
        let sessions_root = codex_home.join("sessions");
        let session_path = sessions_root
            .join("2026")
            .join("04")
            .join("04")
            .join(format!("rollout-2026-04-04T10-00-00-{session_id}.jsonl"));
        write_text_file(
            &session_path,
            &[
                json!({
                    "timestamp": "2026-04-04T10:00:00Z",
                    "type": "session_meta",
                    "payload": {
                        "id": session_id,
                        "timestamp": "2026-04-04T10:00:00Z",
                        "cwd": project_dir.to_string_lossy().to_string(),
                    }
                })
                .to_string(),
                json!({
                    "timestamp": "2026-04-04T10:00:01Z",
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": [
                            {
                                "type": "input_text",
                                "text": "Codex rename prompt"
                            }
                        ]
                    }
                })
                .to_string(),
            ]
            .join("\n"),
        );
        write_text_file(
            &codex_home.join("session_index.jsonl"),
            &format!(
                "{{\"id\":\"{session_id}\",\"thread_name\":\"{original_thread_name}\",\"updated_at\":\"2026-04-04T10:01:00Z\"}}\n"
            ),
        );

        codex::rename_session(session_path.to_string_lossy().as_ref(), renamed_thread_name)
            .expect("codex rename should succeed");

        let scanned_session = codex::scan_sessions(&sessions_root)
            .into_iter()
            .find(|session| session.session_id == session_id)
            .expect("codex scanned session should exist");
        assert_eq!(scanned_session.title.as_deref(), Some(renamed_thread_name));

        let session_index_content = read_text_file(&codex_home.join("session_index.jsonl"));
        assert!(session_index_content.contains(original_thread_name));
        assert!(session_index_content.contains(renamed_thread_name));
        let last_line = session_index_content
            .lines()
            .last()
            .expect("session index should contain last line");
        let parsed_entry: Value =
            serde_json::from_str(last_line).expect("last session index line should be valid json");
        assert_eq!(
            parsed_entry.get("id").and_then(Value::as_str),
            Some(session_id)
        );
        assert_eq!(
            parsed_entry.get("thread_name").and_then(Value::as_str),
            Some(renamed_thread_name)
        );
    }

    #[test]
    fn delete_sessions_blocking_returns_partial_result_and_removes_existing_codex_sessions() {
        let test_root = TestDir::new("codex-bulk-delete");
        let project_dir = test_root.path().join("codex-project");
        fs::create_dir_all(&project_dir).expect("failed to create codex project dir");

        let codex_home = test_root.path().join("codex-home");
        let sessions_root = codex_home.join("sessions");
        let existing_session_path = sessions_root
            .join("2026")
            .join("04")
            .join("21")
            .join("rollout-2026-04-21T10-00-00-session-a.jsonl");
        let another_session_path = sessions_root
            .join("2026")
            .join("04")
            .join("21")
            .join("rollout-2026-04-21T10-05-00-session-b.jsonl");

        write_text_file(
            &existing_session_path,
            &json!({
                "timestamp": "2026-04-21T10:00:00Z",
                "type": "session_meta",
                "payload": {
                    "id": "session-a",
                    "timestamp": "2026-04-21T10:00:00Z",
                    "cwd": project_dir.to_string_lossy().to_string(),
                }
            })
            .to_string(),
        );
        write_text_file(
            &another_session_path,
            &json!({
                "timestamp": "2026-04-21T10:05:00Z",
                "type": "session_meta",
                "payload": {
                    "id": "session-b",
                    "timestamp": "2026-04-21T10:05:00Z",
                    "cwd": project_dir.to_string_lossy().to_string(),
                }
            })
            .to_string(),
        );

        let context = ToolSessionContext::Codex {
            sessions_root: sessions_root.clone(),
            codex_home: None,
        };
        let missing_session_path = sessions_root
            .join("2026")
            .join("04")
            .join("21")
            .join("rollout-2026-04-21T10-10-00-session-missing.jsonl");

        let result = delete_sessions_blocking(
            single_context_set(context),
            vec![
                existing_session_path.to_string_lossy().to_string(),
                missing_session_path.to_string_lossy().to_string(),
                another_session_path.to_string_lossy().to_string(),
            ],
            CodexCleanupOptions::default(),
        );

        assert_eq!(result.deleted_count, 2);
        assert_eq!(result.failed_items.len(), 1);
        assert_eq!(
            result.failed_items[0].source_path,
            missing_session_path.to_string_lossy()
        );
        assert!(result.failed_items[0].error.contains("Session not found"));
        assert!(!existing_session_path.exists());
        assert!(!another_session_path.exists());
    }

    /// A `[projects]` trust entry, quoted the way Codex writes one (a literal
    /// string, so a Windows key does not need its backslashes escaped).
    fn codex_trust_entry(path: &str) -> String {
        format!("[projects.'{path}']\ntrust_level = \"trusted\"\n\n")
    }

    /// A rollout carrying a thread id and the working directory Codex recorded.
    fn codex_rollout_record(thread_id: &str, cwd: &std::path::Path) -> String {
        json!({
            "timestamp": "2026-09-25T10:00:00Z",
            "type": "session_meta",
            "payload": {
                "id": thread_id,
                "timestamp": "2026-09-25T10:00:00Z",
                "cwd": cwd.to_string_lossy().to_string(),
            }
        })
        .to_string()
    }

    /// The user-path regression for issue #400: deleting a Codex project-less
    /// chat can take its generated workspace and its `[projects]` trust entry,
    /// while a real project's directory and trust entry stay untouched.
    #[test]
    fn codex_cleanup_removes_the_scratch_workspace_and_trust_entry_only() {
        let test_root = TestDir::new("codex-cleanup-lifecycle");
        let codex_home = test_root.path().join("codex-home");
        let sessions_root = codex_home.join("sessions");

        // A project-less chat's workspace, exactly where Codex puts it.
        let workspace = test_root
            .path()
            .join("Documents")
            .join("Codex")
            .join("2026-09-25")
            .join("xi");
        fs::create_dir_all(&workspace).expect("failed to create scratch workspace");
        fs::write(workspace.join("note.md"), b"scratch").expect("failed to write workspace file");

        // A real project the user also trusts: neither may be touched.
        let project_dir = test_root.path().join("codex-project");
        fs::create_dir_all(&project_dir).expect("failed to create project dir");
        fs::write(project_dir.join("main.rs"), b"fn main() {}")
            .expect("failed to write project file");

        let config_path = codex_home.join("config.toml");
        write_text_file(
            &config_path,
            &format!(
                "{}{}",
                codex_trust_entry(&workspace.to_string_lossy()),
                codex_trust_entry(&project_dir.to_string_lossy())
            ),
        );

        let rollout = sessions_root
            .join("2026")
            .join("09")
            .join("25")
            .join("rollout-2026-09-25T10-00-00-01a08e7d-5f4b-7c31-9a20-6d3f11b91882.jsonl");
        write_text_file(
            &rollout,
            &codex_rollout_record("01a08e7d-5f4b-7c31-9a20-6d3f11b91882", &workspace),
        );

        let result = delete_session_blocking(
            single_context_set(ToolSessionContext::Codex {
                sessions_root: sessions_root.clone(),
                codex_home: Some(codex_home.clone()),
            }),
            rollout.to_string_lossy().to_string(),
            CodexCleanupOptions {
                remove_workspace: true,
                remove_trust_entry: true,
            },
        )
        .expect("delete should succeed");

        assert!(!rollout.exists());
        assert!(!workspace.exists(), "the scratch workspace should be gone");
        assert!(
            !test_root
                .path()
                .join("Documents")
                .join("Codex")
                .join("2026-09-25")
                .exists(),
            "the emptied date directory should be pruned"
        );
        assert!(
            test_root.path().join("Documents").join("Codex").exists(),
            "the Codex root itself stays"
        );
        assert!(
            project_dir.join("main.rs").exists(),
            "a real project directory must survive"
        );

        let written = fs::read_to_string(&config_path).expect("config should be readable");
        assert!(
            !written.contains(&workspace.to_string_lossy().to_string()),
            "the scratch trust entry should be gone: {written}"
        );
        assert!(
            written.contains(&project_dir.to_string_lossy().to_string()),
            "a real project's trust entry stays: {written}"
        );

        let cleanup = result.cleanup.expect("cleanup should be reported");
        assert_eq!(cleanup.removed_workspaces.len(), 1);
        assert_eq!(cleanup.removed_trust_keys.len(), 1);
        assert!(
            cleanup.failures.is_empty(),
            "unexpected failures: {:?}",
            cleanup.failures
        );
    }

    /// A workspace another rollout still records as its `cwd` is not residue:
    /// deleting one of two sessions that share it must leave it in place, and the
    /// reason must be reported.
    #[test]
    fn codex_cleanup_skips_a_workspace_another_session_still_uses() {
        let test_root = TestDir::new("codex-cleanup-shared-workspace");
        let codex_home = test_root.path().join("codex-home");
        let sessions_root = codex_home.join("sessions");
        let workspace = test_root
            .path()
            .join("Documents")
            .join("Codex")
            .join("2026-09-25")
            .join("shared");

        let context = ToolSessionContext::Codex {
            sessions_root: sessions_root.clone(),
            codex_home: Some(codex_home.clone()),
        };
        let first = sessions_root
            .join("2026")
            .join("09")
            .join("25")
            .join("rollout-2026-09-25T10-00-00-01a08e7d-5f4b-7c31-9a20-6d3f11b91882.jsonl");
        let second = sessions_root
            .join("2026")
            .join("09")
            .join("25")
            .join("rollout-2026-09-25T11-00-00-01a08e11-2c7d-7b55-8e10-4a9c77d20453.jsonl");
        write_text_file(
            &first,
            &codex_rollout_record("01a08e7d-5f4b-7c31-9a20-6d3f11b91882", &workspace),
        );
        write_text_file(
            &second,
            &codex_rollout_record("01a08e11-2c7d-7b55-8e10-4a9c77d20453", &workspace),
        );
        fs::create_dir_all(&workspace).expect("failed to create scratch workspace");

        let options = CodexCleanupOptions {
            remove_workspace: true,
            remove_trust_entry: true,
        };

        let result = delete_session_blocking(
            single_context_set(context.clone()),
            first.to_string_lossy().to_string(),
            options,
        )
        .expect("delete should succeed");
        let cleanup = result.cleanup.expect("cleanup should be reported");
        assert!(cleanup.removed_workspaces.is_empty());
        assert!(
            cleanup
                .skipped
                .iter()
                .any(|skip| skip.reason.contains("another Codex session")),
            "unexpected skips: {:?}",
            cleanup.skipped
        );
        assert!(workspace.exists(), "a shared workspace must survive");

        // Once the last session is gone the workspace is residue.
        let result = delete_session_blocking(
            single_context_set(context),
            second.to_string_lossy().to_string(),
            options,
        )
        .expect("delete should succeed");
        let cleanup = result.cleanup.expect("cleanup should be reported");
        assert_eq!(cleanup.removed_workspaces.len(), 1);
        assert!(!workspace.exists());
    }

    /// Auxiliary cleanup failures are reported on their own: the deletion itself
    /// already succeeded and must not be reported as a failure.
    #[test]
    fn codex_cleanup_failure_does_not_fail_the_delete() {
        let test_root = TestDir::new("codex-cleanup-failure");
        let codex_home = test_root.path().join("codex-home");
        let sessions_root = codex_home.join("sessions");
        let workspace = test_root
            .path()
            .join("Documents")
            .join("Codex")
            .join("2026-09-25")
            .join("xi");
        fs::create_dir_all(&workspace).expect("failed to create scratch workspace");

        // An unparsable config.toml: the trust entry cannot be resolved.
        write_text_file(
            &codex_home.join("config.toml"),
            "this is not = valid toml\n",
        );

        let rollout = sessions_root
            .join("2026")
            .join("09")
            .join("25")
            .join("rollout-2026-09-25T10-00-00-01a08e7d-5f4b-7c31-9a20-6d3f11b91882.jsonl");
        write_text_file(
            &rollout,
            &codex_rollout_record("01a08e7d-5f4b-7c31-9a20-6d3f11b91882", &workspace),
        );

        let result = delete_session_blocking(
            single_context_set(ToolSessionContext::Codex {
                sessions_root,
                codex_home: Some(codex_home),
            }),
            rollout.to_string_lossy().to_string(),
            CodexCleanupOptions {
                remove_workspace: true,
                remove_trust_entry: true,
            },
        )
        .expect("the session delete itself must succeed");

        assert!(!rollout.exists());
        assert!(!workspace.exists(), "workspace removal is independent");

        let cleanup = result.cleanup.expect("cleanup should be reported");
        assert_eq!(cleanup.removed_workspaces.len(), 1);
        assert!(
            !cleanup.failures.is_empty(),
            "the unparsable config must be reported"
        );
    }

    /// The batch path reads its cleanup targets from the same rollouts it is
    /// about to delete, so a bulk delete has to clean up exactly as completely as
    /// a single one.
    #[test]
    fn codex_cleanup_runs_for_a_bulk_delete() {
        let test_root = TestDir::new("codex-cleanup-bulk");
        let codex_home = test_root.path().join("codex-home");
        let sessions_root = codex_home.join("sessions");
        let date_dir = test_root
            .path()
            .join("Documents")
            .join("Codex")
            .join("2026-09-25");
        let first_workspace = date_dir.join("xi");
        let second_workspace = date_dir.join("yi");
        fs::create_dir_all(&first_workspace).expect("failed to create scratch workspace");
        fs::create_dir_all(&second_workspace).expect("failed to create scratch workspace");

        let config_path = codex_home.join("config.toml");
        write_text_file(
            &config_path,
            &format!(
                "{}{}",
                codex_trust_entry(&first_workspace.to_string_lossy()),
                codex_trust_entry(&second_workspace.to_string_lossy())
            ),
        );

        let first = sessions_root
            .join("2026")
            .join("09")
            .join("25")
            .join("rollout-2026-09-25T10-00-00-01a08e7d-5f4b-7c31-9a20-6d3f11b91882.jsonl");
        let second = sessions_root
            .join("2026")
            .join("09")
            .join("25")
            .join("rollout-2026-09-25T11-00-00-01a08e11-2c7d-7b55-8e10-4a9c77d20453.jsonl");
        write_text_file(
            &first,
            &codex_rollout_record("01a08e7d-5f4b-7c31-9a20-6d3f11b91882", &first_workspace),
        );
        write_text_file(
            &second,
            &codex_rollout_record("01a08e11-2c7d-7b55-8e10-4a9c77d20453", &second_workspace),
        );

        let result = delete_sessions_blocking(
            single_context_set(ToolSessionContext::Codex {
                sessions_root,
                codex_home: Some(codex_home),
            }),
            vec![
                first.to_string_lossy().to_string(),
                second.to_string_lossy().to_string(),
            ],
            CodexCleanupOptions {
                remove_workspace: true,
                remove_trust_entry: true,
            },
        );

        assert_eq!(result.deleted_count, 2);
        assert!(!first_workspace.exists(), "the first workspace should go");
        assert!(!second_workspace.exists(), "the second workspace should go");
        assert!(
            !date_dir.exists(),
            "the emptied date directory should be pruned"
        );

        let cleanup = result.cleanup.expect("cleanup should be reported");
        assert_eq!(cleanup.removed_workspaces.len(), 2);
        assert_eq!(cleanup.removed_trust_keys.len(), 2);
        assert!(
            cleanup.failures.is_empty(),
            "unexpected failures: {:?}",
            cleanup.failures
        );

        let written = fs::read_to_string(&config_path).expect("config should be readable");
        assert!(
            !written.contains("Codex"),
            "both trust entries should be gone: {written}"
        );
    }

    /// A session another thread replays from must be reported as a per-item failure
    /// rather than aborting the whole batch.
    #[test]
    fn delete_sessions_blocking_reports_a_referenced_session_as_a_failure() {
        let test_root = TestDir::new("codex-bulk-delete-referenced");
        let sessions_root = test_root.path().join("codex-home").join("sessions");
        let thread_id = "01a08e7d-5f4b-7c31-9a20-6d3f11b91882";
        let other_id = "01a08e11-2c7d-7b55-8e10-4a9c77d20453";

        let referenced = sessions_root
            .join("2026")
            .join("09")
            .join("11")
            .join(format!("rollout-2026-09-11T10-00-00-{thread_id}.jsonl"));
        let dependent = sessions_root
            .join("2026")
            .join("09")
            .join("17")
            .join(format!("rollout-2026-09-17T09-00-00-{other_id}.jsonl"));
        let deletable = sessions_root
            .join("2026")
            .join("09")
            .join("17")
            .join("rollout-2026-09-17T10-00-00-01a08e99-0000-7c31-9a20-6d3f11b91882.jsonl");

        write_codex_rollout(&referenced, thread_id, "2026-09-11T10:00:00Z");
        write_codex_rollout(
            &deletable,
            "01a08e99-0000-7c31-9a20-6d3f11b91882",
            "2026-09-17T10:00:00Z",
        );
        // The dependent thread keeps its history in the rollout above.
        write_text_file(
            &dependent,
            &json!({
                "timestamp": "2026-09-17T09:00:00Z",
                "type": "session_meta",
                "payload": {
                    "id": other_id,
                    "cwd": "/tmp/project",
                    "history_mode": "paginated",
                    "history_base": {
                        "thread_id": thread_id,
                        "end_ordinal_exclusive": 2,
                        "end_byte_offset": 128,
                    },
                }
            })
            .to_string(),
        );

        let result = delete_sessions_blocking(
            single_context_set(ToolSessionContext::Codex {
                sessions_root: sessions_root.clone(),
                codex_home: None,
            }),
            vec![
                referenced.to_string_lossy().to_string(),
                deletable.to_string_lossy().to_string(),
            ],
            CodexCleanupOptions::default(),
        );

        assert_eq!(result.deleted_count, 1, "the unrelated session still goes");
        assert_eq!(result.failed_items.len(), 1);
        assert_eq!(
            result.failed_items[0].source_path,
            referenced.to_string_lossy()
        );
        assert!(result.failed_items[0]
            .error
            .contains("still used as history"));
        assert!(
            referenced.exists(),
            "a refused delete must not remove files"
        );
        assert!(!deletable.exists());
    }

    #[test]
    fn export_sessions_blocking_exports_selected_codex_sessions_with_partial_result() {
        let test_root = TestDir::new("codex-bulk-export");
        let project_dir = test_root.path().join("codex-project");
        fs::create_dir_all(&project_dir).expect("failed to create codex project dir");

        let sessions_root = test_root.path().join("codex-home").join("sessions");
        let first_session_path = sessions_root
            .join("2026")
            .join("04")
            .join("22")
            .join("rollout-2026-04-22T10-00-00-session-a.jsonl");
        let second_session_path = sessions_root
            .join("2026")
            .join("04")
            .join("22")
            .join("rollout-2026-04-22T10-05-00-session-b.jsonl");

        write_text_file(
            &first_session_path,
            &json!({
                "timestamp": "2026-04-22T10:00:00Z",
                "type": "session_meta",
                "payload": {
                    "id": "session-a",
                    "timestamp": "2026-04-22T10:00:00Z",
                    "cwd": project_dir.to_string_lossy().to_string(),
                }
            })
            .to_string(),
        );
        write_text_file(
            &second_session_path,
            &json!({
                "timestamp": "2026-04-22T10:05:00Z",
                "type": "session_meta",
                "payload": {
                    "id": "session-b",
                    "timestamp": "2026-04-22T10:05:00Z",
                    "cwd": project_dir.to_string_lossy().to_string(),
                }
            })
            .to_string(),
        );

        let missing_session_path = sessions_root
            .join("2026")
            .join("04")
            .join("22")
            .join("rollout-2026-04-22T10-10-00-session-missing.jsonl");
        let export_dir = test_root.path().join("exports");
        let context = ToolSessionContext::Codex {
            sessions_root: sessions_root.clone(),
            codex_home: None,
        };

        let result = export_sessions_blocking(
            single_context_set(context),
            "codex".to_string(),
            vec![
                first_session_path.to_string_lossy().to_string(),
                missing_session_path.to_string_lossy().to_string(),
                second_session_path.to_string_lossy().to_string(),
            ],
            export_dir.to_string_lossy().to_string(),
            "ai_toolbox".to_string(),
        )
        .expect("bulk export should complete with partial result");

        assert_eq!(result.exported_count, 2);
        assert_eq!(result.exported_items.len(), 2);
        assert_eq!(result.failed_items.len(), 1);
        assert_eq!(
            result.failed_items[0].source_path,
            missing_session_path.to_string_lossy()
        );
        assert!(result.failed_items[0].error.contains("Session not found"));

        for exported_item in result.exported_items {
            let exported_file = read_json_file(Path::new(&exported_item.export_path));
            assert_eq!(
                exported_file.get("schema"),
                Some(&Value::String(EXPORT_SCHEMA_NAME.to_string()))
            );
            assert_eq!(
                exported_file.get("version"),
                Some(&Value::Number(serde_json::Number::from(
                    EXPORT_SCHEMA_VERSION
                )))
            );
            assert_eq!(
                exported_file.get("tool"),
                Some(&Value::String("codex".to_string()))
            );
            assert_eq!(
                exported_file.pointer("/nativeSnapshot/format"),
                Some(&Value::String(SNAPSHOT_FORMAT_CODEX.to_string()))
            );
        }
    }

    #[test]
    fn delete_session_blocking_deletes_opencode_orphan_message_path_without_prescan() {
        let test_root = TestDir::new("opencode-direct-delete");
        let open_code_env = OpenCodeEnv::new(test_root.path(), "opencode-direct-delete-env");
        let data_root = open_code_env.data_root();
        let storage_root = data_root.join("storage");
        let session_id = "ses_direct_delete_orphan";
        let message_id = "msg_direct_delete_orphan";
        let message_dir = storage_root.join("message").join(session_id);
        let message_file = message_dir.join(format!("{message_id}.json"));
        let part_file = storage_root
            .join("part")
            .join(message_id)
            .join("prt_direct_delete_orphan.json");

        fs::create_dir_all(&message_dir).expect("failed to create opencode message dir");
        if let Some(parent) = part_file.parent() {
            fs::create_dir_all(parent).expect("failed to create opencode part dir");
        }

        write_text_file(
            &message_file,
            &format!(r#"{{"id":"{message_id}","role":"user","time":{{"created":1}}}}"#),
        );
        write_text_file(&part_file, r#"{"type":"text","text":"delete me"}"#);

        let context = ToolSessionContext::OpenCode {
            runtime_location: RuntimeLocationInfo {
                mode: crate::coding::runtime_location::RuntimeLocationMode::LocalWindows,
                source: "test".to_string(),
                host_path: open_code_env
                    .xdg_config_home
                    .join("opencode")
                    .join("opencode.jsonc"),
                wsl: None,
            },
            config_path: open_code_env
                .xdg_config_home
                .join("opencode")
                .join("opencode.jsonc"),
            data_root: data_root.clone(),
            state_root: open_code_env.xdg_state_home.join("opencode"),
            sqlite_db_path: open_code_env.sqlite_db_path(),
        };

        delete_session_blocking(
            single_context_set(context),
            message_dir.to_string_lossy().to_string(),
            CodexCleanupOptions::default(),
        )
        .expect("opencode direct delete should succeed without prescan");

        assert!(
            !message_dir.exists(),
            "opencode message directory should be removed"
        );
        assert!(!part_file.exists(), "opencode part file should be removed");
    }

    #[test]
    fn delete_session_blocking_treats_missing_opencode_session_as_idempotent_success() {
        let test_root = TestDir::new("opencode-delete-missing");
        let open_code_env = OpenCodeEnv::new(test_root.path(), "opencode-delete-missing-env");
        let missing_message_dir = open_code_env
            .data_root()
            .join("storage")
            .join("message")
            .join("ses_missing_delete_target");

        let context = ToolSessionContext::OpenCode {
            runtime_location: RuntimeLocationInfo {
                mode: crate::coding::runtime_location::RuntimeLocationMode::LocalWindows,
                source: "test".to_string(),
                host_path: open_code_env
                    .xdg_config_home
                    .join("opencode")
                    .join("opencode.jsonc"),
                wsl: None,
            },
            config_path: open_code_env
                .xdg_config_home
                .join("opencode")
                .join("opencode.jsonc"),
            data_root: open_code_env.data_root(),
            state_root: open_code_env.xdg_state_home.join("opencode"),
            sqlite_db_path: open_code_env.sqlite_db_path(),
        };

        delete_session_blocking(
            single_context_set(context),
            missing_message_dir.to_string_lossy().to_string(),
            CodexCleanupOptions::default(),
        )
        .expect("missing opencode delete should remain idempotent");
    }

    #[test]
    fn validate_exported_session_file_accepts_tool_aliases() {
        let exported_file = ExportedSessionFile {
            version: EXPORT_SCHEMA_VERSION,
            schema: EXPORT_SCHEMA_NAME.to_string(),
            tool: "claude_code".to_string(),
            exported_at: "2026-03-31T00:00:00Z".to_string(),
            meta: SessionMeta {
                provider_id: "claudecode".to_string(),
                session_id: "session-1".to_string(),
                title: None,
                summary: None,
                project_dir: None,
                created_at: None,
                last_active_at: None,
                source_path: "/tmp/session.jsonl".to_string(),
                resume_command: None,
                runtime_source: None,
                runtime_distro: None,
            },
            normalized_messages: Vec::new(),
            native_snapshot: NativeSnapshot {
                format: SNAPSHOT_FORMAT_CLAUDE_CODE.to_string(),
                payload: json!({}),
            },
        };

        let validation_result = validate_exported_session_file(&exported_file, "claudecode");

        assert!(validation_result.is_ok());
    }

    fn verify_codex_round_trip(test_root: &Path) {
        let session_id = "11111111-2222-3333-4444-555555555555";
        let thread_name = "Named Codex Session";
        let project_dir = test_root.join("codex-project");
        fs::create_dir_all(&project_dir).expect("failed to create codex project dir");

        let export_sessions_root = test_root.join("codex-export").join("sessions");
        let source_path = export_sessions_root
            .join("2026")
            .join("03")
            .join("31")
            .join(format!("rollout-2026-03-31T10-00-00-{session_id}.jsonl"));
        write_text_file(
            &source_path,
            &[
                json!({
                    "timestamp": "2026-03-31T10:00:00Z",
                    "type": "session_meta",
                    "payload": {
                        "id": session_id,
                        "timestamp": "2026-03-31T10:00:00Z",
                        "cwd": project_dir.to_string_lossy().to_string(),
                    }
                })
                .to_string(),
                json!({
                    "timestamp": "2026-03-31T10:00:01Z",
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": [
                            {
                                "type": "input_text",
                                "text": "Codex round trip prompt"
                            }
                        ]
                    }
                })
                .to_string(),
                json!({
                    "timestamp": "2026-03-31T10:00:02Z",
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "assistant",
                        "content": [
                            {
                                "type": "output_text",
                                "text": "Codex round trip reply"
                            }
                        ]
                    }
                })
                .to_string(),
            ]
            .join("\n"),
        );
        write_text_file(
            &test_root.join("codex-export").join("session_index.jsonl"),
            &format!(
                "{{\"id\":\"{session_id}\",\"thread_name\":\"{thread_name}\",\"updated_at\":\"2026-03-31T10:05:00Z\"}}\n"
            ),
        );

        let export_file = test_root.join("codex-session-export.json");
        let export_context = ToolSessionContext::Codex {
            sessions_root: export_sessions_root.clone(),
            codex_home: None,
        };
        export_session_blocking(
            single_context_set(export_context),
            "codex".to_string(),
            source_path.to_string_lossy().to_string(),
            export_file.to_string_lossy().to_string(),
            "ai_toolbox".to_string(),
        )
        .expect("codex export should succeed");

        let exported_file = read_json_file(&export_file);
        assert_eq!(
            exported_file.get("tool"),
            Some(&Value::String("codex".to_string()))
        );
        assert_eq!(
            exported_file.get("version"),
            Some(&Value::Number(serde_json::Number::from(2_u8)))
        );
        assert_eq!(
            exported_file.pointer("/nativeSnapshot/format"),
            Some(&Value::String("codex-jsonl".to_string()))
        );
        assert_eq!(
            exported_file.pointer("/nativeSnapshot/payload/sessionIndexEntry/thread_name"),
            Some(&Value::String(thread_name.to_string()))
        );

        let import_sessions_root = test_root.join("codex-import").join("sessions");
        fs::create_dir_all(&import_sessions_root).expect("failed to create codex import root");
        let import_context = ToolSessionContext::Codex {
            sessions_root: import_sessions_root.clone(),
            codex_home: None,
        };
        import_session_blocking(
            import_context.clone(),
            "codex".to_string(),
            export_file.to_string_lossy().to_string(),
        )
        .expect("codex import should succeed");

        let imported_sessions = codex::scan_sessions(&import_sessions_root);
        let imported_session = imported_sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .expect("codex imported session should exist");
        assert_project_dir_eq(imported_session.project_dir.as_deref(), &project_dir);
        assert_eq!(imported_session.title.as_deref(), Some(thread_name));

        let imported_messages = codex::load_messages(Path::new(&imported_session.source_path))
            .expect("load codex messages");
        assert_eq!(imported_messages.len(), 2);
        assert_eq!(imported_messages[0].content, "Codex round trip prompt");
        assert_eq!(imported_messages[1].content, "Codex round trip reply");

        let imported_session_index =
            read_text_file(&test_root.join("codex-import").join("session_index.jsonl"));
        assert!(imported_session_index.contains(session_id));
        assert!(imported_session_index.contains(thread_name));

        let duplicate_error = import_session_blocking(
            import_context,
            "codex".to_string(),
            export_file.to_string_lossy().to_string(),
        )
        .expect_err("duplicate codex import should fail");
        assert!(duplicate_error.contains("already exists"));
    }

    fn verify_claude_code_round_trip(test_root: &Path) {
        let session_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let project_dir = test_root.join("claude-project");
        fs::create_dir_all(&project_dir).expect("failed to create claude project dir");

        let export_projects_root = test_root.join("claude-export").join("projects");
        let source_project_dir = export_projects_root.join("project-alpha");
        let source_path = source_project_dir.join(format!("{session_id}.jsonl"));
        write_text_file(
            &source_path,
            &[
                json!({
                    "parentUuid": Value::Null,
                    "isSidechain": false,
                    "userType": "external",
                    "cwd": project_dir.to_string_lossy().to_string(),
                    "sessionId": session_id,
                    "version": "2.1.39",
                    "type": "user",
                    "message": {
                        "role": "user",
                        "content": "Claude round trip prompt"
                    },
                    "uuid": "user-msg-1",
                    "timestamp": "2026-03-31T10:10:00Z"
                })
                .to_string(),
                json!({
                    "parentUuid": "user-msg-1",
                    "isSidechain": false,
                    "userType": "external",
                    "cwd": project_dir.to_string_lossy().to_string(),
                    "sessionId": session_id,
                    "version": "2.1.39",
                    "type": "assistant",
                    "message": {
                        "role": "assistant",
                        "content": "Claude round trip reply"
                    },
                    "uuid": "assistant-msg-1",
                    "timestamp": "2026-03-31T10:10:01Z"
                })
                .to_string(),
            ]
            .join("\n"),
        );

        let export_file = test_root.join("claude-session-export.json");
        let export_context = ToolSessionContext::ClaudeCode {
            projects_root: export_projects_root.clone(),
        };
        export_session_blocking(
            single_context_set(export_context),
            "claudecode".to_string(),
            source_path.to_string_lossy().to_string(),
            export_file.to_string_lossy().to_string(),
            "ai_toolbox".to_string(),
        )
        .expect("claude export should succeed");

        let exported_file = read_json_file(&export_file);
        assert_eq!(
            exported_file.get("tool"),
            Some(&Value::String("claudecode".to_string()))
        );
        assert_eq!(
            exported_file.pointer("/nativeSnapshot/format"),
            Some(&Value::String("claudecode-project-session".to_string()))
        );

        let import_projects_root = test_root.join("claude-import").join("projects");
        fs::create_dir_all(&import_projects_root).expect("failed to create claude import root");
        let import_context = ToolSessionContext::ClaudeCode {
            projects_root: import_projects_root.clone(),
        };
        import_session_blocking(
            import_context.clone(),
            "claudecode".to_string(),
            export_file.to_string_lossy().to_string(),
        )
        .expect("claude import should succeed");

        let imported_sessions = claude_code::scan_sessions(&import_projects_root);
        let imported_session = imported_sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .expect("claude imported session should exist");
        assert_project_dir_eq(imported_session.project_dir.as_deref(), &project_dir);

        let imported_messages =
            claude_code::load_messages(Path::new(&imported_session.source_path))
                .expect("load claude messages");
        assert_eq!(imported_messages.len(), 2);
        assert_eq!(imported_messages[0].content, "Claude round trip prompt");
        assert_eq!(imported_messages[1].content, "Claude round trip reply");

        let sessions_index_path = Path::new(&imported_session.source_path)
            .parent()
            .expect("claude imported project dir")
            .join("sessions-index.json");
        let sessions_index = read_json_file(&sessions_index_path);
        let entries = sessions_index
            .get("entries")
            .and_then(Value::as_array)
            .expect("claude sessions index entries");
        let imported_entry = entries
            .iter()
            .find(|entry| entry.get("sessionId").and_then(Value::as_str) == Some(session_id))
            .expect("claude sessions index should contain imported session");
        assert_eq!(
            imported_entry.get("fullPath").and_then(Value::as_str),
            Some(imported_session.source_path.as_str())
        );

        let duplicate_error = import_session_blocking(
            import_context,
            "claudecode".to_string(),
            export_file.to_string_lossy().to_string(),
        )
        .expect_err("duplicate claude import should fail");
        assert!(duplicate_error.contains("already exists"));
    }

    fn verify_opencode_round_trip(test_root: &Path) {
        let _env_lock = crate::coding::test_env::lock();
        let session_id = "ses_1234567890abABCDEFGHIJKLMN";
        let message_id = "msg_1234567890abABCDEFGHIJKLMN";
        let part_id = "prt_1234567890abABCDEFGHIJKLMN";
        let project_dir = test_root.join("opencode-project");
        fs::create_dir_all(&project_dir).expect("failed to create opencode project dir");
        let opencode_project_path = project_dir
            .strip_prefix(std::env::temp_dir())
            .unwrap_or(&project_dir)
            .to_string_lossy()
            .replace('\\', "/");

        let official_export_json = json!({
            "info": {
                "id": session_id,
                "slug": "opencode-round-trip",
                "projectID": "global",
                "directory": project_dir.to_string_lossy().to_string(),
                "path": opencode_project_path,
                "title": "OpenCode Round Trip",
                "version": "0.0.0",
                "time": {
                    "created": 1710000000000_i64,
                    "updated": 1710000005000_i64
                }
            },
            "messages": [
                {
                    "info": {
                        "id": message_id,
                        "sessionID": session_id,
                        "role": "user",
                        "time": {
                            "created": 1710000000000_i64
                        },
                        "agent": "build",
                        "model": {
                            "providerID": "openai",
                            "modelID": "gpt-5"
                        }
                    },
                    "parts": [
                        {
                            "id": part_id,
                            "sessionID": session_id,
                            "messageID": message_id,
                            "type": "text",
                            "text": "OpenCode round trip prompt"
                        }
                    ]
                }
            ]
        });
        let export_env = OpenCodeEnv::new(test_root, "opencode-export-env");
        let reads_v2 = prepare_opencode_env_generation(&export_env);
        seed_opencode_official_export(&export_env, &official_export_json, session_id, &project_dir);

        let export_data_root = export_env.data_root();
        let export_runtime_location = RuntimeLocationInfo {
            mode: crate::coding::runtime_location::RuntimeLocationMode::LocalWindows,
            source: "test".to_string(),
            host_path: export_env
                .xdg_config_home
                .join("opencode")
                .join("opencode.jsonc"),
            wsl: None,
        };
        let export_context = ToolSessionContext::OpenCode {
            runtime_location: export_runtime_location,
            config_path: export_env
                .xdg_config_home
                .join("opencode")
                .join("opencode.jsonc"),
            data_root: export_data_root.clone(),
            state_root: export_env.xdg_state_home.join("opencode"),
            sqlite_db_path: export_env.sqlite_db_path(),
        };
        let source_session =
            open_code::scan_sessions(&export_data_root, &export_env.sqlite_db_path(), reads_v2)
                .into_iter()
                .find(|session| session.session_id == session_id)
                .expect("opencode source session should exist");

        let export_file = test_root.join("opencode-session-export.json");
        let export_env_guards = export_env.apply_process_env();
        export_session_blocking(
            single_context_set(export_context),
            "opencode".to_string(),
            source_session.source_path.clone(),
            export_file.to_string_lossy().to_string(),
            "ai_toolbox".to_string(),
        )
        .expect("opencode export should succeed");
        drop(export_env_guards);

        let exported_file = read_json_file(&export_file);
        assert_eq!(
            exported_file.get("tool"),
            Some(&Value::String("opencode".to_string()))
        );
        assert_eq!(
            exported_file.pointer("/nativeSnapshot/format"),
            Some(&Value::String("opencode-official-export".to_string()))
        );
        let exported_official_export_raw = exported_file
            .pointer("/nativeSnapshot/payload/officialExportRaw")
            .and_then(Value::as_str)
            .expect("opencode export should include officialExportRaw");
        let mut exported_official_export_json: Value =
            serde_json::from_str(exported_official_export_raw)
                .expect("parse exported official export raw json");
        if reads_v2 {
            // 2.x rewrites the payload into its own transfer schema, so assert the
            // content the round trip has to preserve instead of the exact document.
            assert_eq!(
                exported_official_export_json
                    .pointer("/info/id")
                    .and_then(Value::as_str),
                Some(session_id)
            );
            assert_eq!(
                exported_official_export_json
                    .pointer("/messages/0/type")
                    .and_then(Value::as_str),
                Some("user")
            );
            assert_eq!(
                exported_official_export_json
                    .pointer("/messages/0/text")
                    .and_then(Value::as_str),
                Some("OpenCode round trip prompt")
            );
        } else {
            let mut expected_official_export_json = official_export_json.clone();
            normalize_opencode_official_export_defaults(&mut exported_official_export_json);
            normalize_opencode_official_export_defaults(&mut expected_official_export_json);
            assert_eq!(exported_official_export_json, expected_official_export_json);
        }

        let import_env = OpenCodeEnv::new(test_root, "opencode-import-env");
        let import_reads_v2 = prepare_opencode_env_generation(&import_env);
        let import_runtime_location = RuntimeLocationInfo {
            mode: crate::coding::runtime_location::RuntimeLocationMode::LocalWindows,
            source: "test".to_string(),
            host_path: import_env
                .xdg_config_home
                .join("opencode")
                .join("opencode.jsonc"),
            wsl: None,
        };
        let import_context = ToolSessionContext::OpenCode {
            runtime_location: import_runtime_location,
            config_path: import_env
                .xdg_config_home
                .join("opencode")
                .join("opencode.jsonc"),
            data_root: import_env.data_root(),
            state_root: import_env.xdg_state_home.join("opencode"),
            sqlite_db_path: import_env.sqlite_db_path(),
        };
        let import_env_guards = import_env.apply_process_env();
        import_session_blocking(
            import_context.clone(),
            "opencode".to_string(),
            export_file.to_string_lossy().to_string(),
        )
        .expect("opencode import should succeed");
        drop(import_env_guards);

        let imported_sessions = open_code::scan_sessions(
            &import_env.data_root(),
            &import_env.sqlite_db_path(),
            import_reads_v2,
        );
        let imported_session = imported_sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .expect("opencode imported session should exist");
        assert_project_dir_eq(imported_session.project_dir.as_deref(), &project_dir);

        let imported_messages =
            open_code::load_messages(&imported_session.source_path, import_reads_v2)
                .expect("load opencode messages");
        assert_eq!(imported_messages.len(), 1);
        assert_eq!(imported_messages[0].content, "OpenCode round trip prompt");

        let exported_after_import =
            run_opencode_command(&import_env, &project_dir, &["export", session_id]);
        let exported_after_import_json: Value =
            serde_json::from_str(&exported_after_import).expect("parse opencode exported json");
        assert_eq!(
            exported_after_import_json
                .pointer("/info/id")
                .and_then(Value::as_str),
            Some(session_id)
        );
        let exported_after_import_text = if import_reads_v2 {
            exported_after_import_json.pointer("/messages/0/text")
        } else {
            exported_after_import_json.pointer("/messages/0/parts/0/text")
        };
        assert_eq!(
            exported_after_import_text.and_then(Value::as_str),
            Some("OpenCode round trip prompt")
        );

        let duplicate_import_guards = import_env.apply_process_env();
        let duplicate_error = import_session_blocking(
            import_context,
            "opencode".to_string(),
            export_file.to_string_lossy().to_string(),
        )
        .expect_err("duplicate opencode import should fail");
        drop(duplicate_import_guards);
        assert!(duplicate_error.contains("already exists"));
    }

    #[test]
    fn opencode_import_accepts_raw_official_export_snapshot() {
        if skip_when_opencode_cli_missing("opencode_import_accepts_raw_official_export_snapshot") {
            return;
        }
        let _env_lock = crate::coding::test_env::lock();
        let test_root = TestDir::new("opencode-raw-import");
        let session_id = "ses_1234567890abRAWRAWRAWRAWRA";
        let message_id = "msg_1234567890abRAWRAWRAWRAWRA";
        let part_id = "prt_1234567890abRAWRAWRAWRAWRA";
        let project_dir = test_root.path().join("opencode-project");
        fs::create_dir_all(&project_dir).expect("failed to create opencode project dir");

        let official_export_json = json!({
            "info": {
                "id": session_id,
                "slug": "opencode-raw-import",
                "projectID": "global",
                "directory": project_dir.to_string_lossy().to_string(),
                "title": "OpenCode Raw Import",
                "version": "0.0.0",
                "time": {
                    "created": 1710000000000_i64,
                    "updated": 1710000005000_i64
                }
            },
            "messages": [
                {
                    "info": {
                        "id": message_id,
                        "sessionID": session_id,
                        "role": "user",
                        "time": {
                            "created": 1710000000000_i64
                        },
                        "agent": "build",
                        "model": {
                            "providerID": "openai",
                            "modelID": "gpt-5"
                        }
                    },
                    "parts": [
                        {
                            "id": part_id,
                            "sessionID": session_id,
                            "messageID": message_id,
                            "type": "text",
                            "text": "OpenCode raw import prompt"
                        }
                    ]
                }
            ]
        });
        let official_export_raw =
            serde_json::to_string_pretty(&official_export_json).expect("serialize raw export");

        let export_file = test_root.path().join("opencode-raw-export.json");
        write_text_file(
            &export_file,
            &serde_json::to_string_pretty(&json!({
                "version": EXPORT_SCHEMA_VERSION,
                "schema": EXPORT_SCHEMA_NAME,
                "tool": "opencode",
                "exportedAt": "2026-04-09T00:00:00Z",
                "meta": {
                    "providerId": "opencode",
                    "sessionId": session_id,
                    "title": "OpenCode Raw Import",
                    "summary": Value::Null,
                    "projectDir": project_dir.to_string_lossy().to_string(),
                    "createdAt": 1710000000000_i64,
                    "lastActiveAt": 1710000005000_i64,
                    "sourcePath": format!("sqlite:{}:{session_id}", test_root.path().join("unused.db").display()),
                    "resumeCommand": Value::Null
                },
                "normalizedMessages": [
                    {
                        "role": "user",
                        "content": "OpenCode raw import prompt",
                        "ts": 1710000000000_i64
                    }
                ],
                "nativeSnapshot": {
                    "format": SNAPSHOT_FORMAT_OPENCODE,
                    "payload": {
                        "sessionId": session_id,
                        "officialExportRaw": official_export_raw
                    }
                }
            }))
            .expect("serialize raw import exported session file"),
        );

        let import_env = OpenCodeEnv::new(test_root.path(), "opencode-raw-import-env");
        let reads_v2 = prepare_opencode_env_generation(&import_env);
        let import_context = ToolSessionContext::OpenCode {
            runtime_location: RuntimeLocationInfo {
                mode: crate::coding::runtime_location::RuntimeLocationMode::LocalWindows,
                source: "test".to_string(),
                host_path: import_env
                    .xdg_config_home
                    .join("opencode")
                    .join("opencode.jsonc"),
                wsl: None,
            },
            config_path: import_env
                .xdg_config_home
                .join("opencode")
                .join("opencode.jsonc"),
            data_root: import_env.data_root(),
            state_root: import_env.xdg_state_home.join("opencode"),
            sqlite_db_path: import_env.sqlite_db_path(),
        };

        let import_env_guards = import_env.apply_process_env();
        import_session_blocking(
            import_context,
            "opencode".to_string(),
            export_file.to_string_lossy().to_string(),
        )
        .expect("raw official export import should succeed");
        drop(import_env_guards);

        let imported_sessions = open_code::scan_sessions(
            &import_env.data_root(),
            &import_env.sqlite_db_path(),
            reads_v2,
        );
        let imported_session = imported_sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .expect("opencode imported session should exist");
        assert_project_dir_eq(imported_session.project_dir.as_deref(), &project_dir);

        let imported_messages = open_code::load_messages(&imported_session.source_path, reads_v2)
            .expect("load opencode raw-import messages");
        assert_eq!(imported_messages.len(), 1);
        assert_eq!(imported_messages[0].content, "OpenCode raw import prompt");
    }

    #[test]
    fn opencode_import_recovers_from_truncated_official_export_raw() {
        if skip_when_opencode_cli_missing(
            "opencode_import_recovers_from_truncated_official_export_raw",
        ) {
            return;
        }
        let _env_lock = crate::coding::test_env::lock();
        let test_root = TestDir::new("opencode-truncated-raw-import");
        let session_id = "ses_1234567890abTRUNCATEDRAW001";
        let project_dir = test_root.path().join("opencode-project");
        fs::create_dir_all(&project_dir).expect("failed to create opencode project dir");

        let export_file = test_root.path().join("opencode-truncated-raw-export.json");
        write_text_file(
            &export_file,
            &serde_json::to_string_pretty(&json!({
                "version": EXPORT_SCHEMA_VERSION,
                "schema": EXPORT_SCHEMA_NAME,
                "tool": "opencode",
                "exportedAt": "2026-04-09T00:00:00Z",
                "meta": {
                    "providerId": "opencode",
                    "sessionId": session_id,
                    "title": "Recovered Import",
                    "summary": "Recovered Import",
                    "projectDir": project_dir.to_string_lossy().to_string(),
                    "createdAt": 1710000000000_i64,
                    "lastActiveAt": 1710000005000_i64,
                    "sourcePath": format!("sqlite:{}:{session_id}", test_root.path().join("unused.db").display()),
                    "resumeCommand": Value::Null
                },
                "normalizedMessages": [
                    {
                        "role": "user",
                        "content": "Recovered import prompt",
                        "ts": 1710000000000_i64
                    },
                    {
                        "role": "assistant",
                        "content": "Recovered import answer",
                        "ts": 1710000005000_i64
                    }
                ],
                "nativeSnapshot": {
                    "format": SNAPSHOT_FORMAT_OPENCODE,
                    "payload": {
                        "sessionId": session_id,
                        "officialExportRaw": "{\n  \"info\": {\n    \"id\": \"ses_1234567890abTRUNCATEDRAW001\",\n    \"title\": \"Broken"
                    }
                }
            }))
            .expect("serialize truncated raw import exported session file"),
        );

        let import_env = OpenCodeEnv::new(test_root.path(), "opencode-truncated-raw-import-env");
        let reads_v2 = prepare_opencode_env_generation(&import_env);
        let import_context = ToolSessionContext::OpenCode {
            runtime_location: RuntimeLocationInfo {
                mode: crate::coding::runtime_location::RuntimeLocationMode::LocalWindows,
                source: "test".to_string(),
                host_path: import_env
                    .xdg_config_home
                    .join("opencode")
                    .join("opencode.jsonc"),
                wsl: None,
            },
            config_path: import_env
                .xdg_config_home
                .join("opencode")
                .join("opencode.jsonc"),
            data_root: import_env.data_root(),
            state_root: import_env.xdg_state_home.join("opencode"),
            sqlite_db_path: import_env.sqlite_db_path(),
        };

        let import_env_guards = import_env.apply_process_env();
        import_session_blocking(
            import_context,
            "opencode".to_string(),
            export_file.to_string_lossy().to_string(),
        )
        .expect("truncated official export raw should be recovered during import");
        drop(import_env_guards);

        let imported_sessions = open_code::scan_sessions(
            &import_env.data_root(),
            &import_env.sqlite_db_path(),
            reads_v2,
        );
        let imported_session = imported_sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .expect("recovered opencode imported session should exist");
        assert_eq!(imported_session.title.as_deref(), Some("Recovered Import"));

        let imported_messages = open_code::load_messages(&imported_session.source_path, reads_v2)
            .expect("load recovered opencode messages");
        assert_eq!(imported_messages.len(), 2);
        assert_eq!(imported_messages[0].content, "Recovered import prompt");
        assert_eq!(imported_messages[1].content, "Recovered import answer");
    }

    #[test]
    fn opencode_import_recovers_truncated_raw_when_first_message_is_assistant() {
        if skip_when_opencode_cli_missing(
            "opencode_import_recovers_truncated_raw_when_first_message_is_assistant",
        ) {
            return;
        }
        let _env_lock = crate::coding::test_env::lock();
        let test_root = TestDir::new("opencode-truncated-raw-assistant-first-import");
        let session_id = "ses_1234567890abASSISTANTFIRST01";
        let project_dir = test_root.path().join("opencode-project");
        fs::create_dir_all(&project_dir).expect("failed to create opencode project dir");

        let export_file = test_root
            .path()
            .join("opencode-truncated-raw-assistant-first.json");
        write_text_file(
            &export_file,
            &serde_json::to_string_pretty(&json!({
                "version": EXPORT_SCHEMA_VERSION,
                "schema": EXPORT_SCHEMA_NAME,
                "tool": "opencode",
                "exportedAt": "2026-04-11T00:00:00Z",
                "meta": {
                    "providerId": "opencode",
                    "sessionId": session_id,
                    "title": "Recovered Assistant First",
                    "summary": "Recovered Assistant First",
                    "projectDir": project_dir.to_string_lossy().to_string(),
                    "createdAt": 1710000100000_i64,
                    "lastActiveAt": 1710000105000_i64,
                    "sourcePath": format!("sqlite:{}:{session_id}", test_root.path().join("unused.db").display()),
                    "resumeCommand": Value::Null
                },
                "normalizedMessages": [
                    {
                        "role": "assistant",
                        "content": "Recovered answer without user parent",
                        "ts": 1710000105000_i64
                    }
                ],
                "nativeSnapshot": {
                    "format": SNAPSHOT_FORMAT_OPENCODE,
                    "payload": {
                        "sessionId": session_id,
                        "officialExportRaw": "{\n  \"info\": {\n    \"id\": \"ses_1234567890abASSISTANTFIRST01\",\n    \"title\": \"Broken"
                    }
                }
            }))
            .expect("serialize assistant-first truncated raw export"),
        );

        let import_env = OpenCodeEnv::new(
            test_root.path(),
            "opencode-truncated-raw-assistant-first-import-env",
        );
        let reads_v2 = prepare_opencode_env_generation(&import_env);
        let import_context = ToolSessionContext::OpenCode {
            runtime_location: RuntimeLocationInfo {
                mode: crate::coding::runtime_location::RuntimeLocationMode::LocalWindows,
                source: "test".to_string(),
                host_path: import_env
                    .xdg_config_home
                    .join("opencode")
                    .join("opencode.jsonc"),
                wsl: None,
            },
            config_path: import_env
                .xdg_config_home
                .join("opencode")
                .join("opencode.jsonc"),
            data_root: import_env.data_root(),
            state_root: import_env.xdg_state_home.join("opencode"),
            sqlite_db_path: import_env.sqlite_db_path(),
        };

        let import_env_guards = import_env.apply_process_env();
        import_session_blocking(
            import_context,
            "opencode".to_string(),
            export_file.to_string_lossy().to_string(),
        )
        .expect("assistant-first truncated raw should be recovered during import");
        drop(import_env_guards);

        let imported_sessions = open_code::scan_sessions(
            &import_env.data_root(),
            &import_env.sqlite_db_path(),
            reads_v2,
        );
        let imported_session = imported_sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .expect("assistant-first recovered session should exist");
        assert_eq!(
            imported_session.title.as_deref(),
            Some("Recovered Assistant First")
        );

        let imported_messages = open_code::load_messages(&imported_session.source_path, reads_v2)
            .expect("load assistant-first recovered opencode messages");
        assert_eq!(imported_messages.len(), 1);
        assert_eq!(
            imported_messages[0].content,
            "Recovered answer without user parent"
        );
    }

    #[test]
    fn opencode_export_uses_explicit_runtime_environment() {
        if skip_when_opencode_cli_missing("opencode_export_uses_explicit_runtime_environment") {
            return;
        }
        let _env_lock = crate::coding::test_env::lock();
        let test_root = TestDir::new("opencode-explicit-env");
        let session_id = "ses_1234567890abABCDEFGHIJKLMN";
        let message_id = "msg_1234567890abABCDEFGHIJKLMN";
        let part_id = "prt_1234567890abABCDEFGHIJKLMN";
        let project_dir = test_root.path().join("opencode-project");
        fs::create_dir_all(&project_dir).expect("failed to create opencode project dir");

        let official_export_json = json!({
            "info": {
                "id": session_id,
                "slug": "opencode-explicit-env",
                "projectID": "global",
                "directory": project_dir.to_string_lossy().to_string(),
                "title": "OpenCode Explicit Env",
                "version": "0.0.0",
                "time": {
                    "created": 1710000000000_i64,
                    "updated": 1710000005000_i64
                }
            },
            "messages": [
                {
                    "info": {
                        "id": message_id,
                        "sessionID": session_id,
                        "role": "user",
                        "time": {
                            "created": 1710000000000_i64
                        },
                        "agent": "build",
                        "model": {
                            "providerID": "openai",
                            "modelID": "gpt-5"
                        }
                    },
                    "parts": [
                        {
                            "id": part_id,
                            "sessionID": session_id,
                            "messageID": message_id,
                            "type": "text",
                            "text": "OpenCode explicit env export"
                        }
                    ]
                }
            ]
        });
        let source_env = OpenCodeEnv::new(test_root.path(), "source-env");
        let reads_v2 = prepare_opencode_env_generation(&source_env);
        seed_opencode_official_export(&source_env, &official_export_json, session_id, &project_dir);

        let wrong_env = OpenCodeEnv::new(test_root.path(), "wrong-env");
        let wrong_env_guards = wrong_env.apply_process_env();
        let export_result = open_code::export_native_snapshot(
            &format!(
                "sqlite:{}:{}",
                source_env.sqlite_db_path().display(),
                session_id
            ),
            &SessionMeta {
                provider_id: "opencode".to_string(),
                session_id: session_id.to_string(),
                title: Some("OpenCode explicit env export".to_string()),
                summary: Some("OpenCode explicit env export".to_string()),
                project_dir: Some(project_dir.to_string_lossy().to_string()),
                created_at: Some(1710000000000_i64),
                last_active_at: Some(1710000005000_i64),
                source_path: format!(
                    "sqlite:{}:{}",
                    source_env.sqlite_db_path().display(),
                    session_id
                ),
                resume_command: Some(format!("opencode -s {session_id}")),
                runtime_source: None,
                runtime_distro: None,
            },
            &[SessionMessage {
                role: "user".to_string(),
                content: "OpenCode explicit env export".to_string(),
                ts: Some(1710000000000_i64),
                id: None,
                parent_id: None,
                message_type: None,
                blocks: Vec::new(),
                model: None,
                usage: None,
                duration_ms: None,
                cost_usd: None,
                is_sidechain: None,
                metadata: None,
            }],
            &RuntimeLocationInfo {
                mode: crate::coding::runtime_location::RuntimeLocationMode::LocalWindows,
                source: "test".to_string(),
                host_path: source_env
                    .xdg_config_home
                    .join("opencode")
                    .join("opencode.jsonc"),
                wsl: None,
            },
            Some(
                &source_env
                    .xdg_config_home
                    .join("opencode")
                    .join("opencode.jsonc"),
            ),
            Some(&source_env.data_root()),
            Some(&source_env.xdg_state_home.join("opencode")),
        )
        .expect("export should use explicit runtime environment");
        drop(wrong_env_guards);

        let official_export = export_result
            .get("officialExport")
            .expect("official export should exist when stdout is valid json");
        assert_eq!(
            official_export.pointer("/info/id").and_then(Value::as_str),
            Some(session_id)
        );
        let exported_message_text = if reads_v2 {
            official_export.pointer("/messages/0/text")
        } else {
            official_export.pointer("/messages/0/parts/0/text")
        };
        assert_eq!(
            exported_message_text.and_then(Value::as_str),
            Some("OpenCode explicit env export")
        );
        let raw_official_export = export_result
            .get("officialExportRaw")
            .and_then(Value::as_str)
            .expect("raw official export should exist");
        let raw_official_export_json: Value =
            serde_json::from_str(raw_official_export).expect("parse raw official export json");
        assert_eq!(
            raw_official_export_json
                .pointer("/info/id")
                .and_then(Value::as_str),
            Some(session_id)
        );
    }

    fn resolve_test_opencode_command() -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        let lookup_command = "where";

        #[cfg(not(target_os = "windows"))]
        let lookup_command = "which";

        let output = Command::new(lookup_command).arg("opencode").output().ok()?;
        if !output.status.success() {
            return None;
        }

        let program = String::from_utf8(output.stdout).ok()?;
        let candidates: Vec<PathBuf> = program
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect();

        #[cfg(target_os = "windows")]
        {
            candidates.into_iter().find(|path| {
                path.extension()
                    .and_then(|extension| extension.to_str())
                    .map(|extension| {
                        matches!(
                            extension.to_ascii_lowercase().as_str(),
                            "exe" | "cmd" | "bat"
                        )
                    })
                    .unwrap_or(false)
            })
        }

        #[cfg(not(target_os = "windows"))]
        {
            candidates.into_iter().next()
        }
    }

    fn skip_when_opencode_cli_missing(test_name: &str) -> bool {
        if resolve_test_opencode_command().is_some() {
            return false;
        }

        eprintln!("skip {test_name}: OpenCode CLI `opencode` is not available in PATH");
        true
    }

    /// First `<digits>.` in `opencode --version` output is the major version.
    fn opencode_cli_major_version(version_text: &str) -> Option<u64> {
        let bytes = version_text.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            if !bytes[index].is_ascii_digit() {
                index += 1;
                continue;
            }
            let start = index;
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                index += 1;
            }
            if bytes.get(index) == Some(&b'.') {
                return version_text[start..index].parse().ok();
            }
        }
        None
    }

    /// Whether the installed OpenCode CLI keeps `export`/`import` under `session`.
    ///
    /// The product decides by the OpenCode page's declared V2 mode, so a fixture
    /// env has to declare the generation of whichever CLI runs on this machine.
    fn opencode_session_nested_commands(env: &OpenCodeEnv) -> bool {
        let Some(program_path) = resolve_test_opencode_command() else {
            return false;
        };
        let output = Command::new(&program_path)
            .arg("--version")
            .env("HOME", &env.home)
            .env("XDG_DATA_HOME", &env.xdg_data_home)
            .env("XDG_CACHE_HOME", &env.xdg_cache_home)
            .env("XDG_CONFIG_HOME", &env.xdg_config_home)
            .env("XDG_STATE_HOME", &env.xdg_state_home)
            .output()
            .expect("failed to probe opencode version");
        let version_text = format!(
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        !matches!(opencode_cli_major_version(&version_text), Some(major) if major <= 1)
    }

    /// Declare the installed CLI's generation on an env and report it.
    ///
    /// The product's OpenCode branch is switch-driven, so a test env has to carry
    /// the matching `openvode_v1.<ext>` marker before it seeds or imports.
    fn prepare_opencode_env_generation(env: &OpenCodeEnv) -> bool {
        let nested = opencode_session_nested_commands(env);
        if nested {
            let config_path = env.xdg_config_home.join("opencode").join("opencode.jsonc");
            write_text_file(
                &crate::coding::open_code::v2_migration::v1_backup_path(&config_path),
                "{}\n",
            );
        }
        nested
    }

    /// Seed a session through the product import path so a 1.x fixture is
    /// upgraded when the installed CLI is 2.x.
    fn seed_opencode_official_export(
        env: &OpenCodeEnv,
        export_json: &Value,
        session_id: &str,
        project_dir: &Path,
    ) {
        let config_path = env.xdg_config_home.join("opencode").join("opencode.jsonc");
        let runtime_location = RuntimeLocationInfo {
            mode: crate::coding::runtime_location::RuntimeLocationMode::LocalWindows,
            source: "test".to_string(),
            host_path: config_path.clone(),
            wsl: None,
        };
        open_code::import_native_snapshot(
            &json!({
                "sessionId": session_id,
                "officialExport": export_json,
            }),
            None,
            None,
            Some(project_dir.to_string_lossy().as_ref()),
            &runtime_location,
            Some(&config_path),
            Some(&env.data_root()),
            Some(&env.xdg_state_home.join("opencode")),
        )
        .expect("seed opencode session through the official export");
    }

    fn run_opencode_command(env: &OpenCodeEnv, current_dir: &Path, args: &[&str]) -> String {
        let program_path = resolve_test_opencode_command()
            .expect("opencode CLI should be available before running integration helper");
        let command_args: Vec<&str> = if opencode_session_nested_commands(env) {
            // Mirror the product: 2.x transfers run against a private server.
            let mut nested = vec!["session"];
            nested.extend_from_slice(args);
            nested.push("--standalone");
            nested
        } else {
            args.to_vec()
        };

        let output = Command::new(&program_path)
            .args(&command_args)
            .current_dir(current_dir)
            .env("HOME", &env.home)
            .env("XDG_DATA_HOME", &env.xdg_data_home)
            .env("XDG_CACHE_HOME", &env.xdg_cache_home)
            .env("XDG_CONFIG_HOME", &env.xdg_config_home)
            .env("XDG_STATE_HOME", &env.xdg_state_home)
            .env("OPENCODE_TEST_HOME", &env.home)
            .output()
            .expect("failed to run opencode command");

        if !output.status.success() {
            panic!(
                "opencode command failed: args={:?}, stdout={}, stderr={}",
                command_args,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        String::from_utf8(output.stdout).expect("opencode stdout should be utf-8")
    }

    fn write_text_file(path: &Path, content: &str) {
        if let Some(parent_dir) = path.parent() {
            fs::create_dir_all(parent_dir).expect("failed to create parent directory");
        }
        fs::write(path, content).expect("failed to write test file");
    }

    fn read_text_file(path: &Path) -> String {
        fs::read_to_string(path).expect("failed to read text file")
    }

    fn read_json_file(path: &Path) -> Value {
        let data = fs::read_to_string(path).expect("failed to read json file");
        serde_json::from_str(&data).expect("failed to parse json file")
    }

    #[test]
    fn build_default_wsl_session_context_targets_kimi_code_sessions() {
        let context =
            build_default_wsl_session_context(SessionTool::Kimi, "Ubuntu-22.04", "/home/developer");
        match context {
            Some(ToolSessionContext::Kimi { sessions_root }) => {
                let path_str = sessions_root.to_string_lossy();
                assert!(
                    path_str.contains(".kimi-code") && path_str.ends_with("sessions"),
                    "Expected WSL Kimi sessions root to point to .kimi-code/sessions, got: {path_str}"
                );
            }
            _ => panic!("Expected ToolSessionContext::Kimi"),
        }
    }
}
