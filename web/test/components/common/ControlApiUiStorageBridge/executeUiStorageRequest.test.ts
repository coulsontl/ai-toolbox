/// <reference types="node" />

import assert from 'node:assert/strict';
import test from 'node:test';

import {
  UI_STORAGE_CHANGED_EVENT,
  executeUiStorageRequest,
  utf8ByteLength,
} from '../../../../components/common/ControlApiUiStorageBridge/executeUiStorageRequest.ts';
import type {
  StorageLike,
} from '../../../../components/common/ControlApiUiStorageBridge/executeUiStorageRequest.ts';
import type {
  ControlApiUiStorageRequest,
} from '../../../../services/controlApi.ts';

function createMemoryStorage(initial: Record<string, string> = {}) {
  const entries = new Map<string, string>(Object.entries(initial));
  const storage: StorageLike = {
    get length() {
      return entries.size;
    },
    key: (index: number) => Array.from(entries.keys())[index] ?? null,
    getItem: (key: string) => entries.get(key) ?? null,
    setItem: (key: string, value: string) => {
      entries.set(key, value);
    },
    removeItem: (key: string) => {
      entries.delete(key);
    },
    clear: () => {
      entries.clear();
    },
  };
  return { entries, storage };
}

function makeRequest(
  overrides: Partial<ControlApiUiStorageRequest> & Pick<ControlApiUiStorageRequest, 'op'>,
): ControlApiUiStorageRequest {
  return { requestId: 'req-1', ...overrides };
}

test('UI_STORAGE_CHANGED_EVENT matches the shared contract', () => {
  assert.equal(UI_STORAGE_CHANGED_EVENT, 'ai-toolbox:ui-storage-changed');
});

test('utf8ByteLength counts UTF-8 bytes for ASCII and multi-byte text', () => {
  assert.equal(utf8ByteLength(''), 0);
  assert.equal(utf8ByteLength('hello'), 5);
  assert.equal(utf8ByteLength('中文'), 6);
  assert.equal(utf8ByteLength('😀'), 4);
  assert.equal(utf8ByteLength('a中😀'), 8);
});

test('executeUiStorageRequest fails when localStorage is unavailable', () => {
  const result = executeUiStorageRequest(makeRequest({ op: 'list' }), null);
  assert.deepEqual(result, {
    reply: { ok: false, error: 'localStorage is unavailable' },
    changed: null,
  });
});

test('list returns all keys in lexicographic order with values and UTF-8 sizes', () => {
  const { storage } = createMemoryStorage({
    zeta: 'z',
    alpha: '中文',
    beta: 'ab',
  });
  const result = executeUiStorageRequest(makeRequest({ op: 'list' }), storage);
  assert.deepEqual(result, {
    reply: {
      ok: true,
      data: {
        count: 3,
        items: [
          { key: 'alpha', sizeBytes: 6, value: '中文' },
          { key: 'beta', sizeBytes: 2, value: 'ab' },
          { key: 'zeta', sizeBytes: 1, value: 'z' },
        ],
      },
    },
    changed: null,
  });
});

test('list sorts keys by UTF-16 code unit order', () => {
  const { storage } = createMemoryStorage({ b: '1', A: '2', a: '3', B: '4' });
  const result = executeUiStorageRequest(
    makeRequest({ op: 'list', keysOnly: true }),
    storage,
  );
  const data = result.reply.data as { count: number; items: Array<{ key: string }> };
  assert.equal(data.count, 4);
  assert.deepEqual(
    data.items.map((item) => item.key),
    ['A', 'B', 'a', 'b'],
  );
});

test('list filters by prefix', () => {
  const { storage } = createMemoryStorage({
    'col:a': '1',
    'col:b': '22',
    other: '333',
  });
  const result = executeUiStorageRequest(
    makeRequest({ op: 'list', prefix: 'col:' }),
    storage,
  );
  assert.deepEqual(result, {
    reply: {
      ok: true,
      data: {
        count: 2,
        items: [
          { key: 'col:a', sizeBytes: 1, value: '1' },
          { key: 'col:b', sizeBytes: 2, value: '22' },
        ],
      },
    },
    changed: null,
  });
});

