/**
 * Settings API Service
 *
 * Handles all settings-related communication with the Tauri backend.
 */

import { invoke } from '@tauri-apps/api/core';
import type { CodexDaemonRestartMode } from '@/types/codex';
import type { OpenCodeRuntimeRestartMode } from '@/types/opencode';
import type { AntigravityProcessRestartMode } from '../utils/antigravityProcessRestartMode';
import { DEFAULT_UI_ZOOM } from '../utils/uiZoom';
import type { ClaudeDesktopRestartMode } from '../features/coding/shared/desktopAppRestart/desktopAppRestart';

// Types matching Rust structures
export interface WebDAVConfig {
  url: string;
  username: string;
  password: string;
  remote_path: string;
  host_label: string;
}

export interface S3Config {
  access_key: string;
  secret_key: string;
  bucket: string;
  region: string;
  prefix: string;
  endpoint_url: string;
  force_path_style: boolean;
  public_domain: string;
}

export type BackupCustomEntryType = 'file' | 'directory';

export interface BackupCustomEntry {
  id: string;
  name: string;
  source_path: string;
  restore_path: string | null;
  entry_type: BackupCustomEntryType;
  enabled: boolean;
  /** Regex patterns excluding paths from a directory entry (relative path, `/`-separated). */
  exclude_patterns: string[];
}

export interface BackupFileFilterRule {
  tool: string;
  file_path: string;
}

export interface BackupFileFilterPathOption {
  tool: string;
  file_path: string;
}

/** Optional backup encryption: switch + credential-store reference only (no password). */
export interface BackupEncryptionConfig {
  enabled: boolean;
  credential_ref: string;
}

// Session detail filter chips (role + content visibility), persisted to SQLite
// under the `session_detail_filters` key of the settings singleton record.
export interface SessionDetailRoleFilter {
  user: boolean;
  assistant: boolean;
}

export interface SessionDetailContentFilter {
  text: boolean;
  thinking: boolean;
  tool_call: boolean;
  command: boolean;
}

export interface SessionDetailFilters {
  role_filter: SessionDetailRoleFilter;
  content_filter: SessionDetailContentFilter;
}

export const SIDEBAR_PAGE_KEYS = ['opencode', 'claudecode', 'claudedesktop', 'codex', 'grok', 'geminicli', 'zcode', 'kimi', 'openclaw', 'pi', 'oh_my_pi', 'omo_native', 'hermes', 'dsh', 'workbuddy', 'codebuddy', 'agent_cli'] as const;

export type SidebarPageKey = typeof SIDEBAR_PAGE_KEYS[number];

export type SidebarHiddenByPage = Record<SidebarPageKey, boolean>;

export type ProxyMode = 'direct' | 'custom' | 'system';

/** Primary application navigation layout: `top` = top tab bar, `left` = left sidebar. */
export type NavLayout = 'top' | 'left';

type LegacySidebarVisibilityValue = boolean | {
  hidden?: boolean;
};

export const createDefaultSidebarHiddenByPage = (): SidebarHiddenByPage => ({
  opencode: false,
  claudecode: false,
  claudedesktop: false,
  codex: false,
  grok: false,
  geminicli: false,
  zcode: false,
  kimi: false,
  openclaw: false,
  pi: false,
  oh_my_pi: false,
  omo_native: false,
  hermes: false,
  dsh: false,
  workbuddy: false,
  codebuddy: false,
  // Every plugin CLI agent shares the one generic page component, so they
  // also share one sidebar-visibility preference.
  agent_cli: false,
});

export const normalizeSidebarHiddenByPage = (
  value?: Partial<Record<SidebarPageKey, LegacySidebarVisibilityValue>> | null
): SidebarHiddenByPage => {
  const normalizedValue = createDefaultSidebarHiddenByPage();

  for (const pageKey of SIDEBAR_PAGE_KEYS) {
    const pageValue = value?.[pageKey];
    if (!pageValue) continue;

    if (typeof pageValue === 'boolean') {
      normalizedValue[pageKey] = pageValue;
      continue;
    }

    normalizedValue[pageKey] = pageValue.hidden ?? false;
  }

  return normalizedValue;
};

