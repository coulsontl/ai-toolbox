/**
 * App API Service
 *
 * Handles app-level operations like version info and updates.
 */

import { getVersion } from '@tauri-apps/api/app';
import { openUrl as openUrlExternal } from '@tauri-apps/plugin-opener';
import { invoke } from '@tauri-apps/api/core';
import { getCachedRuntimeCapabilities, isWebRuntime } from '@/platform/runtimeCapabilities';
import {
  notifyPresetModelsUpdated,
  PRESET_MODELS_REMOTE_URL,
  updatePresetModels,
  updateModelsDevCatalog,
} from '@/constants/presetModels';
import type {
  ModelsDevCatalogPayload,
  ModelsDevCatalogStatus,
  PresetModel,
} from '@/constants/presetModels';
import {
  NON_CHAT_PRESET_MODELS_REMOTE_URL,
  updateNonChatPresetModels,
} from '@/features/coding/plugins/utils/nonChatPresetModels';
import {
  markGatewayProviderProfilesInitialized,
  GATEWAY_PROVIDER_PROFILES_REMOTE_URL,
  updateGatewayProviderProfiles,
  type GatewayProviderProfileCatalog,
} from '@/features/coding/shared/gateway/providerProfiles';

export type {
  CatalogPresetModel,
  ModelsDevCatalogPayload,
  ModelsDevCatalogStatus,
} from '@/constants/presetModels';

const GITHUB_REPO = 'coulsontl/ai-toolbox';
export { GITHUB_REPO };
const GITHUB_URL = `https://github.com/${GITHUB_REPO}`;

export interface UpdateInfo {
  hasUpdate: boolean;
  currentVersion: string;
  latestVersion: string;
  releaseUrl: string;
  releaseNotes: string;
  signature?: string;
  url?: string;
  /** The app is Scoop-managed; the in-app updater is unavailable. */
  scoopInstall: boolean;
  /** The app came from the release `.deb`; the in-app updater is unavailable. */
  debInstall: boolean;
  /** The offered build is the rolling prerelease from the `beta` tag. */
  isBetaChannel: boolean;
}

interface UpdateCheckResult {
  has_update: boolean;
  current_version: string;
  latest_version: string;
  release_url: string;
  release_notes: string;
  signature?: string;
  url?: string;
  scoop_install?: boolean;
  is_beta_channel?: boolean;
  deb_install?: boolean;
}

/**
 * Get current app version
 */
export const getAppVersion = async (): Promise<string> => {
  return await getVersion();
};

/**
 * Check for updates from GitHub releases (via Tauri backend).
 *
 * `forceBeta` is only for the startup recovery screen: the `receive_beta_updates`
 * preference lives in the unreadable database there, so the user opts into the
 * beta channel explicitly. Unlike the normal path, a failed beta fetch is
 * reported as an error rather than degrading to "already up to date".
 */
export const checkForUpdates = async (options?: {
  forceBeta?: boolean;
  mirrorOverride?: string;
}): Promise<UpdateInfo> => {
  const payload: { forceBeta: boolean; mirrorOverride?: string } = {
    forceBeta: options?.forceBeta ?? false,
  };
  if (options?.mirrorOverride !== undefined) {
    payload.mirrorOverride = options.mirrorOverride;
  }
  const result = await invoke<UpdateCheckResult>('check_for_updates', payload);

  return {
    hasUpdate: result.has_update,
    currentVersion: result.current_version,
    latestVersion: result.latest_version,
    releaseUrl: result.release_url,
    releaseNotes: result.release_notes,
    signature: result.signature,
    url: result.url,
    scoopInstall: result.scoop_install ?? false,
    debInstall: result.deb_install ?? false,
    isBetaChannel: result.is_beta_channel ?? false,
  };
};

/**
 * Install the update if available.
 *
 * `forceBeta` must match the value used for the check: the backend re-selects
 * the channel at install time, so a beta check without a beta install would
 * only rediscover the stable release and fail.
 */
export const installUpdate = async (options?: {
  forceBeta?: boolean;
  mirrorOverride?: string;
}): Promise<boolean> => {
  const payload: { forceBeta: boolean; mirrorOverride?: string } = {
    forceBeta: options?.forceBeta ?? false,
  };
  if (options?.mirrorOverride !== undefined) {
    payload.mirrorOverride = options.mirrorOverride;
  }
  return await invoke('install_update', payload);
};

/**
 * Latest release download page (used as the manual-download fallback when
 * the in-app auto-updater is unavailable or fails).
 */
