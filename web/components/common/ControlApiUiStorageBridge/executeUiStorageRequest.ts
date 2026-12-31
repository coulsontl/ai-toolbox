/**
 * Pure execution logic for Control API `ui-storage` requests.
 *
 * This module intentionally has zero React / Tauri / `@/` runtime dependencies
 * so Node-based `pnpm run test:web` can import it directly.
 */

import type {
  ControlApiUiStorageReply,
  ControlApiUiStorageRequest,
} from '../../../services/controlApi';

export const UI_STORAGE_CHANGED_EVENT = 'ai-toolbox:ui-storage-changed';

export interface UiStorageChangedDetail {
  op: 'set' | 'delete' | 'clear';
  keys: string[];
  all?: boolean;
}

export interface StorageLike {
  readonly length: number;
  key(index: number): string | null;
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
  clear(): void;
}

export interface UiStorageExecutionResult {
  reply: ControlApiUiStorageReply;
  changed: UiStorageChangedDetail | null;
}

export function utf8ByteLength(value: string): number {
  if (typeof TextEncoder !== 'undefined') {
    return new TextEncoder().encode(value).length;
  }
  if (typeof Blob !== 'undefined') {
    return new Blob([value]).size;
  }
  return value.length;
}

function compareKeys(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

function collectAllKeys(storage: StorageLike): string[] {
  const keys: string[] = [];
  for (let index = 0; index < storage.length; index += 1) {
    const key = storage.key(index);
    if (key !== null) {
      keys.push(key);
    }
  }
  return keys;
}

function errorReply(error: string): UiStorageExecutionResult {
  return { reply: { ok: false, error }, changed: null };
}

function describeError(error: unknown): string {
  if (error instanceof Error && error.message) {
    return error.message;
  }
  return String(error);
}

export function executeUiStorageRequest(
  request: ControlApiUiStorageRequest,
  storage: StorageLike | null,
): UiStorageExecutionResult {
  if (!storage) {
    return errorReply('localStorage is unavailable');
  }

  try {
    switch (request.op) {
      case 'list': {
        const prefix = request.prefix ?? '';
        const keys = collectAllKeys(storage)
          .filter((key) => (prefix ? key.startsWith(prefix) : true))
          .sort(compareKeys);
        const items = keys.map((key) => {
          const value = storage.getItem(key) ?? '';
          const item: Record<string, unknown> = {
            key,
            sizeBytes: utf8ByteLength(value),
          };
          if (!request.keysOnly) {
            item.value = value;
          }
          return item;
        });
        return {
          reply: { ok: true, data: { count: items.length, items } },
          changed: null,
        };
      }

      case 'get': {
        const key = request.key;
        if (!key) {
          return errorReply('key is required');
        }
        const value = storage.getItem(key);
        return {
          reply: {
            ok: true,
            data: {
              key,
              exists: value !== null,
              value,
              sizeBytes: value !== null ? utf8ByteLength(value) : 0,
            },
          },
          changed: null,
        };
      }

      case 'set': {
        const key = request.key;
        if (!key) {
          return errorReply('key is required');
        }
        if (typeof request.value !== 'string') {
          return errorReply('value is required');
        }
        const value = request.value;
        const previousExists = storage.getItem(key) !== null;
        storage.setItem(key, value);
        return {
          reply: {
            ok: true,
            data: { key, sizeBytes: utf8ByteLength(value), previousExists },
          },
          changed: { op: 'set', keys: [key] },
        };
      }

      case 'delete': {
        const key = request.key;
        if (!key) {
          return errorReply('key is required');
        }
        const existed = storage.getItem(key) !== null;
        if (existed) {
          storage.removeItem(key);
        }
        return {
          reply: { ok: true, data: { key, removed: existed } },
          changed: existed ? { op: 'delete', keys: [key] } : null,
        };
      }

      case 'clear': {
        const allKeys = collectAllKeys(storage).sort(compareKeys);
        const prefix = request.prefix ?? '';
        if (prefix) {
          const matched = allKeys.filter((key) => key.startsWith(prefix));
          for (const key of matched) {
            storage.removeItem(key);
          }
          return {
            reply: { ok: true, data: { removedCount: matched.length, removedKeys: matched } },
            changed: matched.length > 0 ? { op: 'clear', keys: matched, all: false } : null,
          };
        }
        storage.clear();
        return {
          reply: { ok: true, data: { removedCount: allKeys.length, removedKeys: allKeys } },
          changed: allKeys.length > 0 ? { op: 'clear', keys: allKeys, all: true } : null,
        };
      }

      default:
        return errorReply(`unsupported operation: ${String(request.op)}`);
    }
  } catch (error) {
    return errorReply(describeError(error));
  }
}