export interface AppSettings {
  language: string;
  current_module: string;
  current_sub_tab: string;
  backup_type: string;
  local_backup_path: string;
  webdav: WebDAVConfig;
  s3: S3Config;
  last_backup_time: string | null;
  backup_image_assets_enabled: boolean;
  backup_cli_config_files_enabled: boolean;
  /** Whether installed plugin packages, local plugin content, credentials and private data are backed up. */
  backup_plugins_enabled: boolean;
  backup_custom_entries: BackupCustomEntry[];
  backup_file_filter_rules: BackupFileFilterRule[];
  backup_encryption: BackupEncryptionConfig;
  launch_on_startup: boolean;
  minimize_to_tray_on_close: boolean;
  start_minimized: boolean;
  start_lightweight: boolean;
  lightweight_on_close: boolean;
  keep_computer_awake: boolean;
  proxy_mode: ProxyMode;
  proxy_url: string;
  /** Named proxy profile the global `custom` mode points at. */
  active_proxy_id?: string | null;
  theme: string;
  /** Desktop interface zoom percentage (80–150, default 100). */
  ui_zoom: number;
  auto_backup_enabled: boolean;
  auto_backup_interval_days: number;
  auto_backup_max_keep: number;
  last_auto_backup_time: string | null;
  auto_check_update: boolean;
  receive_beta_updates: boolean;
  update_github_mirror: string;
  visible_tabs: string[];
  /** Right-side toolbar entries the user keeps collapsed by default. */
  collapsed_toolbar_tabs: string[];
  /**
   * User-dragged right-side toolbar order. Empty means "use the built-in
   * platform default"; resolving against the default keeps new modules and
   * cross-platform keys from disappearing.
   */
  right_toolbar_order: string[];
  /** Primary navigation layout: `top` = top tab bar, `left` = left sidebar. */
  nav_layout: NavLayout;
  /** Whether the left navigation sidebar is collapsed to icon-only width. */
  left_nav_collapsed: boolean;
  sidebar_hidden_by_page: SidebarHiddenByPage;
  opencode_allow_clear_applied_oh_my_config: boolean;
  opencode_use_legacy_oh_my_config: boolean;
  opencode_omo_upgrade_confirmed: boolean;
  opencode_dual_write_reasoning_variant: boolean;
  /**
   * What to do after writing OpenCode config while a runtime process still
   * holds the previous config: `prompt` | `auto` | `off`. The backend already
   * normalises unknown values to `prompt`.
   */
  opencode_runtime_restart_mode: OpenCodeRuntimeRestartMode;
  codex_preserve_official_auth_on_switch: boolean;
  /**
   * What to do when running `agy` / `agy acp` processes or the Antigravity
   * desktop app still hold the previous account or config:
   * `prompt` | `auto` | `off`. The backend already normalises unknown values
   * to `prompt`.
   */
  antigravity_process_restart_mode: AntigravityProcessRestartMode;
  /**
   * What to do after applying a Codex provider while a process still holds the
   * previous config (issue #443): `prompt` | `auto` | `off`. The backend
   * already normalises unknown values to `prompt`.
   */
  codex_daemon_restart_mode: CodexDaemonRestartMode;
  /**
   * What to do after applying a Claude Desktop provider while the app still
   * holds the previous config: `prompt` | `auto` | `off`. The backend already
   * normalises unknown values to `prompt`.
   */
  claude_desktop_restart_mode: ClaudeDesktopRestartMode;
  codex_unified_session_history_enabled: boolean;
  claude_cli_launch_full_access: boolean;
  /** Append `--dangerously-bypass-approvals-and-sandbox` to the Codex CLI launch. */
  codex_cli_launch_full_access: boolean;
  /** Mirror the applied Claude provider's model list into Paseo's config.json. */
  sync_claude_models_to_paseo: boolean;
  /** Mirror the applied Codex provider's model list into Paseo's config.json. */
  sync_codex_models_to_paseo: boolean;
  /** Windows terminal preference for the Claude / Codex CLI launch: `cmd` | `powershell` | `wt` | `gitbash`. */
  preferred_terminal: string | null;
  cli_manual_paths: Record<string, string>;
  /**
   * Provider list sort mode per coding module ("custom" | "recent" |
   * "created" | "name"). Mirrors the Rust `AppSettings` field; missing here a
   * full-settings read/write cycle would drop the stored preferences (the
   * transient read falls back to defaults and the write persists them).
   */
  provider_sort_modes: Record<string, string>;
  /** Last-used RFC3339 timestamp per provider, keyed `<module_key>:<provider_id>`. */
  provider_last_used: Record<string, string>;
  /** Provider list layout per coding module ("list" | "card"). */
  provider_view_modes: Record<string, string>;
  /**
   * Gateway statistics page time range, mirrored into the tray usage block.
   * Optional here because older rows predate it; the backend fills in `today`.
   */
  gateway_usage_range?: GatewayUsageRangeValue;
}

