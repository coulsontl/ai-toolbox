/**
 * Codex API Service
 *
 * Handles all Codex configuration related communication with the Tauri backend.
 */

import { invoke } from '@tauri-apps/api/core';
import type {
  CodexProvider,
  CodexOfficialAccount,
  CodexOfficialModelsResponse,
  CodexCommonConfig,
  CodexCommonConfigInput,
  ConfigPathInfo,
  CodexLocalConfigInput,
  CodexSettings,
  CodexInstalledPlugin,
  CodexMarketplacePlugin,
  CodexPluginActionInput,
  CodexPluginBulkActionInput,
  CodexPluginBulkActionResult,
  CodexPluginMarketplace,
  CodexPluginRuntimeStatus,
  CodexPluginWorkspaceRoot,
  CodexPluginWorkspaceRootInput,
  CodexHistorySourceMode,
  CodexHistorySyncStatus,
  CodexHistoryBackupResult,
  CodexHistorySyncResult,
  CodexHistoryRestoreResult,
  CodexHistoryLegacyHint,
  CodexUnifiedHistoryRestoreResult,
  CodexUnifiedSessionHistoryUpdateResult,
  CodexMemoriesSourceMode,
  CodexMemoriesListResult,
  CodexMemoryFileContent,
  CodexScratchResidue,
  CodexScratchCleanResult,
  CodexDaemonStatus,
  CodexDaemonRestartMode,
} from '@/types/codex';
import type { OpenCodeAllApiHubProvider, OpenCodeAllApiHubProvidersResult } from '@/services/opencodeApi';

/**
 * Get Codex config directory path
 */
export const getCodexConfigPath = async (): Promise<string> => {
  return await invoke<string>('get_codex_config_dir_path');
};

export const getCodexRootPathInfo = async (): Promise<ConfigPathInfo> => {
  return await invoke<ConfigPathInfo>('get_codex_root_path_info');
};

export const getCodexHistorySyncStatus = async (
  sourceMode: CodexHistorySourceMode = 'all',
): Promise<CodexHistorySyncStatus> => {
  return await invoke<CodexHistorySyncStatus>('get_codex_history_sync_status', {
    input: { sourceMode },
  });
};

export const backupCodexHistory = async (
  sourceMode: CodexHistorySourceMode = 'all',
): Promise<CodexHistoryBackupResult> => {
  return await invoke<CodexHistoryBackupResult>('backup_codex_history', {
    input: { sourceMode },
  });
};

export interface CodexHistorySyncFilter {
  sourceProviders: string[];
  includeMissingProvider: boolean;
}

export const getCodexHistoryLegacyHint = async (
  sourceMode: CodexHistorySourceMode = 'all',
): Promise<CodexHistoryLegacyHint> => {
  return await invoke<CodexHistoryLegacyHint>('get_codex_history_legacy_hint', {
    input: { sourceMode },
  });
};

export const syncCodexHistory = async (
  sourceMode: CodexHistorySourceMode = 'all',
  filter?: CodexHistorySyncFilter,
): Promise<CodexHistorySyncResult> => {
  return await invoke<CodexHistorySyncResult>('sync_codex_history', {
    input: filter ? { sourceMode, ...filter } : { sourceMode },
  });
};

export const restoreLatestCodexHistoryBackup = async (
  sourceMode: CodexHistorySourceMode = 'all',
): Promise<CodexHistoryRestoreResult> => {
  return await invoke<CodexHistoryRestoreResult>('restore_latest_codex_history_backup', {
    input: { sourceMode },
  });
};

export const setCodexUnifiedSessionHistory = async (
  enabled: boolean,
  migrateExisting = false,
): Promise<CodexUnifiedSessionHistoryUpdateResult> => {
  return await invoke<CodexUnifiedSessionHistoryUpdateResult>('set_codex_unified_session_history', {
    input: {
      enabled,
      migrateExisting,
    },
  });
};

export const setCodexPreserveOfficialAuthOnSwitch = async (
  enabled: boolean,
): Promise<{ enabled: boolean }> => {
  return await invoke<{ enabled: boolean }>('set_codex_preserve_official_auth_on_switch', {
    input: { enabled },
  });
};

export const hasCodexUnifiedHistoryBackup = async (): Promise<boolean> => {
  return await invoke<boolean>('has_codex_unified_history_backup');
};

export const restoreCodexUnifiedSessionHistory = async (): Promise<CodexUnifiedHistoryRestoreResult> => {
  return await invoke<CodexUnifiedHistoryRestoreResult>('restore_codex_unified_session_history');
};

