import assert from 'node:assert/strict';
import test from 'node:test';

import { invoke, convertFileSrc, resetWebShimCoreForTests } from '../../../platform/web-shim/core.ts';
import { resetPanelSessionForTests } from '../../../platform/web-shim/session.ts';
import {
  allocateStagedSavePath,
  isStagedSavePath,
  resetStagedSavesForTests,
  triggerFileDownload,
} from '../../../platform/web-shim/download.ts';
import {
  resetCachedRuntimeCapabilities,
  SERVER_RUNTIME_CAPABILITIES,
  setCachedRuntimeCapabilities,
} from '../../../platform/runtimeCapabilities.ts';

const originalFetch = globalThis.fetch;
const originalWindow = (globalThis as { window?: unknown }).window;
const originalDocument = (globalThis as { document?: unknown }).document;

interface FetchCall {
  url: string;
  init?: RequestInit;
}

function jsonResponse(status: number, body: unknown): Response {
  return {
    status,
    ok: status >= 200 && status < 300,
    json: async () => body,
  } as unknown as Response;
}

function stubFetch(handler: (url: string, init?: RequestInit) => Response | Promise<Response>): FetchCall[] {
  const calls: FetchCall[] = [];
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push({ url, init });
    return handler(url, init);
  }) as typeof fetch;
  return calls;
}

test.afterEach(() => {
  globalThis.fetch = originalFetch;
  (globalThis as { window?: unknown }).window = originalWindow;
  (globalThis as { document?: unknown }).document = originalDocument;
  resetPanelSessionForTests();
  resetWebShimCoreForTests();
  resetStagedSavesForTests();
  resetCachedRuntimeCapabilities();
});

function installDownloadDocumentSpy(): Array<{ href: string; download: string }> {
  const downloads: Array<{ href: string; download: string }> = [];
  (globalThis as { document?: unknown }).document = {
    body: {
      appendChild: (node: { href: string; download?: string }) => {
        downloads.push({ href: node.href, download: node.download ?? '' });
      },
      removeChild: () => undefined,
    },
    createElement: () => ({
      href: '',
      download: '',
      style: {} as Record<string, string>,
      rel: '',
      click() {},
    }),
  };
  return downloads;
}


test('invoke posts the command and args and unwraps data', async () => {
  const calls = stubFetch(() => jsonResponse(200, { ok: true, data: { value: 7 } }));

  const result = await invoke<{ value: number }>('demo_command', { flag: true });

  assert.deepEqual(result, { value: 7 });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, '/_rpc/invoke/demo_command');
  assert.equal(calls[0].init?.method, 'POST');
  assert.equal(calls[0].init?.credentials, 'include');
  assert.equal(calls[0].init?.body, JSON.stringify({ flag: true }));
});

test('invoke rejects with the envelope error string for business errors', async () => {
  stubFetch(() => jsonResponse(200, { ok: false, error: 'boom', code: 'bad_request' }));

  await assert.rejects(invoke('failing_command'), (error: unknown) => error === 'boom');
});

test('invoke refreshes once and retries with the panel token after a 401', async () => {
  const calls = stubFetch((url) => {
    if (url === '/api/panel/refresh') {
      return jsonResponse(200, { ok: true, token: 'new-token' });
    }
    if (calls.filter((call) => call.url === '/_rpc/invoke/ping').length === 1) {
      return jsonResponse(401, { ok: false, error: 'Unauthorized' });
    }
    return jsonResponse(200, { ok: true, data: 'pong' });
  });

  const result = await invoke<string>('ping');

  assert.equal(result, 'pong');
  const invokeCalls = calls.filter((call) => call.url === '/_rpc/invoke/ping');
  assert.equal(invokeCalls.length, 2);
  const retryHeaders = invokeCalls[1].init?.headers as Record<string, string>;
  assert.equal(retryHeaders['x-panel-token'], 'new-token');
});

