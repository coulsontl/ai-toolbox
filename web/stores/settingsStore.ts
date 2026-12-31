import { create } from 'zustand';
import {
  defaultSettings,
  getSettings,
  saveSettings,
  saveManualCliPath,
  setAutoLaunch,
  setKeepAwake,
  setUiZoom as setUiZoomApi,
  type AppSettings,
  type NavLayout,
  type ProxyMode,
  type WebDAVConfig,
  type S3Config,
  type BackupCustomEntry,
  type BackupFileFilterRule,
  type SidebarPageKey,
  type SidebarHiddenByPage,
  type PaseoModelSyncToggleResult,
  normalizeSidebarHiddenByPage,
  setClaudePaseoModelSyncEnabled,
  setCodexPaseoModelSyncEnabled,
} from '@/services';
import {
  saveBackupSettings,
  type BackupRepositoryConfigFE,
  type BackupSettingsSaveOutcome,
} from '@/services/backupApi';
import {
  setCodexPreserveOfficialAuthOnSwitch as setCodexPreserveOfficialAuthOnSwitchApi,
  setCodexDaemonRestartMode as setCodexDaemonRestartModeApi,
} from '@/services/codexApi';
import {
  setOpenCodeRuntimeRestartMode as setOpenCodeRuntimeRestartModeApi,
} from '@/services/opencodeApi';
import type { CodexDaemonRestartMode } from '@/types/codex';
import type { OpenCodeRuntimeRestartMode } from '@/types/opencode';
import {
  DEFAULT_ANTIGRAVITY_PROCESS_RESTART_MODE,
  normalizeAntigravityProcessRestartMode,
  type AntigravityProcessRestartMode,
} from '@/utils/antigravityProcessRestartMode';
import {
  DEFAULT_CLAUDE_DESKTOP_RESTART_MODE,
  normalizeClaudeDesktopRestartMode,
  type ClaudeDesktopRestartMode,
} from '@/features/coding/shared/desktopAppRestart/desktopAppRestart';
import { createKeepAwakeSettingsSlice, type KeepAwakeSettingsState } from './keepAwakeSettings';
import { backupSettingsStatePatch, buildLaunchOnStartupSettings } from './settingsStoreUtils';
import { getCachedRuntimeCapabilities } from '@/platform/runtimeCapabilities';
import { resolveVisibleTabsForRuntime } from '@/utils/runtimeVisibleTabs';
import { DEFAULT_UI_ZOOM, normalizeUiZoom } from '@/utils/uiZoom';

// Re-export types for convenience (using camelCase for frontend)
export interface WebDAVConfigFE {
  url: string;
  username: string;
  password: string;
  remotePath: string;
  hostLabel: string;
}

export interface S3ConfigFE {
  accessKey: string;
  secretKey: string;
  bucket: string;
  region: string;
  prefix: string;
  endpointUrl: string;
  forcePathStyle: boolean;
  publicDomain: string;
}

export type BackupType = 'local' | 'webdav' | 'repository';

/** Payload for the unified backup settings save (all channels + encryption). */
export interface BackupSettingsFormValues {
  backupType: BackupType;
  localBackupPath: string;
  webdav: WebDAVConfigFE;
  backupEncryptionEnabled: boolean;
  /** Submit a new password; omit to keep the stored credential. */
  encryptionPassword?: string;
  repository: BackupRepositoryConfigFE;
  /** Empty keeps the stored token (platform switch still requires a new one). */
  repositoryToken?: string;
  backupImageAssetsEnabled: boolean;
  backupCliConfigFilesEnabled: boolean;
  /** Include installed plugin content (local plugin files, credentials, private data). */
  backupPluginsEnabled: boolean;
  backupCustomEntries: BackupCustomEntry[];
  backupFileFilterRules: BackupFileFilterRule[];
  autoBackupEnabled: boolean;
  autoBackupIntervalDays: number;
  autoBackupMaxKeep: number;
}

interface SettingsState extends KeepAwakeSettingsState {
  // Loading state
  isLoading: boolean;
  isInitialized: boolean;