test('list with keysOnly omits values', () => {
  const { storage } = createMemoryStorage({ b: 'xx', a: 'y' });
  const result = executeUiStorageRequest(
    makeRequest({ op: 'list', keysOnly: true }),
    storage,
  );
  const data = result.reply.data as { count: number; items: Array<Record<string, unknown>> };
  assert.deepEqual(data, {
    count: 2,
    items: [
      { key: 'a', sizeBytes: 1 },
      { key: 'b', sizeBytes: 2 },
    ],
  });
  for (const item of data.items) {
    assert.equal(Object.prototype.hasOwnProperty.call(item, 'value'), false);
  }
});

test('list with a non-matching prefix returns an empty list', () => {
  const { storage } = createMemoryStorage({ a: '1' });
  const result = executeUiStorageRequest(
    makeRequest({ op: 'list', prefix: 'missing:' }),
    storage,
  );
  assert.deepEqual(result, {
    reply: { ok: true, data: { count: 0, items: [] } },
    changed: null,
  });
});

test('get returns an existing key with value and UTF-8 size', () => {
  const { storage } = createMemoryStorage({ k: '中文' });
  const result = executeUiStorageRequest(makeRequest({ op: 'get', key: 'k' }), storage);
  assert.deepEqual(result, {
    reply: {
      ok: true,
      data: { key: 'k', exists: true, value: '中文', sizeBytes: 6 },
    },
    changed: null,
  });
});

test('get reports a missing key as non-existent', () => {
  const { storage } = createMemoryStorage();
  const result = executeUiStorageRequest(
    makeRequest({ op: 'get', key: 'missing' }),
    storage,
  );
  assert.deepEqual(result, {
    reply: {
      ok: true,
      data: { key: 'missing', exists: false, value: null, sizeBytes: 0 },
    },
    changed: null,
  });
});

test('get requires a non-empty key', () => {
  const { storage } = createMemoryStorage();
  assert.deepEqual(executeUiStorageRequest(makeRequest({ op: 'get' }), storage), {
    reply: { ok: false, error: 'key is required' },
    changed: null,
  });
  assert.deepEqual(
    executeUiStorageRequest(makeRequest({ op: 'get', key: '' }), storage),
    {
      reply: { ok: false, error: 'key is required' },
      changed: null,
    },
  );
});

test('set creates a new key and reports previousExists false', () => {
  const { entries, storage } = createMemoryStorage();
  const result = executeUiStorageRequest(
    makeRequest({ op: 'set', key: 'fresh', value: 'hello' }),
    storage,
  );
  assert.deepEqual(result, {
    reply: {
      ok: true,
      data: { key: 'fresh', sizeBytes: 5, previousExists: false },
    },
    changed: { op: 'set', keys: ['fresh'] },
  });
  assert.equal(entries.get('fresh'), 'hello');
});

test('set overwrites an existing key and reports previousExists true', () => {
  const { entries, storage } = createMemoryStorage({ k: 'old' });
  const result = executeUiStorageRequest(
    makeRequest({ op: 'set', key: 'k', value: '新' }),
    storage,
  );
  assert.deepEqual(result, {
    reply: {
      ok: true,
      data: { key: 'k', sizeBytes: 3, previousExists: true },
    },
    changed: { op: 'set', keys: ['k'] },
  });
  assert.equal(entries.get('k'), '新');
});

test('set requires a key and a string value', () => {
  const { storage } = createMemoryStorage();
  assert.deepEqual(
    executeUiStorageRequest(makeRequest({ op: 'set', value: 'v' }), storage),
    {
      reply: { ok: false, error: 'key is required' },
      changed: null,
    },
  );
  assert.deepEqual(
    executeUiStorageRequest(makeRequest({ op: 'set', key: 'k', value: null }), storage),
    {
      reply: { ok: false, error: 'value is required' },
      changed: null,
    },
  );
  assert.deepEqual(
    executeUiStorageRequest(makeRequest({ op: 'set', key: 'k' }), storage),
    {
      reply: { ok: false, error: 'value is required' },
      changed: null,
    },
  );
});

test('delete removes an existing key and reports a changed detail', () => {
  const { entries, storage } = createMemoryStorage({ k: 'v', other: 'o' });
  const result = executeUiStorageRequest(makeRequest({ op: 'delete', key: 'k' }), storage);
  assert.deepEqual(result, {
    reply: { ok: true, data: { key: 'k', removed: true } },
    changed: { op: 'delete', keys: ['k'] },
  });
  assert.equal(entries.has('k'), false);
  assert.equal(entries.get('other'), 'o');
});