export const LATEST_RELEASE_URL = `${GITHUB_URL}/releases/latest`;

/**
 * Why the app booted into the DB-free recovery screen:
 * - `schema_too_new`: database schema is newer than this build supports.
 * - `pre_migration_backup_failed`: the mandatory pre-migration backup could
 *   not be created, so the upgrade was blocked and the database left untouched.
 */
export type StartupRecoveryKind = 'schema_too_new' | 'pre_migration_backup_failed';

export interface StartupRecoveryInfo {
  kind: StartupRecoveryKind;
  message: string;
}

/**
 * Startup recovery: returns the user-facing error message if the app booted
 * into recovery mode, otherwise `null` (normal boot). Legacy shape kept for
 * compatibility; prefer `getStartupRecoveryInfo` when the kind matters.
 * DB-free — safe to call before the database is initialized.
 */
export const getStartupRecovery = async (): Promise<string | null> => {
  return await invoke<string | null>('get_startup_recovery');
};

/**
 * Structured startup recovery state (kind + message), or `null` on a normal
 * boot. DB-free — safe to call before the database is initialized.
 */
export const getStartupRecoveryInfo = async (): Promise<StartupRecoveryInfo | null> => {
  return await invoke<StartupRecoveryInfo | null>('get_startup_recovery_info');
};

/**
 * Continue the pending schema upgrade without creating a pre-migration backup.
 * Only called after the user explicitly confirms on the recovery screen: the
 * backend writes a one-shot marker and restarts the app. DB-free.
 */
export const continueStartupWithoutPreMigrationBackup = async (): Promise<void> => {
  await invoke('continue_startup_without_pre_migration_backup');
};

/**
 * Exit the application. Used by the recovery screen when the user gives up
 * after a failed auto-update. DB-free.
 */
export const exitApp = async (): Promise<void> => {
  await invoke('exit_app');
};

/**
 * Open GitHub repository page
 */
export const openGitHubPage = async (): Promise<void> => {
  await openUrlExternal(GITHUB_URL);
};

/**
 * Open a URL in the default browser
 */
export const openExternalUrl = async (url: string): Promise<void> => {
  await openUrlExternal(url);
};

/**
 * Refresh the system tray menu
 */
export const refreshTrayMenu = async (): Promise<void> => {
  // `refresh_tray_menu` is desktop-only; Docker/Web hosts have no tray, and
  // callers (Skills actions, provider saves, ...) await this unconditionally.
  if (isWebRuntime() || !getCachedRuntimeCapabilities().supportsTray) {
    return;
  }
  await invoke('refresh_tray_menu');
};

export const hasAllApiHubExtension = async (): Promise<boolean> => {
  return await invoke<boolean>('has_all_api_hub_extension');
};

/**
 * Set window background color (affects macOS titlebar color)
 */
export const setWindowBackgroundColor = async (r: number, g: number, b: number): Promise<void> => {
  await invoke('set_window_background_color', { r, g, b });
};

/**
 * Load preset models from local cache file (app data dir).
 * Returns true if the cache was found and applied, false otherwise.
 */
export const loadCachedPresetModels = async (): Promise<boolean> => {
  try {
    const json = await invoke<Record<string, PresetModel[]> | null>(
      'load_cached_preset_models',
    );
    if (json && typeof json === 'object') {
      updatePresetModels(json);
      console.log('[PresetModels] Loaded from local cache');
      return true;
    }
  } catch (err) {
    console.warn('[PresetModels] Failed to load local cache:', err);
  }
  return false;
};

/**
 * Fetch preset models from the remote repository, save to local
 * cache file, and update the in-memory PRESET_MODELS map.
 * Silently falls back to bundled defaults on network or parse errors.
 */
export const fetchRemotePresetModels = async (): Promise<void> => {
  try {
    const json = await invoke<Record<string, PresetModel[]>>(
      'fetch_remote_preset_models',
      { url: PRESET_MODELS_REMOTE_URL },
    );
    if (json && typeof json === 'object') {
      updatePresetModels(json);
      console.log('[PresetModels] Updated from remote');
    }
  } catch (err) {
    console.warn('[PresetModels] Failed to fetch remote, using bundled defaults:', err);
  }
};

/**
 * Load non-chat preset models from local cache (or bundled defaults).
 * Returns true if the live preset list was applied.
 */