  // Backup settings
  backupType: BackupType;
  localBackupPath: string;
  webdav: WebDAVConfigFE;
  lastBackupTime: string | null;
  backupImageAssetsEnabled: boolean;
  backupCliConfigFilesEnabled: boolean;
  /** Include installed plugin content (local plugin files, credentials, private data). */
  backupPluginsEnabled: boolean;
  backupCustomEntries: BackupCustomEntry[];
  backupFileFilterRules: BackupFileFilterRule[];
  /** Encryption switch persisted in settings; the password lives in the OS credential store. */
  backupEncryptionEnabled: boolean;

  // S3 storage settings
  s3: S3ConfigFE;

  // Window settings
  launchOnStartup: boolean;
  minimizeToTrayOnClose: boolean;
  startMinimized: boolean;
  startLightweight: boolean;
  lightweightOnClose: boolean;
  /** Desktop interface zoom percentage (80–150, default 100). */
  uiZoom: number;

  // Proxy settings
  proxyMode: ProxyMode;
  proxyUrl: string;
  /** Named proxy profile the global `custom` mode points at. */
  activeProxyId: string | null;

  // Auto backup settings
  autoBackupEnabled: boolean;
  autoBackupIntervalDays: number;
  autoBackupMaxKeep: number;
  lastAutoBackupTime: string | null;

  // Update settings
  autoCheckUpdate: boolean;
  receiveBetaUpdates: boolean;
  updateGithubMirror: string;

  // Tab visibility settings
  visibleTabs: string[];
  /** Right-side toolbar entries collapsed by default. */
  collapsedToolbarTabs: string[];
  /** User-dragged right-side toolbar order; empty means the platform default. */
  rightToolbarOrder: string[];

  // Navigation layout settings
  /** Primary navigation layout: `top` = top tab bar, `left` = left sidebar. */
  navLayout: NavLayout;
  /** Whether the left navigation sidebar is collapsed to icon-only width. */
  leftNavCollapsed: boolean;

  // Sidebar visibility settings
  sidebarHiddenByPage: SidebarHiddenByPage;

  // OpenCode options
  opencodeAllowClearAppliedOhMyConfig: boolean;
  opencodeUseLegacyOhMyConfig: boolean;
  opencodeOmoUpgradeConfirmed: boolean;
  opencodeDualWriteReasoningVariant: boolean;
  /** What to do after writing config while an OpenCode runtime process still holds the old config. */
  opencodeRuntimeRestartMode: OpenCodeRuntimeRestartMode;

  // Codex options
  codexPreserveOfficialAuthOnSwitch: boolean;
  /** What to do after an apply while a Codex process still holds the old config. */
  codexDaemonRestartMode: CodexDaemonRestartMode;
  /** What to do after an apply while Claude Desktop still holds the old config. */
  claudeDesktopRestartMode: ClaudeDesktopRestartMode;
  codexUnifiedSessionHistoryEnabled: boolean;

  // Antigravity options
  /** What to do while old `agy` / desktop processes still hold stale state. */
  antigravityProcessRestartMode: AntigravityProcessRestartMode;

  // Claude Code options
  claudeCliLaunchFullAccess: boolean;
  /** Append `--dangerously-bypass-approvals-and-sandbox` to the Codex CLI launch. */
  codexCliLaunchFullAccess: boolean;
  /** Mirror the applied Claude provider's model list into Paseo's config.json. */
  syncClaudeModelsToPaseo: boolean;
  /** Mirror the applied Codex provider's model list into Paseo's config.json. */
  syncCodexModelsToPaseo: boolean;
  /** Windows terminal preference for the Claude / Codex CLI launch: 'cmd' | 'powershell' | 'wt'. */
  preferredTerminal: string | null;

  // Manual CLI paths by command name (e.g. opencode, claude, grok, pi, omp, hermes, dsh, openclaw)
  cliManualPaths: Record<string, string>;

