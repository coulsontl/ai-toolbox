/**
 * Browser upload/download bridge for the web shims.
 *
 * Native dialogs cannot write to disk from a browser, so `dialog.save()`
 * allocates a server-side staging path. When a subsequent IPC command (or
 * `fs.writeTextFile`) finishes writing to one of those staged paths, the shim
 * turns it into a browser download via `GET /_rpc/download`.
 */

import { buildPanelAuthHeaders } from './session';

const STAGED_PREFIX = '/tmp/ai-toolbox-export-';
const stagedSaveNames = new Map<string, string>();

const basename = (value: string): string => {
  const normalized = value.replace(/\\/g, '/');
  const segment = normalized.split('/').filter(Boolean).pop();
  return segment || 'download';
};

let sequence = 0;

export const allocateStagedSavePath = (suggestedName?: string | null): {
  path: string;
  fileName: string;
} => {
  const fileName = basename(suggestedName || 'download');
  sequence += 1;
  const unique = `${Date.now()}-${sequence}-${Math.random().toString(36).slice(2, 8)}`;
  const path = `${STAGED_PREFIX}${unique}-${fileName}`;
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
    if (stagedSaveNames.has(value)) {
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

export const triggerDownloadForPath = (path: string): void => {
  const fileName = takeStagedSaveName(path);
  if (!fileName) {
    return;
  }
  const url = `/_rpc/download?path=${encodeURIComponent(path)}`;
  triggerBrowserDownloadUrl(url, fileName);
};

export const triggerStagedDownloadsForArgs = (args: unknown): void => {
  const paths = findStagedSavePathsInValue(args);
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