export const loadCachedNonChatPresetModels = async (): Promise<boolean> => {
  try {
    const json = await invoke<unknown>('load_cached_non_chat_preset_models');
    if (updateNonChatPresetModels(json)) {
      notifyPresetModelsUpdated();
      console.log('[NonChatPresetModels] Loaded from local cache');
      return true;
    }
  } catch (err) {
    console.warn('[NonChatPresetModels] Failed to load local cache:', err);
  }
  return false;
};

/**
 * Fetch non-chat preset models from the remote repository, cache them and
 * hot-update the live preset list. Falls back silently on errors.
 */
export const fetchRemoteNonChatPresetModels = async (): Promise<void> => {
  try {
    const json = await invoke<unknown>('fetch_remote_non_chat_preset_models', {
      url: NON_CHAT_PRESET_MODELS_REMOTE_URL,
    });
    if (updateNonChatPresetModels(json)) {
      notifyPresetModelsUpdated();
      console.log('[NonChatPresetModels] Updated from remote');
    }
  } catch (err) {
    console.warn('[NonChatPresetModels] Failed to fetch remote, using bundled defaults:', err);
  }
};

/**
 * Load the models.dev catalog from local cache (or bundled defaults).
 * Returns the applied payload, or `null` when the backend call fails.
 */
export const loadCachedModelsDevCatalog = async (): Promise<ModelsDevCatalogPayload | null> => {
  try {
    const payload = await invoke<ModelsDevCatalogPayload | null>('load_models_dev_catalog_presets');
    if (payload && typeof payload === 'object' && Array.isArray(payload.models)) {
      updateModelsDevCatalog(payload);
      console.log('[ModelsDevCatalog] Loaded from local cache');
      return payload;
    }
  } catch (err) {
    console.warn('[ModelsDevCatalog] Failed to load local cache:', err);
  }
  return null;
};

/** Read the current models.dev catalog status from the backend. */
export const getModelsDevCatalogStatus = async (): Promise<ModelsDevCatalogStatus> => {
  return await invoke<ModelsDevCatalogStatus>('get_models_dev_catalog_status');
};

/**
 * Refresh the models.dev catalog from the remote source (through the backend),
 * apply it to memory, and return the payload. Failures are thrown for the UI.
 */
export const refreshModelsDevCatalog = async (): Promise<ModelsDevCatalogPayload> => {
  const payload = await invoke<ModelsDevCatalogPayload>('refresh_models_dev_catalog');
  if (!payload || typeof payload !== 'object' || !Array.isArray(payload.models)) {
    throw new Error('Invalid models.dev catalog payload');
  }
  updateModelsDevCatalog(payload);
  console.log('[ModelsDevCatalog] Refreshed from remote');
  return payload;
};

/**
 * Refresh both model catalogs: the curated preset list (remote, best-effort,
 * never blocks the primary result) and the models.dev catalog (primary
 * result; its error is propagated to callers).
 */
export const refreshAllModelCatalogs = async (): Promise<ModelsDevCatalogPayload> => {
  void fetchRemotePresetModels().catch((err) => {
    console.warn('[PresetModels] Failed to refresh curated presets in background:', err);
  });
  void fetchRemoteNonChatPresetModels().catch((err) => {
    console.warn('[NonChatPresetModels] Failed to refresh non-chat presets in background:', err);
  });
  return await refreshModelsDevCatalog();
};

export const loadCachedGatewayProviderProfiles = async (): Promise<boolean> => {
  try {
    const json = await invoke<GatewayProviderProfileCatalog | null>(
      'load_cached_gateway_provider_profiles',
    );
    if (json && typeof json === 'object') {
      updateGatewayProviderProfiles(json);
      markGatewayProviderProfilesInitialized();
      console.log('[GatewayProviderProfiles] Loaded from local cache');
      return true;
    }
  } catch (err) {
    console.warn('[GatewayProviderProfiles] Failed to load local cache:', err);
  }
  markGatewayProviderProfilesInitialized();
  return false;
};

export const fetchRemoteGatewayProviderProfiles = async (): Promise<void> => {
  try {
    const json = await invoke<GatewayProviderProfileCatalog>(
      'fetch_remote_gateway_provider_profiles',
      { url: GATEWAY_PROVIDER_PROFILES_REMOTE_URL },
    );
    if (json && typeof json === 'object') {
      updateGatewayProviderProfiles(json);
      markGatewayProviderProfilesInitialized();
      console.log('[GatewayProviderProfiles] Updated from remote');
    }
  } catch (err) {
    console.warn('[GatewayProviderProfiles] Failed to fetch remote:', err);
  }
};