  // Actions
  initSettings: () => Promise<void>;
  /**
   * Unified backup settings save: patches only backup-related settings fields,
   * updates the repository connection record, and stores a newly submitted
   * encryption password. Throws on validation/save failure so the modal can keep
   * the draft and show the error.
   */
  saveBackupSettingsUnified: (
    config: BackupSettingsFormValues
  ) => Promise<BackupSettingsSaveOutcome>;
  setS3: (config: Partial<S3ConfigFE>) => Promise<void>;
  setLastBackupTime: (time: string | null) => Promise<void>;
  setLaunchOnStartup: (enabled: boolean) => Promise<void>;
  setMinimizeToTrayOnClose: (enabled: boolean) => Promise<void>;
  setStartMinimized: (enabled: boolean) => Promise<void>;
  setStartLightweight: (enabled: boolean) => Promise<void>;
  setLightweightOnClose: (enabled: boolean) => Promise<void>;
  setProxyMode: (mode: ProxyMode) => Promise<void>;
  setProxyUrl: (url: string) => Promise<void>;
  /** Persist global proxy mode plus the selected named proxy profile in one save. */
  setGlobalProxy: (mode: ProxyMode, activeProxyId: string | null) => Promise<void>;
  setLastAutoBackupTime: (time: string) => void;
  setAutoCheckUpdate: (enabled: boolean) => Promise<void>;
  setReceiveBetaUpdates: (enabled: boolean) => Promise<void>;
  setUpdateGithubMirror: (mirror: string) => Promise<void>;
  setVisibleTabs: (tabs: string[]) => Promise<void>;
  setCollapsedToolbarTabs: (tabs: string[]) => Promise<void>;
  setRightToolbarOrder: (order: string[]) => Promise<void>;
  setNavLayout: (layout: NavLayout) => Promise<void>;
  setLeftNavCollapsed: (collapsed: boolean) => Promise<void>;
  /** Persist the desktop interface zoom percentage (optimistic, rolls back on failure). */
  setUiZoom: (zoom: number) => Promise<void>;
  /**
   * Save visibility and collapsed entries in one settings write. Hiding a
   * right-side entry must also drop its collapsed mark; two concurrent full
   * saves could otherwise overwrite each other.
   */
  setToolbarTabVisibility: (visibleTabs: string[], collapsedToolbarTabs: string[]) => Promise<void>;
  setSidebarHidden: (page: SidebarPageKey, hidden: boolean) => Promise<void>;
  setOpencodeAllowClearAppliedOhMyConfig: (enabled: boolean) => Promise<void>;
  setOpencodeUseLegacyOhMyConfig: (enabled: boolean) => Promise<void>;
  setOpencodeOmoUpgradeConfirmed: (confirmed: boolean) => Promise<void>;
  setOpencodeDualWriteReasoningVariant: (enabled: boolean) => Promise<void>;
  setOpenCodeRuntimeRestartMode: (mode: OpenCodeRuntimeRestartMode) => Promise<void>;
  setCodexPreserveOfficialAuthOnSwitch: (enabled: boolean) => Promise<void>;
  setCodexDaemonRestartMode: (mode: CodexDaemonRestartMode) => Promise<void>;
  /** Persist the three-state Claude Desktop restart handling preference. */
  setClaudeDesktopRestartMode: (mode: ClaudeDesktopRestartMode) => Promise<void>;
  setCodexUnifiedSessionHistoryEnabled: (enabled: boolean) => void;
  /** Persist the three-state Antigravity old-process handling preference. */
  setAntigravityProcessRestartMode: (mode: AntigravityProcessRestartMode) => Promise<void>;
  setClaudeCliLaunchFullAccess: (enabled: boolean) => Promise<void>;
  setCodexCliLaunchFullAccess: (enabled: boolean) => Promise<void>;
  /** Persist the switch and sync the applied provider into local Paseo when enabled. */
  setSyncClaudeModelsToPaseo: (enabled: boolean) => Promise<PaseoModelSyncToggleResult>;
  /** Persist the switch and sync the applied provider into local Paseo when enabled. */
  setSyncCodexModelsToPaseo: (enabled: boolean) => Promise<PaseoModelSyncToggleResult>;
  setPreferredTerminal: (terminal: string) => Promise<void>;
  setManualCliPath: (commandName: string, path: string) => Promise<string>;
}

// Convert backend snake_case to frontend camelCase
const toFrontendWebDAV = (webdav: WebDAVConfig): WebDAVConfigFE => ({
  url: webdav.url,
  username: webdav.username,
  password: webdav.password,
  remotePath: webdav.remote_path,
  hostLabel: webdav.host_label,
});

