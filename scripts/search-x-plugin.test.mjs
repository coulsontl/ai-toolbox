import test, { afterEach } from 'node:test';
import assert from 'node:assert/strict';

import {
  KeyPool,
  createSearchHandlers,
  normalizeOptions,
} from '../tauri/resources/builtin_plugins/search-x/index.mjs';

const originalFetch = globalThis.fetch;

afterEach(() => {
  globalThis.fetch = originalFetch;
});

function jsonResponse(body, status = 200) {
  return {
    ok: status >= 200 && status < 300,
    status,
    text: async () => (typeof body === 'string' ? body : JSON.stringify(body)),
  };
}

function installFetch(handler) {
  const calls = [];
  globalThis.fetch = async (url, init) => {
    calls.push({ url: String(url), init });
    return handler(String(url), init, calls.length);
  };
  return calls;
}

function keenableHandlers(overrides = {}) {
  return createSearchHandlers({
    channels: {
      keenable: {
        enabled: true,
        baseUrl: 'https://api.keenable.ai',
        keys: ['key-1'],
        strategy: 'round_robin',
        ...overrides,
      },
    },
  });
}

test('normalizeOptions gives Keenable the documented defaults', () => {
  const { channels } = normalizeOptions({});
  assert.deepEqual(channels.keenable, {
    enabled: false,
    baseUrl: 'https://api.keenable.ai',
    keys: [],
    strategy: 'round_robin',
  });
});

test('normalizeOptions normalizes Keenable baseUrl, keys and strategy', () => {
  const { channels } = normalizeOptions({
    channels: {
      keenable: {
        enabled: true,
        baseUrl: '  https://gateway.example.com///  ',
        keys: ['key-a, key-b', 'key-b\nkey-c', 'key-a'],
        strategy: 'unknown',
      },
    },
  });
  assert.equal(channels.keenable.enabled, true);
  assert.equal(channels.keenable.baseUrl, 'https://gateway.example.com');
  assert.deepEqual(channels.keenable.keys, ['key-a', 'key-b', 'key-c']);
  assert.equal(channels.keenable.strategy, 'round_robin');

  const fromString = normalizeOptions({
    channels: { keenable: { keys: 'k1, k2\nk1，k3', strategy: 'failover' } },
  });
  assert.deepEqual(fromString.channels.keenable.keys, ['k1', 'k2', 'k3']);
  assert.equal(fromString.channels.keenable.strategy, 'failover');
});

test('createSearchHandlers registers Keenable only when enabled with keys', () => {
  assert.equal('keenable' in createSearchHandlers({}), false);
  assert.equal(
    'keenable' in createSearchHandlers({ channels: { keenable: { enabled: true, keys: [] } } }),
    false,
  );
  assert.equal(
    'keenable' in createSearchHandlers({ channels: { keenable: { enabled: false, keys: ['k'] } } }),
    false,
  );
  const handlers = keenableHandlers();
  assert.equal(handlers.keenable.name, 'Keenable');
  assert.equal(typeof handlers.keenable.execute, 'function');
  assert.equal(typeof handlers.keenable.read, 'function');
});

test('keenableSearch sends the documented request and maps result fields', async () => {
  const calls = installFetch(() =>
    jsonResponse({
      results: [
        {
          title: 'First',
          url: 'https://example.com/first',
          snippet: 'first snippet',
          published_at: '2026-12-01',
        },
        { title: '', url: 'https://example.com/second', snippet: '', published_at: '' },
        { title: 'Missing URL', snippet: 'dropped' },
        { title: 'Numeric fields', url: 'https://example.com/third', snippet: 42, published_at: 7 },
      ],
    }),
  );
  const handlers = keenableHandlers();
  const results = await handlers.keenable.execute({ query: 'keenable test', count: 7 }, {});

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, 'https://api.keenable.ai/v1/search');
  assert.equal(calls[0].init.method, 'POST');
  assert.equal(calls[0].init.headers['X-API-Key'], 'key-1');
  assert.equal(calls[0].init.headers['content-type'], 'application/json');
  assert.deepEqual(JSON.parse(calls[0].init.body), {
    query: 'keenable test',
    max_results: 7,
    mode: 'pro',
    snippet_max_length: 3000,
    disable_cards: true,
  });
  assert.deepEqual(results, [
    {
      title: 'First',
      url: 'https://example.com/first',
      text: 'first snippet',
      age: '2026-12-01',
    },
    { title: 'https://example.com/second', url: 'https://example.com/second', text: '', age: '' },
    { title: 'Numeric fields', url: 'https://example.com/third', text: '', age: '' },
  ]);
});