/**
 * Get Codex config.toml file path
 */
export const getCodexConfigFilePath = async (): Promise<string> => {
  return await invoke<string>('get_codex_config_file_path');
};

export const getCodexPluginRuntimeStatus = async (): Promise<CodexPluginRuntimeStatus> => {
  return await invoke<CodexPluginRuntimeStatus>('get_codex_plugin_runtime_status');
};

export const listCodexInstalledPlugins = async (): Promise<CodexInstalledPlugin[]> => {
  return await invoke<CodexInstalledPlugin[]>('list_codex_installed_plugins');
};

export const listCodexMarketplaces = async (): Promise<CodexPluginMarketplace[]> => {
  return await invoke<CodexPluginMarketplace[]>('list_codex_marketplaces');
};

export const listCodexPluginWorkspaceRoots = async (): Promise<CodexPluginWorkspaceRoot[]> => {
  return await invoke<CodexPluginWorkspaceRoot[]>('list_codex_plugin_workspace_roots');
};

export const addCodexPluginWorkspaceRoot = async (
  input: CodexPluginWorkspaceRootInput,
): Promise<void> => {
  await invoke('add_codex_plugin_workspace_root', { input });
};

export const removeCodexPluginWorkspaceRoot = async (
  input: CodexPluginWorkspaceRootInput,
): Promise<void> => {
  await invoke('remove_codex_plugin_workspace_root', { input });
};

export const listCodexMarketplacePlugins = async (): Promise<CodexMarketplacePlugin[]> => {
  return await invoke<CodexMarketplacePlugin[]>('list_codex_marketplace_plugins');
};

export const installCodexPlugin = async (input: CodexPluginActionInput): Promise<void> => {
  await invoke('install_codex_plugin', { input });
};

export const enableCodexPlugin = async (input: CodexPluginActionInput): Promise<void> => {
  await invoke('enable_codex_plugin', { input });
};

export const disableCodexPlugin = async (input: CodexPluginActionInput): Promise<void> => {
  await invoke('disable_codex_plugin', { input });
};

export const setCodexInstalledPluginsEnabled = async (
  input: CodexPluginBulkActionInput,
): Promise<CodexPluginBulkActionResult> => {
  return await invoke<CodexPluginBulkActionResult>('set_codex_installed_plugins_enabled', {
    input,
  });
};

export const uninstallCodexPlugin = async (input: CodexPluginActionInput): Promise<void> => {
  await invoke('uninstall_codex_plugin', { input });
};

export const enableCodexPluginsFeature = async (): Promise<void> => {
  await invoke('enable_codex_plugins_feature');
};

/**
 * Reveal Codex config folder in file explorer
 */
export const revealCodexConfigFolder = async (): Promise<void> => {
  await invoke('reveal_codex_config_folder');
};

/**
 * List all Codex providers
 */
export const listCodexProviders = async (): Promise<CodexProvider[]> => {
  return await invoke<CodexProvider[]>('list_codex_providers');
};

export const listCodexOfficialAccounts = async (providerId: string): Promise<CodexOfficialAccount[]> => {
  return await invoke<CodexOfficialAccount[]>('list_codex_official_accounts', { providerId });
};

export interface CodexBrowserOAuthStartResult {
  sessionId: string;
  authorizeUrl: string;
  /** Unix seconds. */
  expiresAt: number;
}

export const startCodexOfficialAccountOauth = async (
  providerId: string,
): Promise<CodexBrowserOAuthStartResult> => {
  return await invoke<CodexBrowserOAuthStartResult>('start_codex_official_account_oauth', {
    providerId,
  });
};

export const cancelCodexOfficialAccountOauth = async (
  sessionId: string,
): Promise<void> => {
  await invoke('cancel_codex_official_account_oauth', { sessionId });
};

export interface CodexDeviceAuthStartResult {
  sessionId: string;
  verificationUri: string;
  userCode: string;
  expiresAt: number;
  pollIntervalSeconds: number;
}

export const startCodexOfficialAccountDeviceAuth = async (
  providerId: string,
): Promise<CodexDeviceAuthStartResult> => {
  return await invoke<CodexDeviceAuthStartResult>('start_codex_official_account_device_auth', {
    providerId,
  });
};

export const cancelCodexOfficialAccountDeviceAuth = async (
  sessionId: string,
): Promise<void> => {
  await invoke('cancel_codex_official_account_device_auth', { sessionId });
};

