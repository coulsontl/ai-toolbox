/**
 * Web shim for `@tauri-apps/api/core`.
 *
 * `invoke(command, args)` maps to `POST /_rpc/invoke/:command` and unwraps the
 * `{ ok, data, error, code }` envelope. Tauri rejects with the raw backend
 * error string, so business errors reject with a string too. A 401 triggers a
 * single-flight `POST /api/panel/refresh` and one retry; if that fails the
 * shim emits `panel-auth-required` so the auth gate returns to the login page.
 */
import {
  buildPanelAuthHeaders,
  notifyPanelAuthRequired,
  refreshPanelSession,
} from './session';
import { triggerStagedDownloadsForArgs } from './download';

export type InvokeArgs = Record<string, unknown> | number[] | ArrayBuffer | Uint8Array;
export type InvokeOptions = { headers?: HeadersInit };

interface RpcEnvelope<T = unknown> {
  ok: boolean;
  data?: T;
  error?: string;
  code?: string;
}

export const SERIALIZE_TO_IPC_FN = '__TAURI_TO_IPC_KEY__';

let mockRuntimeCallbackId = 0;
const callbacks = new Map<number, (data: unknown) => void>();
const resources = new Map<number, { rid: number; close: () => Promise<void> }>();

async function postInvoke(
  command: string,
  args: unknown,
  options?: InvokeOptions,
): Promise<Response> {
  const body = args && typeof args === 'object' && !Array.isArray(args) && !(args instanceof ArrayBuffer)
    ? args
    : {};
  const extraHeaders = options?.headers
    ? Object.fromEntries(new Headers(options.headers).entries())
    : {};
  return fetch(`/_rpc/invoke/${encodeURIComponent(command)}`, {
    method: 'POST',
    credentials: 'include',
    headers: buildPanelAuthHeaders({
      'Content-Type': 'application/json',
      ...extraHeaders,
    }),
    body: JSON.stringify(body),
  });
}

export const invoke = async <T>(
  command: string,
  args?: InvokeArgs,
  options?: InvokeOptions,
): Promise<T> => {
  let response = await postInvoke(command, args, options);
  if (response.status === 401) {
    const refreshed = await refreshPanelSession();
    if (!refreshed) {
      notifyPanelAuthRequired('refresh-failed');
      throw 'Unauthorized';
    }
    response = await postInvoke(command, args, options);
    if (response.status === 401) {
      notifyPanelAuthRequired('unauthorized');
      throw 'Unauthorized';
    }
  }

  let payload: RpcEnvelope<T> | null = null;
  try {
    payload = (await response.json()) as RpcEnvelope<T>;
  } catch {
    payload = null;
  }

  if (!response.ok) {
    const message = payload?.error || `Request failed (HTTP ${response.status})`;
    throw message;
  }
  if (!payload || !payload.ok) {
    throw payload?.error || 'Unknown error';
  }
  triggerStagedDownloadsForArgs(args);
  return payload.data as T;
};

export const convertFileSrc = (filePath: string, _protocol?: string): string =>
  `/_rpc/asset?path=${encodeURIComponent(filePath)}`;

export const isTauri = (): boolean => false;

export class Channel<T = unknown> {
  id = ++mockRuntimeCallbackId;
  onmessage?: (message: T) => void;

  constructor(onmessage?: (message: T) => void) {
    this.onmessage = onmessage;
    callbacks.set(this.id, (data) => this.onmessage?.(data as T));
  }

  __TAURI_TO_IPC_KEY__ = this.id;

  toJSON(): string {
    return JSON.stringify(this.id);
  }

  onEvent(handler: (data: unknown) => void): void {
    callbacks.set(this.id, handler);
  }

  close(): void {
    callbacks.delete(this.id);
  }

  [Symbol.asyncDispose](): Promise<void> {
    this.close();
    return Promise.resolve();
  }
}

export const transformCallback = (
  callback?: (data: unknown) => void,
  once = false,
): number => {
  const id = ++mockRuntimeCallbackId;
  if (callback) {
    callbacks.set(id, (data) => {
      if (once) callbacks.delete(id);
      callback(data);
    });
  }
  return id;
};

export class Resource {
  rid: number;
  private readonly closeImpl?: () => Promise<void>;

  constructor(rid: number, closeImpl?: () => Promise<void>) {
    this.rid = rid;
    this.closeImpl = closeImpl;
  }

  async close(): Promise<void> {
    resources.delete(this.rid);
    await this.closeImpl?.();
  }

  [Symbol.asyncDispose](): Promise<void> {
    return this.close();
  }
}

export class PluginListener {
  event: string;
  target: string;
  private unlistenImpl?: () => Promise<void>;

  constructor(event: string, target: string, unlistenImpl?: () => Promise<void>) {
    this.event = event;
    this.target = target;
    this.unlistenImpl = unlistenImpl;
  }

  async unregister(): Promise<void> {
    await this.unlistenImpl?.();
  }
}

export const mockIPC = (
  cb: (cmd: string, args?: Record<string, unknown>) => unknown,
): void => {
  callbacks.set(-1, cb as (data: unknown) => void);
};

export const mockWindows = (..._windowLabels: string[]): void => {};

export const resetWebShimCoreForTests = (): void => {
  callbacks.clear();
  resources.clear();
  mockRuntimeCallbackId = 0;
};
