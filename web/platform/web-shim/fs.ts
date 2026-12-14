/** Web shim for `@tauri-apps/plugin-fs` (text file subset used by the app). */
import {
  takeStagedSaveName,
  triggerTextFileDownload,
  triggerBrowserDownloadUrl,
} from './download';
import { buildPanelAuthHeaders } from './session';

const basename = (value: string): string => {
  const normalized = value.replace(/\\/g, '/').trim();
  return normalized.split('/').filter(Boolean).pop() || 'download.txt';
};

export const readTextFile = async (path: string | URL, _options?: unknown): Promise<string> => {
  const pathText = path instanceof URL ? path.toString() : String(path);
  const url = `/_rpc/download?path=${encodeURIComponent(pathText)}`;
  const response = await fetch(url, {
    credentials: 'include',
    headers: buildPanelAuthHeaders(),
  });
  if (!response.ok) {
    throw new Error(`Failed to read file (HTTP ${response.status})`);
  }
  return response.text();
};

export const writeTextFile = async (
  path: string | URL,
  contents: string,
  _options?: unknown,
): Promise<void> => {
  const pathText = path instanceof URL ? path.toString() : String(path);
  const stagedName = takeStagedSaveName(pathText);
  triggerTextFileDownload(stagedName || basename(pathText), contents);
};

export const exists = async (_path: string | URL, _options?: unknown): Promise<boolean> =>
  false;

export const readFile = async (path: string | URL, _options?: unknown): Promise<Uint8Array> => {
  const pathText = path instanceof URL ? path.toString() : String(path);
  const response = await fetch(`/_rpc/download?path=${encodeURIComponent(pathText)}`, {
    credentials: 'include',
    headers: buildPanelAuthHeaders(),
  });
  if (!response.ok) {
    throw new Error(`Failed to read file (HTTP ${response.status})`);
  }
  return new Uint8Array(await response.arrayBuffer());
};

export const writeFile = async (
  path: string | URL,
  data: Uint8Array,
  _options?: unknown,
): Promise<void> => {
  const pathText = path instanceof URL ? path.toString() : String(path);
  const stagedName = takeStagedSaveName(pathText) || basename(pathText);
  const blob = new Blob([data as BlobPart], { type: 'application/octet-stream' });
  const url = URL.createObjectURL(blob);
  try {
    triggerBrowserDownloadUrl(url, stagedName);
  } finally {
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
};

export const remove = async (_path: string | URL, _options?: unknown): Promise<void> => {};
export const mkdir = async (_path: string | URL, _options?: unknown): Promise<void> => {};
export const create = async (_path: string | URL, _options?: unknown): Promise<never> => {
  throw new Error('Direct file creation is not supported in web mode');
};
export const BaseDirectory = {
  Audio: 1,
  Cache: 2,
  Config: 3,
  Data: 4,
  LocalData: 5,
  Document: 6,
  Download: 7,
  Picture: 8,
  Public: 9,
  Desktop: 10,
  Resource: 11,
  Temp: 12,
  AppConfig: 13,
  AppData: 14,
  AppLocalData: 15,
  AppCache: 16,
  AppLog: 17,
  Home: 18,
} as const;