export const saveCodexOfficialLocalAccount = async (
  providerId: string,
): Promise<CodexOfficialAccount> => {
  return await invoke<CodexOfficialAccount>('save_codex_official_local_account', { providerId });
};

export const importCodexOfficialAccountFromAuthJson = async (
  providerId: string,
  authJson: string,
): Promise<CodexOfficialAccount> => {
  return await invoke<CodexOfficialAccount>('import_codex_official_account_auth_json', {
    providerId,
    authJson,
  });
};

export const applyCodexOfficialAccount = async (
  providerId: string,
  accountId: string,
): Promise<void> => {
  await invoke('apply_codex_official_account', { providerId, accountId });
};

export const deleteCodexOfficialAccount = async (
  providerId: string,
  accountId: string,
): Promise<void> => {
  await invoke('delete_codex_official_account', { providerId, accountId });
};

export const refreshCodexOfficialAccountLimits = async (
  providerId: string,
  accountId: string,
): Promise<CodexOfficialAccount> => {
  return await invoke<CodexOfficialAccount>('refresh_codex_official_account_limits', {
    providerId,
    accountId,
  });
};

export const copyCodexOfficialAccountToken = async (
  providerId: string,
  accountId: string,
  tokenKind: 'access' | 'refresh',
): Promise<void> => {
  await invoke('copy_codex_official_account_token', {
    input: {
      providerId,
      accountId,
      tokenKind,
    },
  });
};

export const fetchCodexOfficialModels = async (
  planType?: string,
): Promise<CodexOfficialModelsResponse> => {
  return await invoke<CodexOfficialModelsResponse>('fetch_codex_official_models', {
    planType: planType || '',
  });
};

/**
 * Create a new Codex provider
 */
export const createCodexProvider = async (
  provider: Omit<CodexProvider, 'id' | 'createdAt' | 'updatedAt'>
): Promise<CodexProvider> => {
  return await invoke<CodexProvider>('create_codex_provider', { provider });
};

/**
 * Update an existing Codex provider
 */
export const updateCodexProvider = async (
  provider: CodexProvider
): Promise<CodexProvider> => {
  return await invoke<CodexProvider>('update_codex_provider', { provider });
};

/**
 * Delete a Codex provider
 */
export const deleteCodexProvider = async (id: string): Promise<void> => {
  await invoke('delete_codex_provider', { id });
};

/**
 * Select a Codex provider
 */
export const selectCodexProvider = async (id: string): Promise<void> => {
  await invoke('select_codex_provider', { id });
};

export async function toggleCodexProviderDisabled(
  providerId: string,
  isDisabled: boolean
): Promise<void> {
  await invoke('toggle_codex_provider_disabled', { providerId, isDisabled });
}

/**
 * Read Codex settings from files
 */
export const readCodexSettings = async (): Promise<CodexSettings> => {
  return await invoke<CodexSettings>('read_codex_settings');
};

/**
 * Get common configuration
 */
export const getCodexCommonConfig = async (): Promise<CodexCommonConfig | null> => {
  return await invoke<CodexCommonConfig | null>('get_codex_common_config');
};

export const extractCodexCommonConfigFromCurrentFile = async (): Promise<CodexCommonConfig> => {
  return await invoke<CodexCommonConfig>('extract_codex_common_config_from_current_file');
};

/**
 * Save common configuration
 */
export const saveCodexCommonConfig = async (input: CodexCommonConfigInput): Promise<void> => {
  await invoke('save_codex_common_config', { input });
};

/**
 * Reorder Codex providers
 */
export const reorderCodexProviders = async (ids: string[]): Promise<void> => {
  await invoke('reorder_codex_providers', { ids });
};

/**
 * Save local config (provider and/or common) into database
 */
export const saveCodexLocalConfig = async (
  input: CodexLocalConfigInput
): Promise<void> => {
  await invoke('save_codex_local_config', { input });
};

export const listCodexAllApiHubProviders = async (): Promise<OpenCodeAllApiHubProvidersResult> => {
  return await invoke<OpenCodeAllApiHubProvidersResult>('list_codex_all_api_hub_providers');
};

export const resolveCodexAllApiHubProviders = async (
  providerIds: string[]
): Promise<OpenCodeAllApiHubProvider[]> => {
  return await invoke<OpenCodeAllApiHubProvider[]>('resolve_codex_all_api_hub_providers', {
    request: { providerIds },
  });
};