// Default settings
//
// `language` mirrors the backend's sentinel: `AppSettings::default()` stores an
// empty string, and the adapter reads a row with no `language` key the same way
// (`settings/adapter.rs`), so an empty value always means "the user never chose
// one" and never a language. Consumers resolve it against the system locale via
// `resolveStoredLanguage` from '@/i18n' — this module stays free of that import
// because it is reachable from the Node test suite, whose loader does not
// resolve the '@/' alias.
export const defaultSettings: AppSettings = {
  language: '',
  current_module: 'coding',
  current_sub_tab: 'opencode',
  backup_type: 'local',
  local_backup_path: '',
  webdav: {
    url: '',
    username: '',
    password: '',
    remote_path: '',
    host_label: '',
  },
  s3: {
    access_key: '',
    secret_key: '',
    bucket: '',
    region: '',
    prefix: '',
    endpoint_url: '',
    force_path_style: false,
    public_domain: '',
  },
  last_backup_time: null,
  backup_image_assets_enabled: true,
  backup_cli_config_files_enabled: true,
  backup_plugins_enabled: true,
  backup_custom_entries: [],
  backup_file_filter_rules: [],
  backup_encryption: {
    enabled: false,
    credential_ref: 'keyring:ai-toolbox-backup-encryption',
  },
  launch_on_startup: true,
  minimize_to_tray_on_close: true,
  start_minimized: false,
  start_lightweight: false,
  lightweight_on_close: false,
  keep_computer_awake: false,
  proxy_mode: 'system',
  proxy_url: '',
  active_proxy_id: null,
  theme: 'system',
  ui_zoom: DEFAULT_UI_ZOOM,
  auto_backup_enabled: false,
  auto_backup_interval_days: 7,
  auto_backup_max_keep: 10,
  last_auto_backup_time: null,
  auto_check_update: true,
  receive_beta_updates: false,
  update_github_mirror: '',
  visible_tabs: ['opencode', 'claudecode', 'claudedesktop', 'codex', 'grok', 'geminicli', 'zcode', 'kimi', 'openclaw', 'pi', 'oh_my_pi', 'omo_native', 'hermes', 'dsh', 'workbuddy', 'codebuddy', 'skills', 'mcp', 'gateway', 'plugins', 'image', 'ssh', 'wsl'],
  collapsed_toolbar_tabs: [],
  right_toolbar_order: [],
  nav_layout: 'top',
  left_nav_collapsed: false,
  sidebar_hidden_by_page: createDefaultSidebarHiddenByPage(),
  opencode_allow_clear_applied_oh_my_config: false,
  opencode_use_legacy_oh_my_config: false,
  opencode_omo_upgrade_confirmed: false,
  opencode_dual_write_reasoning_variant: false,
  opencode_runtime_restart_mode: 'prompt',
  codex_preserve_official_auth_on_switch: false,
  antigravity_process_restart_mode: 'prompt',
  codex_daemon_restart_mode: 'prompt',
  claude_desktop_restart_mode: 'prompt',
  codex_unified_session_history_enabled: false,
  claude_cli_launch_full_access: false,
  codex_cli_launch_full_access: false,
  sync_claude_models_to_paseo: false,
  sync_codex_models_to_paseo: false,
  preferred_terminal: null,
  cli_manual_paths: {},
  provider_sort_modes: {},
  provider_last_used: {},
  provider_view_modes: {},
};

