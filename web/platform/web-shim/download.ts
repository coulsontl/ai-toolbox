/**
 * Browser upload/download bridge for the web shims.
 *
 * Native dialogs cannot write to disk from a browser, so `dialog.save()`
 * allocates a server-side staging path. When a subsequent IPC command (or
 * `fs.writeTextFile`) finishes writing to one of those staged paths, the shim
 * turns it into a browser download via `GET /_rpc/download`.
 *
 * Staged files must live inside the server data directory, otherwise
 * `/_rpc/download` rejects them with 403. The backend advertises that staging
 * directory as `capabilities.exportStagingDir` (for example
 * `<data_dir>/tmp/exports`); when it is absent we fall back to a relative
 * `tmp/exports` path, which the download endpoint resolves against the data
 * directory.
 */

import { getCachedRuntimeCapabilities } from '../runtimeCapabilities';
import { buildPanelAuthHeaders } from './session';

const LEGACY_STAGED_PREFIX = '/tmp/ai-toolbox-export-';
const EXPORT_FILE_PREFIX = 'ai-toolbox-export-';
const DEFAULT_EXPORT_STAGING_DIR = 'tmp/exports';
const stagedSaveNames = new Map<string, string>();

const basename = (value: string): string => {
  const normalized = value.replace(/\\/g, '/');
  const segment = normalized.split('/').filter(Boolean).pop();
  return segment || 'download';
};