test('keenableSearch clamps max_results to 1..50 with a default of 10', async () => {
  const calls = installFetch(() => jsonResponse({ results: [] }));
  const handlers = keenableHandlers();
  await handlers.keenable.execute({ query: 'q', count: 500 }, {});
  await handlers.keenable.execute({ query: 'q', count: 0 }, {});
  await handlers.keenable.execute({ query: 'q', count: -3 }, {});
  await handlers.keenable.execute({ query: 'q', count: 1 }, {});
  await handlers.keenable.execute({ query: 'q' }, {});
  assert.deepEqual(
    calls.map(call => JSON.parse(call.init.body).max_results),
    [50, 10, 10, 1, 10],
  );
});

test('keenableRead posts urls and maps a successful page', async () => {
  const calls = installFetch(() =>
    jsonResponse({
      results: [
        {
          url: 'https://final.example.com/page',
          title: 'Page title',
          status: 'ok',
          content: '# Body text',
        },
      ],
    }),
  );
  const handlers = keenableHandlers();
  const page = await handlers.keenable.read({ url: 'https://example.com/page' }, {});

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, 'https://api.keenable.ai/v1/fetch');
  assert.equal(calls[0].init.method, 'POST');
  assert.equal(calls[0].init.headers['X-API-Key'], 'key-1');
  assert.deepEqual(JSON.parse(calls[0].init.body), { urls: ['https://example.com/page'] });
  assert.deepEqual(page, {
    url: 'https://final.example.com/page',
    title: 'Page title',
    text: '# Body text',
  });
});

test('keenableRead accepts a row without status or url', async () => {
  installFetch(() => jsonResponse({ results: [{ title: '', content: 'bare content' }] }));
  const handlers = keenableHandlers();
  const page = await handlers.keenable.read({ url: 'https://example.com/raw' }, {});
  assert.deepEqual(page, { url: 'https://example.com/raw', title: '', text: 'bare content' });
});

test('keenableRead throws a non-status channel error for page-level failures', async () => {
  const handlers = keenableHandlers();

  installFetch(() =>
    jsonResponse({
      results: [
        {
          url: 'https://example.com/missing',
          status: 'no_content',
          error: { status: 404 },
        },
      ],
    }),
  );
  await assert.rejects(
    handlers.keenable.read({ url: 'https://example.com/missing' }, {}),
    error => {
      assert.equal(error.channel, 'keenable');
      assert.equal(error.code, 'no_content');
      assert.equal(error.message, 'Keenable fetch failed (no_content)');
      assert.equal('status' in error, false);
      return true;
    },
  );

  installFetch(() =>
    jsonResponse({
      results: [
        {
          url: 'https://example.com/blocked',
          status: 'failed',
          error: { status: 404, code: 'http_404', message: 'page returned 404' },
        },
      ],
    }),
  );
  await assert.rejects(
    handlers.keenable.read({ url: 'https://example.com/blocked' }, {}),
    error => {
      assert.equal(error.code, 'http_404');
      assert.equal(error.message, 'page returned 404');
      assert.equal('status' in error, false);
      return true;
    },
  );

  installFetch(() =>
    jsonResponse({
      results: [
        { url: 'https://example.com/blocked', status: 'blocked', error: { error: 'target_blocked' } },
      ],
    }),
  );
  await assert.rejects(
    handlers.keenable.read({ url: 'https://example.com/blocked' }, {}),
    error => {
      assert.equal(error.code, 'blocked');
      assert.equal(error.message, 'target_blocked');
      assert.equal('status' in error, false);
      return true;
    },
  );

  installFetch(() => jsonResponse({ results: [{ url: 'https://example.com/empty', content: '   ' }] }));
  await assert.rejects(
    handlers.keenable.read({ url: 'https://example.com/empty' }, {}),
    error => {
      assert.equal(error.code, 'fetch_failed');
      assert.equal(error.message, 'Keenable fetch failed (fetch_failed)');
      assert.equal('status' in error, false);
      return true;
    },
  );

  installFetch(() => jsonResponse({ results: [] }));
  await assert.rejects(
    handlers.keenable.read({ url: 'https://example.com/none' }, {}),
    error => {
      assert.equal(error.code, 'fetch_failed');
      assert.equal(error.message, 'Keenable fetch failed (fetch_failed)');
      return true;
    },
  );
});