const toFrontendS3 = (s3: S3Config): S3ConfigFE => ({
  accessKey: s3.access_key,
  secretKey: s3.secret_key,
  bucket: s3.bucket,
  region: s3.region,
  prefix: s3.prefix,
  endpointUrl: s3.endpoint_url,
  forcePathStyle: s3.force_path_style,
  publicDomain: s3.public_domain,
});

// Convert frontend camelCase to backend snake_case
const toBackendS3 = (s3: S3ConfigFE): S3Config => ({
  access_key: s3.accessKey,
  secret_key: s3.secretKey,
  bucket: s3.bucket,
  region: s3.region,
  prefix: s3.prefix,
  endpoint_url: s3.endpointUrl,
  force_path_style: s3.forcePathStyle,
  public_domain: s3.publicDomain,
});

const defaultWebDAV: WebDAVConfigFE = {
  url: '',
  username: '',
  password: '',
  remotePath: '',
  hostLabel: '',
};

const defaultS3: S3ConfigFE = {
  accessKey: '',
  secretKey: '',
  bucket: '',
  region: '',
  prefix: '',
  endpointUrl: '',
  forcePathStyle: false,
  publicDomain: '',
};

/** Monotonic sequence guarding `setUiZoom` against out-of-order responses. */
let uiZoomRequestSeq = 0;