const sanitizeFileName = (value: string): string => {
  const cleaned = value
    .replace(/[\\/:*?"<>|\u0000-\u001f]/g, '_')
    .trim();
  return cleaned || 'download';
};

const normalizeExportStagingDir = (): string => {
  const configured = (getCachedRuntimeCapabilities().exportStagingDir ?? '').trim();
  if (!configured) {
    return DEFAULT_EXPORT_STAGING_DIR;
  }
  const normalized = configured.replace(/\\/g, '/');
  const stripped = normalized.replace(/\/+$/, '');
  if (stripped) {
    return stripped;
  }
  return normalized.startsWith('/') ? '/' : DEFAULT_EXPORT_STAGING_DIR;
};

const joinStagingPath = (directory: string, fileName: string): string => {
  if (directory === '/') {
    return `/${fileName}`;
  }
  return directory.endsWith('/') ? `${directory}${fileName}` : `${directory}/${fileName}`;
};

const stripTrailingSlashes = (value: string): string => value.replace(/\/+$/, '') || '/';

/**
 * Whether a value points at a staged save path allocated by `dialog.save()`.
 *
 * Recognizes both the data-directory layout
 * (`<exportStagingDir>/ai-toolbox-export-...`, or relative `tmp/exports/...`)
 * and the legacy `/tmp/ai-toolbox-export-...` prefix, plus any path handed out
 * in this session.
 */
export const isStagedSavePath = (value: string): boolean => {
  if (typeof value !== 'string' || value.length === 0) {
    return false;
  }
  if (stagedSaveNames.has(value)) {
    return true;
  }
  const normalized = value.replace(/\\/g, '/');
  const slashIndex = normalized.lastIndexOf('/');
  if (slashIndex < 0) {
    return false;
  }
  const fileName = normalized.slice(slashIndex + 1);
  if (!fileName.startsWith(EXPORT_FILE_PREFIX)) {
    return false;
  }
  if (normalized.startsWith(LEGACY_STAGED_PREFIX)) {
    return true;
  }
  const parentDir = stripTrailingSlashes(normalized.slice(0, slashIndex));
  const configuredDir = stripTrailingSlashes(normalizeExportStagingDir());
  if (parentDir === configuredDir) {
    return true;
  }
  return parentDir === DEFAULT_EXPORT_STAGING_DIR
    || parentDir.endsWith(`/${DEFAULT_EXPORT_STAGING_DIR}`);
};

let sequence = 0;

export const allocateStagedSavePath = (suggestedName?: string | null): {
  path: string;
  fileName: string;
} => {
  const fileName = basename(suggestedName || 'download');
  const safeName = sanitizeFileName(fileName);
  sequence += 1;
  const unique = `${Date.now()}-${sequence}-${Math.random().toString(36).slice(2, 8)}`;
  const directory = normalizeExportStagingDir();
  const path = joinStagingPath(directory, `${EXPORT_FILE_PREFIX}${unique}-${safeName}`);
  stagedSaveNames.set(path, fileName);
  return { path, fileName };
};

export const takeStagedSaveName = (path: string): string | null => {
  const name = stagedSaveNames.get(path);
  if (!name) {
    return null;
  }
  stagedSaveNames.delete(path);
  return name;
};

export const findStagedSavePathsInValue = (
  value: unknown,
  results: string[] = [],
  depth = 0,
): string[] => {
  if (depth > 6 || value == null) {
    return results;
  }
  if (typeof value === 'string') {
    if (isStagedSavePath(value)) {
      results.push(value);
    }
    return results;
  }
  if (Array.isArray(value)) {
    for (const item of value) {
      findStagedSavePathsInValue(item, results, depth + 1);
    }
    return results;
  }
  if (typeof value === 'object') {
    for (const item of Object.values(value as Record<string, unknown>)) {
      findStagedSavePathsInValue(item, results, depth + 1);
    }
  }
  return results;
};

export const triggerBrowserDownloadUrl = (url: string, fileName?: string): void => {
  if (typeof document === 'undefined' || !document.body) {
    return;
  }
  const anchor = document.createElement('a');
  anchor.href = url;
  if (fileName) {
    anchor.download = fileName;
  }
  anchor.style.display = 'none';
  anchor.rel = 'noopener';
  document.body.appendChild(anchor);
  anchor.click();
  document.body.removeChild(anchor);
};

/** Trigger a browser download for any server-side file inside the data dir. */
export const triggerFileDownload = (path: string | null | undefined): void => {
  const trimmed = (path ?? '').trim();
  if (!trimmed) {
    return;
  }
  const stagedName = takeStagedSaveName(trimmed);
  const fileName = stagedName || basename(trimmed);
  const url = `/_rpc/download?path=${encodeURIComponent(trimmed)}`;
  triggerBrowserDownloadUrl(url, fileName);
};

export const triggerDownloadForPath = (path: string): void => {
  if (!isStagedSavePath(path)) {
    return;
  }
  triggerFileDownload(path);
};

export const triggerStagedDownloadsForArgs = (args: unknown): void => {
  const paths = Array.from(new Set(findStagedSavePathsInValue(args)));
  for (const path of paths) {
    triggerDownloadForPath(path);
  }
};

export const triggerTextFileDownload = (fileName: string, content: string): void => {
  if (typeof document === 'undefined' || typeof Blob === 'undefined' || typeof URL === 'undefined') {
    return;
  }
  const blob = new Blob([content], { type: 'application/octet-stream' });
  const url = URL.createObjectURL(blob);
  try {
    triggerBrowserDownloadUrl(url, basename(fileName));
  } finally {
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
};

export const uploadFileToServer = async (
  file: File,
): Promise<{ path: string; name: string; size: number }> => {
  const formData = new FormData();
  formData.append('file', file, file.name);
  const response = await fetch('/_rpc/upload', {
    method: 'POST',
    credentials: 'include',
    headers: buildPanelAuthHeaders(),
    body: formData,
  });
  if (!response.ok) {
    throw new Error(`Upload failed (HTTP ${response.status})`);
  }
  const payload = (await response.json()) as {
    ok?: boolean;
    path?: string;
    name?: string;
    size?: number;
    error?: string;
  };
  if (!payload?.ok || !payload.path) {
    throw new Error(payload?.error || 'Upload failed');
  }
  return {
    path: payload.path,
    name: payload.name ?? file.name,
    size: payload.size ?? file.size,
  };
};

export const resetStagedSavesForTests = (): void => {
  stagedSaveNames.clear();
  sequence = 0;
};
