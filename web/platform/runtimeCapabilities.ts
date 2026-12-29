/**
 * Runtime capabilities shared by the desktop (Tauri) app and the Docker
 * server build. This module is imported by the web shims, so it must stay
 * dependency-free and safe to load in Node tests.
 */

export interface RuntimeCapabilities {
  runtimeMode: 'desktop' | 'server';
  isDocker: boolean;
  supportsTray: boolean;
  supportsAutoLaunch: boolean;
  supportsKeepAwake: boolean;
  supportsMiniBrowser: boolean;
  supportsWsl: boolean;
  supportsLocalFolderReveal: boolean;
  supportsNativeDialog: boolean;
  supportsDesktopUpdater: boolean;
  supportsLocalCliTakeover: boolean;
  /** Whether the desktop shell supports applying an interface zoom percentage. */
  supportsWindowZoom: boolean;
  defaultHideLocalCliTabs: boolean;
  publicUrl?: string | null;
  /** Server-side directory (inside the data dir) for `dialog.save` staging files. */
  exportStagingDir?: string | null;
  appVersion: string;
  os: string;
  arch: string;
}

export const DESKTOP_RUNTIME_CAPABILITIES: RuntimeCapabilities = {
  runtimeMode: 'desktop',
  isDocker: false,
  supportsTray: true,
  supportsAutoLaunch: true,
  supportsKeepAwake: true,
  supportsMiniBrowser: true,
  supportsWsl: true,
  supportsLocalFolderReveal: true,
  supportsNativeDialog: true,
  supportsDesktopUpdater: true,
  supportsLocalCliTakeover: true,
  supportsWindowZoom: true,
  defaultHideLocalCliTabs: false,
  publicUrl: null,
  exportStagingDir: null,
  appVersion: '',
  os: 'unknown',
  arch: 'unknown',
};

export const SERVER_RUNTIME_CAPABILITIES: RuntimeCapabilities = {
  runtimeMode: 'server',
  isDocker: true,
  supportsTray: false,
  supportsAutoLaunch: false,
  supportsKeepAwake: false,
  supportsMiniBrowser: false,
  supportsWsl: false,
  supportsLocalFolderReveal: false,
  supportsNativeDialog: false,
  supportsDesktopUpdater: false,
  supportsLocalCliTakeover: false,
  supportsWindowZoom: false,
  defaultHideLocalCliTabs: true,
  publicUrl: null,
  exportStagingDir: null,
  appVersion: '',
  os: 'linux',
  arch: 'unknown',
};

declare global {
  // Replaced by Vite `define` in both builds. Guard reads with `typeof`.
  // eslint-disable-next-line no-var
  var __AI_TOOLBOX_WEB_RUNTIME__: boolean | undefined;
}

/** True for the browser/server build (or any browser without Tauri IPC). */
export const isWebRuntime = (): boolean => {
  if (
    typeof __AI_TOOLBOX_WEB_RUNTIME__ !== 'undefined'
    && __AI_TOOLBOX_WEB_RUNTIME__
  ) {
    return true;
  }
  if (typeof window === 'undefined') {
    return false;
  }
  return !('__TAURI_INTERNALS__' in window);
};

let currentCapabilities: RuntimeCapabilities = {
  ...DESKTOP_RUNTIME_CAPABILITIES,
};

export const getCachedRuntimeCapabilities = (): RuntimeCapabilities => currentCapabilities;

export const setCachedRuntimeCapabilities = (
  capabilities: RuntimeCapabilities | null,
): void => {
  currentCapabilities = capabilities
    ? { ...capabilities }
    : { ...DESKTOP_RUNTIME_CAPABILITIES };
};

export const resetCachedRuntimeCapabilities = (): void => {
  currentCapabilities = { ...DESKTOP_RUNTIME_CAPABILITIES };
};

/** Normalize backend OS family names to Tauri plugin-os strings. */
export const normalizeRuntimeOs = (os: string | undefined | null): string => {
  const value = (os ?? '').toLowerCase();
  if (value.includes('win')) return 'windows';
  if (value.includes('mac') || value.includes('darwin')) return 'macos';
  if (value.includes('linux')) return 'linux';
  return value || 'unknown';
};

export const normalizeRuntimeArch = (arch: string | undefined | null): string => {
  const value = (arch ?? '').toLowerCase();
  if (value === 'amd64' || value === 'x64' || value === 'x86_64') return 'x86_64';
  if (value === 'arm64' || value === 'aarch64') return 'aarch64';
  if (value === 'x86' || value === 'i386' || value === 'i686') return 'x86';
  if (value === 'arm' || value === 'armv7') return 'arm';
  return value || 'unknown';
};