test('concurrent 401s share a single refresh request', async () => {
  let refreshCount = 0;
  const calls = stubFetch((url) => {
    if (url === '/api/panel/refresh') {
      refreshCount += 1;
      return jsonResponse(200, { ok: true, token: 'shared-token' });
    }
    const invokeCount = calls.filter((call) => call.url.startsWith('/_rpc/invoke/')).length;
    if (invokeCount <= 2) {
      return jsonResponse(401, { ok: false, error: 'Unauthorized' });
    }
    return jsonResponse(200, { ok: true, data: 'ok' });
  });

  const [first, second] = await Promise.all([
    invoke<string>('cmd_a'),
    invoke<string>('cmd_b'),
  ]);

  assert.equal(first, 'ok');
  assert.equal(second, 'ok');
  assert.equal(refreshCount, 1);
});

test('failed refresh dispatches panel-auth-required and rejects', async () => {
  const events: Array<{ type: string; detail?: unknown }> = [];
  (globalThis as { window?: unknown }).window = {
    dispatchEvent: (event: { type: string; detail?: unknown }) => {
      events.push({ type: event.type, detail: event.detail });
      return true;
    },
  };
  stubFetch((url) => {
    if (url === '/api/panel/refresh') {
      return jsonResponse(401, { ok: false, error: 'Unauthorized' });
    }
    return jsonResponse(401, { ok: false, error: 'Unauthorized' });
  });

  await assert.rejects(invoke('secure_command'), (error: unknown) => error === 'Unauthorized');
  assert.equal(events.length, 1);
  assert.equal(events[0].type, 'panel-auth-required');
});

test('convertFileSrc encodes the path into the asset endpoint', () => {
  assert.equal(
    convertFileSrc('/tmp/ai tool/图片.png'),
    '/_rpc/asset?path=%2Ftmp%2Fai%20tool%2F%E5%9B%BE%E7%89%87.png',
  );
});

test('staged save paths use the configured exportStagingDir and trigger a download', async () => {
  setCachedRuntimeCapabilities({
    ...SERVER_RUNTIME_CAPABILITIES,
    exportStagingDir: '/data/tmp/exports',
  });

  const { path, fileName } = allocateStagedSavePath('backup-2026.zip');

  assert.equal(fileName, 'backup-2026.zip');
  assert.ok(path.startsWith('/data/tmp/exports/ai-toolbox-export-'));
  assert.ok(path.endsWith('-backup-2026.zip'));
  assert.equal(isStagedSavePath(path), true);
  assert.equal(isStagedSavePath('/data/tmp/exports/other.zip'), false);
  assert.equal(isStagedSavePath('/tmp/ai-toolbox-export-1-1-abc-legacy.zip'), true);

  const downloads = installDownloadDocumentSpy();
  const calls = stubFetch(() => jsonResponse(200, { ok: true, data: path }));

  const result = await invoke<string>('gateway_export_requests', { outputPath: path });

  assert.equal(result, path);
  assert.equal(calls.length, 1);
  assert.equal(downloads.length, 1);
  assert.equal(downloads[0].download, 'backup-2026.zip');
  assert.equal(
    downloads[0].href,
    `/_rpc/download?path=${encodeURIComponent(path)}`,
  );
});

test('staged save paths fall back to relative tmp/exports when the capability is absent', () => {
  const { path, fileName } = allocateStagedSavePath('report.csv');

  assert.equal(fileName, 'report.csv');
  assert.ok(path.startsWith('tmp/exports/ai-toolbox-export-'));
  assert.ok(path.endsWith('-report.csv'));
  assert.equal(isStagedSavePath(path), true);
  assert.equal(
    isStagedSavePath('/data/tmp/exports/ai-toolbox-export-1-1-abc-file.zip'),
    true,
  );
});

test('triggerFileDownload downloads an arbitrary data-dir path through the RPC bridge', () => {
  const downloads = installDownloadDocumentSpy();

  triggerFileDownload('/data/backups/ai-toolbox-backup-2026.zip');

  assert.equal(downloads.length, 1);
  assert.equal(
    downloads[0].href,
    `/_rpc/download?path=${encodeURIComponent('/data/backups/ai-toolbox-backup-2026.zip')}`,
  );
  assert.equal(downloads[0].download, 'ai-toolbox-backup-2026.zip');
});