export const useSettingsStore = create<SettingsState>()((set, get) => ({
  ...createKeepAwakeSettingsSlice(set, { getSettings, saveSettings, setKeepAwake }),
  isLoading: false,
  isInitialized: false,
  backupType: 'local' as BackupType,
  localBackupPath: '',
  webdav: defaultWebDAV,
  s3: defaultS3,
  lastBackupTime: null,
  backupImageAssetsEnabled: true,
  backupCliConfigFilesEnabled: true,
  backupPluginsEnabled: true,
  backupCustomEntries: [],
  backupFileFilterRules: [],
  backupEncryptionEnabled: false,
  launchOnStartup: true,
  minimizeToTrayOnClose: true,
  startMinimized: false,
  startLightweight: false,
  lightweightOnClose: false,
  uiZoom: DEFAULT_UI_ZOOM,
  proxyMode: 'system',
  proxyUrl: '',
  activeProxyId: null,
  autoBackupEnabled: false,
  autoBackupIntervalDays: 7,
  autoBackupMaxKeep: 10,
  lastAutoBackupTime: null,
  autoCheckUpdate: true,
  receiveBetaUpdates: false,
  updateGithubMirror: '',
  visibleTabs: defaultSettings.visible_tabs,
  collapsedToolbarTabs: defaultSettings.collapsed_toolbar_tabs,
  rightToolbarOrder: defaultSettings.right_toolbar_order,
  navLayout: defaultSettings.nav_layout,
  leftNavCollapsed: defaultSettings.left_nav_collapsed,
  sidebarHiddenByPage: normalizeSidebarHiddenByPage(),
  opencodeAllowClearAppliedOhMyConfig: false,
  opencodeUseLegacyOhMyConfig: false,
  opencodeOmoUpgradeConfirmed: false,
  opencodeDualWriteReasoningVariant: false,
  opencodeRuntimeRestartMode: 'prompt',
  codexPreserveOfficialAuthOnSwitch: false,
  codexDaemonRestartMode: 'prompt',
  claudeDesktopRestartMode: DEFAULT_CLAUDE_DESKTOP_RESTART_MODE,
  codexUnifiedSessionHistoryEnabled: false,
  antigravityProcessRestartMode: DEFAULT_ANTIGRAVITY_PROCESS_RESTART_MODE,
  claudeCliLaunchFullAccess: false,
  codexCliLaunchFullAccess: false,
  syncClaudeModelsToPaseo: false,
  syncCodexModelsToPaseo: false,
  preferredTerminal: null,
  cliManualPaths: {},

  initSettings: async () => {
    if (get().isInitialized) return;

    set({ isLoading: true });
    try {
      const settings = await getSettings();
      set({
        backupType: (['local', 'webdav', 'repository'].includes(settings.backup_type)
          ? settings.backup_type
          : 'local') as BackupType,
        localBackupPath: settings.local_backup_path,
        webdav: toFrontendWebDAV(settings.webdav),
        s3: toFrontendS3(settings.s3),
        lastBackupTime: settings.last_backup_time,
        backupImageAssetsEnabled: settings.backup_image_assets_enabled ?? true,
        backupCliConfigFilesEnabled: settings.backup_cli_config_files_enabled ?? true,
        backupPluginsEnabled: settings.backup_plugins_enabled ?? true,
        backupCustomEntries: settings.backup_custom_entries ?? [],
        backupFileFilterRules: settings.backup_file_filter_rules ?? [],
        backupEncryptionEnabled: settings.backup_encryption?.enabled ?? false,
        launchOnStartup: settings.launch_on_startup,
        minimizeToTrayOnClose: settings.minimize_to_tray_on_close,
        startMinimized: settings.start_minimized ?? false,
        startLightweight: settings.start_lightweight ?? false,
        lightweightOnClose: settings.lightweight_on_close ?? false,
        uiZoom: normalizeUiZoom(settings.ui_zoom),
        keepComputerAwake: settings.keep_computer_awake ?? false,
        proxyMode: settings.proxy_mode ?? 'system',
        proxyUrl: settings.proxy_url || '',
        activeProxyId: settings.active_proxy_id ?? null,
        autoBackupEnabled: settings.auto_backup_enabled ?? false,
        autoBackupIntervalDays: settings.auto_backup_interval_days ?? 7,
        autoBackupMaxKeep: settings.auto_backup_max_keep ?? 10,
        lastAutoBackupTime: settings.last_auto_backup_time ?? null,
        autoCheckUpdate: settings.auto_check_update ?? true,
        receiveBetaUpdates: settings.receive_beta_updates ?? false,
        updateGithubMirror: settings.update_github_mirror ?? '',
        visibleTabs: resolveVisibleTabsForRuntime(
          settings.visible_tabs ?? defaultSettings.visible_tabs,
          getCachedRuntimeCapabilities(),
        ),
        collapsedToolbarTabs: settings.collapsed_toolbar_tabs ?? [],
        rightToolbarOrder: settings.right_toolbar_order ?? [],
        navLayout: settings.nav_layout === 'left' ? 'left' : 'top',
        leftNavCollapsed: settings.left_nav_collapsed ?? false,
        sidebarHiddenByPage: normalizeSidebarHiddenByPage(settings.sidebar_hidden_by_page),
        opencodeAllowClearAppliedOhMyConfig: settings.opencode_allow_clear_applied_oh_my_config ?? false,
        opencodeUseLegacyOhMyConfig: settings.opencode_use_legacy_oh_my_config ?? false,
        opencodeOmoUpgradeConfirmed: settings.opencode_omo_upgrade_confirmed ?? false,
        opencodeDualWriteReasoningVariant: settings.opencode_dual_write_reasoning_variant ?? false,
        opencodeRuntimeRestartMode: settings.opencode_runtime_restart_mode ?? 'prompt',
        codexPreserveOfficialAuthOnSwitch: settings.codex_preserve_official_auth_on_switch ?? false,
        codexDaemonRestartMode: settings.codex_daemon_restart_mode ?? 'prompt',
        claudeDesktopRestartMode: normalizeClaudeDesktopRestartMode(
          settings.claude_desktop_restart_mode,
        ),
        codexUnifiedSessionHistoryEnabled: settings.codex_unified_session_history_enabled ?? false,
        antigravityProcessRestartMode: normalizeAntigravityProcessRestartMode(
          settings.antigravity_process_restart_mode,
        ),
        claudeCliLaunchFullAccess: settings.claude_cli_launch_full_access ?? false,
        codexCliLaunchFullAccess: settings.codex_cli_launch_full_access ?? false,
        syncClaudeModelsToPaseo: settings.sync_claude_models_to_paseo ?? false,
        syncCodexModelsToPaseo: settings.sync_codex_models_to_paseo ?? false,
        preferredTerminal: settings.preferred_terminal ?? null,
        cliManualPaths: settings.cli_manual_paths ?? {},
        isInitialized: true,
      });
    } catch (error) {
      console.error('Failed to load settings:', error);
    } finally {
      set({ isLoading: false });
    }
  },

  saveBackupSettingsUnified: async (config) => {
    const outcome = await saveBackupSettings({
      backup_type: config.backupType,
      local_backup_path: config.localBackupPath,
      webdav: {
        url: config.webdav.url,
        username: config.webdav.username,
        password: config.webdav.password,
        remote_path: config.webdav.remotePath,
        host_label: config.webdav.hostLabel,
      },
      backup_encryption_enabled: config.backupEncryptionEnabled,
      encryption_password: config.encryptionPassword || undefined,
      repository: config.repository,
      repository_token: config.repositoryToken || undefined,
      backup_image_assets_enabled: config.backupImageAssetsEnabled,
      backup_cli_config_files_enabled: config.backupCliConfigFilesEnabled,
      backup_plugins_enabled: config.backupPluginsEnabled,
      backup_custom_entries: config.backupCustomEntries,
      backup_file_filter_rules: config.backupFileFilterRules,
      auto_backup_enabled: config.autoBackupEnabled,
      auto_backup_interval_days: config.autoBackupIntervalDays,
      auto_backup_max_keep: config.autoBackupMaxKeep,
    });

    // Reflect the saved state; concurrent settings writes are untouched because the
    // backend patches only backup-related fields. The shared patch helper keeps
    // every submitted field (including auto-backup parameters) in sync.
    set(backupSettingsStatePatch(config, outcome));
    return outcome;
  },

  setS3: async (config) => {
    const state = get();
    const newS3 = { ...state.s3, ...config };

    set({ s3: newS3 });

    // Get current settings and update
    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      s3: toBackendS3(newS3),
    };
    await saveSettings(newSettings);
  },

  setLastBackupTime: async (time) => {
    set({ lastBackupTime: time });

    // Get current settings and update
    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      last_backup_time: time,
    };
    await saveSettings(newSettings);
  },

  setLaunchOnStartup: async (enabled) => {
    const currentStartMinimized = get().startMinimized;
    set({
      launchOnStartup: enabled,
      startMinimized: enabled ? currentStartMinimized : false,
    });

    const currentSettings = await getSettings();
    const updatedSettings = buildLaunchOnStartupSettings(currentSettings, enabled);
    await saveSettings(updatedSettings);

    // Apply the OS-level side effect after the preference is persisted.
    await setAutoLaunch(enabled);
  },

  setMinimizeToTrayOnClose: async (enabled) => {
    set({ minimizeToTrayOnClose: enabled });

    // Update database
    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      minimize_to_tray_on_close: enabled,
    };
    await saveSettings(newSettings);
  },

  setStartMinimized: async (enabled) => {
    set({ startMinimized: enabled });

    // Update database
    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      start_minimized: enabled,
    };
    await saveSettings(newSettings);
  },

  setStartLightweight: async (enabled) => {
    set({ startLightweight: enabled });

    // Update database
    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      start_lightweight: enabled,
    };
    await saveSettings(newSettings);
  },

  setLightweightOnClose: async (enabled) => {
    set({ lightweightOnClose: enabled });

    // Update database
    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      lightweight_on_close: enabled,
    };
    await saveSettings(newSettings);
  },

  setProxyMode: async (mode) => {
    set({ proxyMode: mode });

    // Update database
    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      proxy_mode: mode,
    };
    await saveSettings(newSettings);
  },

  setProxyUrl: async (url) => {
    set({ proxyUrl: url });

    // Update database
    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      proxy_url: url,
    };
    await saveSettings(newSettings);
  },

  setGlobalProxy: async (mode, activeProxyId) => {
    const previous = {
      proxyMode: get().proxyMode,
      activeProxyId: get().activeProxyId,
    };
    set({ proxyMode: mode, activeProxyId });

    try {
      const currentSettings = await getSettings();
      const newSettings: AppSettings = {
        ...currentSettings,
        proxy_mode: mode,
        active_proxy_id: activeProxyId,
      };
      await saveSettings(newSettings);
    } catch (error) {
      set(previous);
      throw error;
    }
  },

  setLastAutoBackupTime: (time) => {
    set({ lastAutoBackupTime: time });
  },

  setAutoCheckUpdate: async (enabled) => {
    set({ autoCheckUpdate: enabled });

    // Update database
    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      auto_check_update: enabled,
    };
    await saveSettings(newSettings);
  },

  setReceiveBetaUpdates: async (enabled) => {
    set({ receiveBetaUpdates: enabled });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      receive_beta_updates: enabled,
    };
    await saveSettings(newSettings);
  },

  setUpdateGithubMirror: async (mirror) => {
    set({ updateGithubMirror: mirror });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      update_github_mirror: mirror,
    };
    await saveSettings(newSettings);
  },

  setVisibleTabs: async (tabs) => {
    set({ visibleTabs: tabs });

    // Update database
    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      visible_tabs: tabs,
    };
    await saveSettings(newSettings);
  },

  setCollapsedToolbarTabs: async (tabs) => {
    set({ collapsedToolbarTabs: tabs });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      collapsed_toolbar_tabs: tabs,
    };
    await saveSettings(newSettings);
  },

  setRightToolbarOrder: async (order) => {
    set({ rightToolbarOrder: order });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      right_toolbar_order: order,
    };
    await saveSettings(newSettings);
  },

  setNavLayout: async (layout) => {
    const previousLayout = get().navLayout;
    set({ navLayout: layout });

    try {
      const currentSettings = await getSettings();
      const newSettings: AppSettings = {
        ...currentSettings,
        nav_layout: layout,
      };
      await saveSettings(newSettings);
    } catch (error) {
      set({ navLayout: previousLayout });
      throw error;
    }
  },

  setLeftNavCollapsed: async (collapsed) => {
    const previousValue = get().leftNavCollapsed;
    set({ leftNavCollapsed: collapsed });

    try {
      const currentSettings = await getSettings();
      const newSettings: AppSettings = {
        ...currentSettings,
        left_nav_collapsed: collapsed,
      };
      await saveSettings(newSettings);
    } catch (error) {
      set({ leftNavCollapsed: previousValue });
      throw error;
    }
  },

  setUiZoom: async (zoom) => {
    const previous = get().uiZoom;
    const normalized = normalizeUiZoom(zoom);
    const requestSeq = ++uiZoomRequestSeq;
    set({ uiZoom: normalized });

    try {
      const saved = await setUiZoomApi(normalized);
      if (requestSeq === uiZoomRequestSeq) {
        set({ uiZoom: normalizeUiZoom(saved) });
      }
    } catch (error) {
      if (requestSeq === uiZoomRequestSeq) {
        set({ uiZoom: previous });
      }
      throw error;
    }
  },

  setToolbarTabVisibility: async (visibleTabs, collapsedToolbarTabs) => {
    set({ visibleTabs, collapsedToolbarTabs });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      visible_tabs: visibleTabs,
      collapsed_toolbar_tabs: collapsedToolbarTabs,
    };
    await saveSettings(newSettings);
  },

  setSidebarHidden: async (page, hidden) => {
    const currentVisibility = normalizeSidebarHiddenByPage(get().sidebarHiddenByPage);
    const nextVisibility = {
      ...currentVisibility,
      [page]: hidden,
    };

    set({ sidebarHiddenByPage: nextVisibility });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      sidebar_hidden_by_page: normalizeSidebarHiddenByPage({
        ...currentSettings.sidebar_hidden_by_page,
        [page]: nextVisibility[page],
      }),
    };
    await saveSettings(newSettings);
  },

  setOpencodeAllowClearAppliedOhMyConfig: async (enabled) => {
    set({ opencodeAllowClearAppliedOhMyConfig: enabled });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      opencode_allow_clear_applied_oh_my_config: enabled,
    };
    await saveSettings(newSettings);
  },

  setOpencodeUseLegacyOhMyConfig: async (enabled) => {
    set({ opencodeUseLegacyOhMyConfig: enabled });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      opencode_use_legacy_oh_my_config: enabled,
    };
    await saveSettings(newSettings);
  },

  setOpencodeOmoUpgradeConfirmed: async (confirmed) => {
    set({ opencodeOmoUpgradeConfirmed: confirmed });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      opencode_omo_upgrade_confirmed: confirmed,
    };
    await saveSettings(newSettings);
  },

  setOpencodeDualWriteReasoningVariant: async (enabled) => {
    set({ opencodeDualWriteReasoningVariant: enabled });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      opencode_dual_write_reasoning_variant: enabled,
    };
    await saveSettings(newSettings);
  },

  setOpenCodeRuntimeRestartMode: async (mode) => {
    // Backend persists and echoes the value back; no optimistic flip, so a
    // rejected mode cannot leave the store disagreeing with the database.
    const result = await setOpenCodeRuntimeRestartModeApi(mode);
    set({ opencodeRuntimeRestartMode: result.mode });
  },

  setCodexPreserveOfficialAuthOnSwitch: async (enabled) => {
    // Persist + re-project the currently applied Codex provider via the dedicated
    // backend command (direct apply, or restore → apply → re-engage under Gateway).
    const result = await setCodexPreserveOfficialAuthOnSwitchApi(enabled);
    set({ codexPreserveOfficialAuthOnSwitch: result.enabled });
  },

  setCodexDaemonRestartMode: async (mode) => {
    // Backend persists and echoes the value back; no optimistic flip, so a
    // rejected mode cannot leave the store disagreeing with the database.
    const result = await setCodexDaemonRestartModeApi(mode);
    set({ codexDaemonRestartMode: result.mode });
  },

  setClaudeDesktopRestartMode: async (mode) => {
    const previousValue = get().claudeDesktopRestartMode;
    set({ claudeDesktopRestartMode: mode });

    try {
      const currentSettings = await getSettings();
      const newSettings: AppSettings = {
        ...currentSettings,
        claude_desktop_restart_mode: mode,
      };
      await saveSettings(newSettings);
    } catch (error) {
      // Keep the selection in sync with the database; the caller shows the error.
      set({ claudeDesktopRestartMode: previousValue });
      throw error;
    }
  },

  setCodexUnifiedSessionHistoryEnabled: (enabled) => {
    set({ codexUnifiedSessionHistoryEnabled: enabled });
  },

  setClaudeCliLaunchFullAccess: async (enabled) => {
    set({ claudeCliLaunchFullAccess: enabled });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      claude_cli_launch_full_access: enabled,
    };
    await saveSettings(newSettings);
  },

  setCodexCliLaunchFullAccess: async (enabled) => {
    set({ codexCliLaunchFullAccess: enabled });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      codex_cli_launch_full_access: enabled,
    };
    await saveSettings(newSettings);
  },

  setAntigravityProcessRestartMode: async (mode) => {
    const previousValue = get().antigravityProcessRestartMode;
    set({ antigravityProcessRestartMode: mode });

    try {
      const currentSettings = await getSettings();
      const newSettings: AppSettings = {
        ...currentSettings,
        antigravity_process_restart_mode: mode,
      };
      await saveSettings(newSettings);
    } catch (error) {
      // Keep the selection in sync with the database; the caller shows the error.
      set({ antigravityProcessRestartMode: previousValue });
      throw error;
    }
  },

  setSyncClaudeModelsToPaseo: async (enabled) => {
    // The backend persists first, then attempts the immediate local sync. A
    // sync warning does not undo the switch; the next apply retries.
    const result = await setClaudePaseoModelSyncEnabled(enabled);
    set({ syncClaudeModelsToPaseo: result.enabled });
    return result;
  },

  setSyncCodexModelsToPaseo: async (enabled) => {
    const result = await setCodexPaseoModelSyncEnabled(enabled);
    set({ syncCodexModelsToPaseo: result.enabled });
    return result;
  },

  setPreferredTerminal: async (terminal) => {
    set({ preferredTerminal: terminal });

    const currentSettings = await getSettings();
    const newSettings: AppSettings = {
      ...currentSettings,
      preferred_terminal: terminal,
    };
    await saveSettings(newSettings);
  },

  setManualCliPath: async (commandName, path) => {
    const version = await saveManualCliPath(commandName, path);

    const currentSettings = await getSettings();
    const cliManualPaths = { ...(currentSettings.cli_manual_paths ?? {}) };
    if (path.trim()) {
      cliManualPaths[commandName] = path.trim();
    } else {
      delete cliManualPaths[commandName];
    }
    set({ cliManualPaths });
    return version;
  },
}));