test('keenableRead keeps the key enabled on HTTP 403', async () => {
  const calls = installFetch(() => jsonResponse({ error: 'target_blocked' }, 403));
  const handlers = keenableHandlers();

  await assert.rejects(
    handlers.keenable.read({ url: 'https://example.com/blocked' }, {}),
    error => {
      assert.equal(error.channel, 'keenable');
      assert.equal(error.code, 'unauthorized');
      assert.equal(error.status, 403);
      return true;
    },
  );
  await assert.rejects(
    handlers.keenable.read({ url: 'https://example.com/blocked' }, {}),
    error => {
      assert.equal(error.code, 'unauthorized');
      return true;
    },
  );

  assert.equal(calls.length, 2);
  assert.equal(calls[0].init.headers['X-API-Key'], 'key-1');
  assert.equal(calls[1].init.headers['X-API-Key'], 'key-1');

  const multiCalls = installFetch(() => jsonResponse({ error: 'target_blocked' }, 403));
  const multiHandlers = keenableHandlers({ keys: ['key-1', 'key-2'] });
  await assert.rejects(multiHandlers.keenable.read({ url: 'https://example.com/blocked' }, {}));
  assert.equal(multiCalls.length, 1);
});

test('KeyPool cools a key down for one hour on HTTP 402', () => {
  let now = 1_000_000;
  const pool = KeyPool(['key-1'], 'round_robin', () => now);

  pool.reportFailure('key-1', 402);
  now += 3_599_999;
  assert.equal(pool.next(), null);

  now += 1;
  assert.equal(pool.next(), 'key-1');

  let quotaNow = 0;
  const quotaPool = KeyPool(['key-2'], 'round_robin', () => quotaNow);
  quotaPool.reportFailure('key-2', 432);
  quotaNow += 3_599_999;
  assert.equal(quotaPool.next(), null);
  quotaNow += 1;
  assert.equal(quotaPool.next(), 'key-2');
});

test('withKeyPool switches to the next key after HTTP 402 and succeeds', async () => {
  const calls = installFetch((_url, init) => {
    if (init.headers['X-API-Key'] === 'key-1') {
      return jsonResponse({ error: 'insufficient balance' }, 402);
    }
    return jsonResponse({
      results: [
        {
          title: 'OK',
          url: 'https://example.com/ok',
          snippet: 'from second key',
          published_at: '',
        },
      ],
    });
  });
  const handlers = keenableHandlers({ keys: ['key-1', 'key-2'] });

  const results = await handlers.keenable.execute({ query: 'retry', count: 5 }, {});
  assert.deepEqual(results, [
    { title: 'OK', url: 'https://example.com/ok', text: 'from second key', age: '' },
  ]);
  assert.equal(calls.length, 2);
  assert.equal(calls[0].init.headers['X-API-Key'], 'key-1');
  assert.equal(calls[1].init.headers['X-API-Key'], 'key-2');

  // key-1 is cooling down, so the next request stays on key-2.
  await handlers.keenable.execute({ query: 'after cooldown', count: 5 }, {});
  assert.equal(calls.length, 3);
  assert.equal(calls[2].init.headers['X-API-Key'], 'key-2');
});

test('withKeyPool classifies HTTP 402 as rate_limited and keeps the key cooling', async () => {
  installFetch(() => jsonResponse({ error: 'payment required' }, 402));
  const handlers = keenableHandlers();

  await assert.rejects(handlers.keenable.execute({ query: 'q' }, {}), error => {
    assert.equal(error.channel, 'keenable');
    assert.equal(error.code, 'rate_limited');
    assert.equal(error.status, 402);
    return true;
  });
  await assert.rejects(handlers.keenable.execute({ query: 'again' }, {}), error => {
    assert.equal(error.channel, 'keenable');
    assert.equal(error.code, 'no_key');
    return true;
  });
});