/**
 * The last settings object this module read or wrote successfully.
 *
 * Every setter is a read-modify-write: `getSettings()` then `saveSettings()`.
 * If the read fails, handing back bare defaults makes the write blank every
 * field the setter did not touch — including `language`, whose default means
 * "never chosen", so a transient read error would silently discard an explicit
 * language choice. A stale-but-real snapshot degrades far better, and it is the
 * closest thing to what the failed read would have returned.
 */
let lastKnownSettings: AppSettings | null = null;

/**
 * Get settings from database
 */
export const getSettings = async (): Promise<AppSettings> => {
  try {
    const settings = await invoke<AppSettings & {
      sidebar_visibility_by_page?: Partial<Record<SidebarPageKey, LegacySidebarVisibilityValue>>;
    }>('get_settings');
    const normalized: AppSettings = {
      ...settings,
      backup_custom_entries: settings.backup_custom_entries ?? [],
      backup_file_filter_rules: settings.backup_file_filter_rules ?? [],
      backup_cli_config_files_enabled: settings.backup_cli_config_files_enabled ?? true,
      backup_plugins_enabled: settings.backup_plugins_enabled ?? true,
      active_proxy_id: settings.active_proxy_id ?? null,
      codex_preserve_official_auth_on_switch: settings.codex_preserve_official_auth_on_switch ?? false,
      codex_daemon_restart_mode: settings.codex_daemon_restart_mode ?? 'prompt',
      claude_desktop_restart_mode: settings.claude_desktop_restart_mode ?? 'prompt',
      opencode_runtime_restart_mode: settings.opencode_runtime_restart_mode ?? 'prompt',
      codex_unified_session_history_enabled: settings.codex_unified_session_history_enabled ?? false,
      collapsed_toolbar_tabs: settings.collapsed_toolbar_tabs ?? [],
      right_toolbar_order: settings.right_toolbar_order ?? [],
      nav_layout: settings.nav_layout === 'left' ? 'left' : 'top',
      left_nav_collapsed: settings.left_nav_collapsed ?? false,
      sidebar_hidden_by_page: normalizeSidebarHiddenByPage(
        settings.sidebar_hidden_by_page ?? settings.sidebar_visibility_by_page
      ),
      cli_manual_paths: settings.cli_manual_paths ?? {},
      provider_sort_modes: settings.provider_sort_modes ?? {},
      provider_last_used: settings.provider_last_used ?? {},
      provider_view_modes: settings.provider_view_modes ?? {},
    };
    lastKnownSettings = normalized;
    return normalized;
  } catch (error) {
    console.error('Failed to get settings:', error);
    return lastKnownSettings ?? defaultSettings;
  }
};

/**
 * Save settings to database
 */
export const saveSettings = async (settings: AppSettings): Promise<void> => {
  await invoke('save_settings', { settings });
  // The database now holds exactly this object, so a later failed read can use
  // it without reverting what this write just changed.
  lastKnownSettings = settings;
};

/**
 * Get persisted session detail filter chips (role + content visibility).
 * Returns null when no record exists yet (first run) — callers default to all-on.
 */
export const getSessionDetailFilters = async (): Promise<SessionDetailFilters | null> => {
  try {
    return await invoke<SessionDetailFilters | null>('get_session_detail_filters');
  } catch (error) {
    console.error('Failed to get session detail filters:', error);
    return null;
  }
};

/**
 * Persist session detail filter chips to the settings record.
 * Uses the dedicated command so it patches only the `session_detail_filters`
 * key instead of racing with a full settings save.
 */
export const saveSessionDetailFilters = async (filters: SessionDetailFilters): Promise<void> => {
  await invoke('save_session_detail_filters', { filters });
};

/** Unix-second bounds for a `custom` gateway statistics range. */
export interface GatewayUsageRangeValue {
  preset: string;
  start_date?: number | null;
  end_date?: number | null;
}

/**
 * Read the gateway statistics page's persisted time range. Mirrors
 * `gateway_usage_range` in the Rust `AppSettings`; the tray usage block reads
 * the same field, so the two always describe one window.
 */
export const getGatewayUsageRange = async (): Promise<GatewayUsageRangeValue> => {
  return invoke<GatewayUsageRangeValue>('get_gateway_usage_range');
};