test('delete on a missing key is a no-op with no changed detail', () => {
  const { storage } = createMemoryStorage({ other: 'o' });
  const result = executeUiStorageRequest(
    makeRequest({ op: 'delete', key: 'missing' }),
    storage,
  );
  assert.deepEqual(result, {
    reply: { ok: true, data: { key: 'missing', removed: false } },
    changed: null,
  });
});

test('delete requires a key', () => {
  const { storage } = createMemoryStorage();
  assert.deepEqual(executeUiStorageRequest(makeRequest({ op: 'delete' }), storage), {
    reply: { ok: false, error: 'key is required' },
    changed: null,
  });
});

test('clear with a prefix removes only matching keys in sorted order', () => {
  const { entries, storage } = createMemoryStorage({
    't:b': '1',
    't:a': '2',
    x: '3',
  });
  const result = executeUiStorageRequest(
    makeRequest({ op: 'clear', prefix: 't:' }),
    storage,
  );
  assert.deepEqual(result, {
    reply: {
      ok: true,
      data: { removedCount: 2, removedKeys: ['t:a', 't:b'] },
    },
    changed: { op: 'clear', keys: ['t:a', 't:b'], all: false },
  });
  assert.deepEqual(Array.from(entries.keys()), ['x']);
});

test('clear with a prefix that matches nothing reports no change', () => {
  const { entries, storage } = createMemoryStorage({ x: '3' });
  const result = executeUiStorageRequest(
    makeRequest({ op: 'clear', prefix: 't:' }),
    storage,
  );
  assert.deepEqual(result, {
    reply: { ok: true, data: { removedCount: 0, removedKeys: [] } },
    changed: null,
  });
  assert.deepEqual(Array.from(entries.keys()), ['x']);
});

test('clear without a prefix wipes all keys and flags all', () => {
  const { entries, storage } = createMemoryStorage({ b: '1', a: '2' });
  const result = executeUiStorageRequest(makeRequest({ op: 'clear' }), storage);
  assert.deepEqual(result, {
    reply: {
      ok: true,
      data: { removedCount: 2, removedKeys: ['a', 'b'] },
    },
    changed: { op: 'clear', keys: ['a', 'b'], all: true },
  });
  assert.equal(entries.size, 0);
});

test('clear without a prefix on empty storage reports no change', () => {
  const { storage } = createMemoryStorage();
  const result = executeUiStorageRequest(makeRequest({ op: 'clear' }), storage);
  assert.deepEqual(result, {
    reply: { ok: true, data: { removedCount: 0, removedKeys: [] } },
    changed: null,
  });
});

test('storage exceptions are captured in the reply', () => {
  const { storage } = createMemoryStorage();
  const quotaStorage: StorageLike = {
    ...storage,
    setItem: () => {
      throw new Error('QuotaExceededError: quota exceeded');
    },
  };
  assert.deepEqual(
    executeUiStorageRequest(makeRequest({ op: 'set', key: 'k', value: 'v' }), quotaStorage),
    {
      reply: { ok: false, error: 'QuotaExceededError: quota exceeded' },
      changed: null,
    },
  );

  const blockedStorage: StorageLike = {
    ...createMemoryStorage({ seed: '1' }).storage,
    getItem: () => {
      throw new Error('SecurityError: access denied');
    },
  };
  assert.deepEqual(
    executeUiStorageRequest(makeRequest({ op: 'get', key: 'k' }), blockedStorage),
    {
      reply: { ok: false, error: 'SecurityError: access denied' },
      changed: null,
    },
  );
  assert.deepEqual(
    executeUiStorageRequest(makeRequest({ op: 'list' }), blockedStorage),
    {
      reply: { ok: false, error: 'SecurityError: access denied' },
      changed: null,
    },
  );

  const nonErrorStorage: StorageLike = {
    ...storage,
    clear: () => {
      throw 'blocked';
    },
  };
  assert.deepEqual(
    executeUiStorageRequest(makeRequest({ op: 'clear' }), nonErrorStorage),
    {
      reply: { ok: false, error: 'blocked' },
      changed: null,
    },
  );
});