// ============================================================================
// Codex memories management (issue #296)
// ============================================================================

export const listCodexMemories = async (
  sourceMode: CodexMemoriesSourceMode = 'local',
  relativePath = '',
): Promise<CodexMemoriesListResult> => {
  return await invoke<CodexMemoriesListResult>('list_codex_memories', {
    sourceMode,
    relativePath,
  });
};

export const readCodexMemoryFile = async (
  sourceMode: CodexMemoriesSourceMode,
  relativePath: string
): Promise<CodexMemoryFileContent> => {
  return await invoke<CodexMemoryFileContent>('read_codex_memory_file', {
    sourceMode,
    relativePath,
  });
};

export const writeCodexMemoryFile = async (
  sourceMode: CodexMemoriesSourceMode,
  relativePath: string,
  content: string,
  options?: { createNew?: boolean },
): Promise<void> => {
  await invoke('write_codex_memory_file', {
    sourceMode,
    relativePath,
    content,
    createNew: options?.createNew ?? false,
  });
};

export const renameCodexMemoryEntry = async (
  sourceMode: CodexMemoriesSourceMode,
  relativePath: string,
  newName: string
): Promise<void> => {
  await invoke('rename_codex_memory_entry', { sourceMode, relativePath, newName });
};

export const deleteCodexMemoryEntries = async (
  sourceMode: CodexMemoriesSourceMode,
  relativePaths: string[]
): Promise<void> => {
  await invoke('delete_codex_memory_entries', { sourceMode, relativePaths });
};

export const clearCodexMemories = async (sourceMode: CodexMemoriesSourceMode): Promise<void> => {
  await invoke('clear_codex_memories', { sourceMode });
};

export const revealCodexMemoriesFolder = async (
  sourceMode: CodexMemoriesSourceMode
): Promise<void> => {
  await invoke('reveal_codex_memories_folder', { sourceMode });
};

/**
 * Residue of project-less Codex chats: their generated workspaces and the
 * `[projects]` trust entries Codex wrote for them.
 */
export const scanCodexScratchResidue = async (
  sourceMode: CodexHistorySourceMode = 'all'
): Promise<CodexScratchResidue> => {
  return await invoke<CodexScratchResidue>('scan_codex_scratch_residue', { sourceMode });
};

export const cleanCodexScratchResidue = async (
  sourceMode: CodexHistorySourceMode,
  workspacePaths: string[],
  trustKeys: string[],
  dateDirs: string[]
): Promise<CodexScratchCleanResult> => {
  return await invoke<CodexScratchCleanResult>('clean_codex_scratch_residue', {
    sourceMode,
    workspacePaths,
    trustKeys,
    dateDirs,
  });
};

/**
 * Whether Codex's background app-server daemon is currently answering.
 *
 * Used after applying a provider: the daemon serves later Codex launches from
 * the config it read at startup, so a switch stays invisible until it restarts.
 */
export const getCodexDaemonStatus = async (): Promise<CodexDaemonStatus> => {
  return await invoke<CodexDaemonStatus>('get_codex_daemon_status');
};

/**
 * Restart the background daemon so it reloads the config AI Toolbox just wrote.
 */
export const restartCodexDaemon = async (): Promise<void> => {
  await invoke('restart_codex_daemon');
};

/**
 * Persist what to do after an apply while a Codex process still holds the old
 * config (issue #443). The backend rejects unknown modes and echoes the stored
 * one back so the store never disagrees with the database.
 */
export const setCodexDaemonRestartMode = async (
  mode: CodexDaemonRestartMode,
): Promise<{ mode: CodexDaemonRestartMode }> => {
  return await invoke<{ mode: CodexDaemonRestartMode }>(
    'set_codex_daemon_restart_mode',
    { input: { mode } },
  );
};

/**
 * Launch Codex CLI with a temporary provider profile.
 *
 * Does not rewrite the applied `config.toml` / `auth.json` and does not change
 * `is_applied`: the backend writes a throwaway profile under `CODEX_HOME`,
 * runs `codex --profile ...` in a terminal and deletes it on exit.
 */
export const launchCodexProviderCli = async (
  providerId: string,
  options?: { fullAccess?: boolean; cwd?: string; terminal?: string | null },
): Promise<void> => {
  await invoke('launch_codex_provider_cli', {
    providerId,
    fullAccess: options?.fullAccess ?? false,
    cwd: options?.cwd ?? null,
    terminal: options?.terminal ?? null,
  });
};