/** Persist the statistics range without rewriting the rest of the settings row. */
export const saveGatewayUsageRange = async (range: GatewayUsageRangeValue): Promise<void> => {
  await invoke('save_gateway_usage_range', { range });
};

/** Widget kinds the gateway dashboard knows how to render. */
export type GatewayDashboardWidgetKind =
  | 'overview'
  | 'trend_bar'
  | 'trend_line'
  | 'trend_stacked_tokens'
  | 'trend_composed'
  | 'dimension_donut'
  | 'dimension_rank_bar'
  | 'breakdown_table'
  | 'activity_heatmap'
  | 'channel_quotas'
  | 'plugin_widget'
  | 'plugin_panel';

/** Data sources a dashboard widget may bind to. */
export type GatewayDashboardWidgetSource =
  | 'trends'
  | 'providers'
  | 'models'
  | 'projects'
  | 'clis'
  | 'heatmap_365d'
  | 'channel_quotas';

/** Metrics a dashboard widget may display. */
export type GatewayDashboardWidgetMetric =
  | 'tokens'
  | 'cost'
  | 'requests'
  | 'cache_hit_rate'
  | 'avg_latency_ms'
  | 'success_rate'
  | 'sessions';

/** Secondary metrics supported by composed widgets. */
export type GatewayDashboardWidgetSecondaryMetric = 'cost' | 'requests';

/** Grid width of one dashboard widget. */
export type GatewayDashboardWidgetSpan = 'full' | 'half';

/** Built-in dashboard slots a dashboard widget may replace. */
export type GatewayDashboardReplacesSlot = 'overview' | 'trend' | 'breakdown' | 'heatmap';

/** One widget configured on the gateway dashboard's custom canvas. */
export interface GatewayDashboardWidgetConfig {
  id: string;
  title?: string | null;
  kind: GatewayDashboardWidgetKind;
  source?: GatewayDashboardWidgetSource | null;
  metric?: GatewayDashboardWidgetMetric | null;
  secondaryMetric?: GatewayDashboardWidgetSecondaryMetric | null;
  span: GatewayDashboardWidgetSpan;
  topN?: number | null;
  height?: number | null;
  allowMetricSwitch: boolean;
  hidden: boolean;
  replacesSlot?: GatewayDashboardReplacesSlot | null;
  pluginId?: string | null;
  widgetId?: string | null;
}

/** User-customized gateway dashboard layout persisted in the settings row. */
export interface GatewayDashboardLayout {
  version: number;
  widgets: GatewayDashboardWidgetConfig[];
}

/** Read the persisted gateway dashboard canvas layout. */
export const getGatewayDashboardLayout = (): Promise<GatewayDashboardLayout> =>
  invoke<GatewayDashboardLayout>('get_gateway_dashboard_layout');

/** Validate, normalize and persist the gateway dashboard canvas layout. */
export const saveGatewayDashboardLayout = (
  layout: GatewayDashboardLayout,
): Promise<GatewayDashboardLayout> =>
  invoke<GatewayDashboardLayout>('save_gateway_dashboard_layout', { layout });

/** Replace the persisted layout with the default four-block layout. */
export const resetGatewayDashboardLayout = (): Promise<GatewayDashboardLayout> =>
  invoke<GatewayDashboardLayout>('reset_gateway_dashboard_layout');

/**
 * Take a tray navigation request (target route) left while the window was
 * being rebuilt in lightweight mode, so the freshly mounted page can act on
 * it even though the live event fired before its listener existed.
 */
export const takePendingTrayNavigation = async (): Promise<string | null> => {
  try {
    return await invoke<string | null>('take_pending_tray_navigation');
  } catch (error) {
    console.error('Failed to take pending tray navigation:', error);
    return null;
  }
};

/**
 * Normalize a custom backup path to ~/... or %APPDATA%/... when possible.
 */
export const normalizeBackupCustomEntryPath = async (path: string): Promise<string> => {
  return invoke<string>('normalize_backup_custom_entry_path', { path });
};

/**
 * List file paths that can currently be excluded from backup by tool.
 */
export const listBackupFileFilterPathOptions = async (): Promise<BackupFileFilterPathOption[]> => {
  return invoke<BackupFileFilterPathOption[]>('list_backup_file_filter_path_options');
};

/**
 * Probe a manual CLI path's version (live), without saving.
 */
export const probeManualCliVersion = async (path: string): Promise<string> => {
  return invoke<string>('probe_manual_cli_version', { path });
};

/**
 * Validate + persist a manual CLI path for a given command name.
 * Returns the probed version. Passing an empty path clears the saved override.
 */
export const saveManualCliPath = async (
  commandName: string,
  path: string
): Promise<string> => {
  return invoke<string>('set_manual_cli_path', { commandName, path });
};

/**
 * Auto-detect the current local CLI path for a command name (for pre-filling
 * the manual CLI path input).
 */
export const detectManualCliPath = async (commandName: string): Promise<string> => {
  return invoke<string>('detect_manual_cli_path', { commandName });
};

/**
 * Update partial settings
 */
export const updateSettings = async (
  partialSettings: Partial<AppSettings>
): Promise<AppSettings> => {
  const currentSettings = await getSettings();
  const newSettings = { ...currentSettings, ...partialSettings };
  await saveSettings(newSettings);
  return newSettings;
};

/**
 * Open the app data directory in file explorer
 */
export const openAppDataDir = async (): Promise<void> => {
  await invoke('open_app_data_dir');
};

/**
 * Set auto launch on startup
 */
export const setAutoLaunch = async (enabled: boolean): Promise<void> => {
  await invoke('set_auto_launch', { enabled });
};

/**
 * Keep the computer awake (prevent idle sleep). Off = restore normal behavior.
 */
export const setKeepAwake = async (enabled: boolean): Promise<void> => {
  await invoke('set_keep_awake', { enabled });
};

/**
 * Persist the desktop interface zoom percentage via the dedicated single-field
 * command. Resolves with the normalized integer percentage applied by the backend.
 */
export const setUiZoom = async (zoom: number): Promise<number> => invoke<number>('set_ui_zoom', { zoom });

/**
 * Get auto launch status
 */
export const getAutoLaunchStatus = async (): Promise<boolean> => {
  try {
    return await invoke<boolean>('get_auto_launch_status');
  } catch (error) {
    console.error('Failed to get auto launch status:', error);
    return false;
  }
};

/**
 * Restart the application
 */
export const restartApp = async (): Promise<void> => {
  await invoke('restart_app');
};

/** Custom data-directory configuration (issue #345). */
export interface AppDataDirInfo {
  /** The override path stored in the bootstrap file, if any (null = default). */
  override: string | null;
  /** The directory actually in effect for the current running session. */
  effective: string;
  /** The platform-default directory (no override). */
  default: string;
  /** These describe the running session and the separately saved next start. */
  is_custom: boolean;
  next_start: string;
  restart_required: boolean;
}

/**
 * Read the current data-directory configuration for the settings UI.
 */
export const getAppDataDirInfo = async (): Promise<AppDataDirInfo> => {
  return invoke<AppDataDirInfo>('get_app_data_dir_info');
};

/**
 * Set or clear the custom data directory. Requires a restart to take effect.
 * Pass null/empty to revert to the platform default.
 */
export const setAppDataDirOverride = async (path: string | null): Promise<AppDataDirInfo> => {
  return invoke<AppDataDirInfo>('set_app_data_dir_override', { path });
};

/**
 * Test proxy connection
 */
export const testProxyConnection = async (proxyUrl: string): Promise<void> => {
  await invoke('test_proxy_connection', { proxyUrl });
};

/** 本机启动偏好，在 WebKit 和 SQLite 初始化前应用。 */
export type LinuxRenderingMode = 'compatible' | 'performance';

export interface LinuxRenderingInfo {
  supported: boolean;
  mode: LinuxRenderingMode;
  active_mode: LinuxRenderingMode;
  workaround_level: number | null;
  environment_override: boolean;
  restart_required: boolean;
}

export const getLinuxWebviewRendering = (): Promise<LinuxRenderingInfo> =>
  invoke('get_linux_webview_rendering');

export const setLinuxWebviewRendering = (mode: LinuxRenderingMode): Promise<LinuxRenderingInfo> =>
  invoke('set_linux_webview_rendering', { mode });
