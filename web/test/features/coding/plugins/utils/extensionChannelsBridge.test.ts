/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { handleExtensionChannelsBridgeRequest } from '../../../../../features/coding/plugins/utils/extensionChannelsBridge.ts';

interface Invocation {
  command: string;
  args: Record<string, unknown> | undefined;
}

const invocations: Invocation[] = [];

const fakeInvoke = async (
  command: string,
  args?: Record<string, unknown>,
): Promise<unknown> => {
  invocations.push({ command, args });
  if (command === 'plugins_page_bridge_channels_list_quotas') {
    return { pluginAccounts: [], customChannels: [] };
  }
  if (command === 'plugins_page_bridge_channels_report_quota') {
    return {
      keyRef: '__account__',
      keyPreview: '',
      source: 'plugin',
      sourcePluginId: String(args?.pluginId ?? ''),
      items: [],
      ok: true,
      stale: false,
      lastAttemptAt: '2026-01-01T00:00:00Z',
    };
  }
  throw new Error(`unexpected command: ${command}`);
};

(globalThis as unknown as { window: unknown }).window = {
  __TAURI_INTERNALS__: { invoke: fakeInvoke },
};

test('extension channels bridge lists quotas for both method prefixes', async () => {
  invocations.length = 0;
  for (const method of ['channels.listQuotas', 'extension.channels.listQuotas']) {
    const response = await handleExtensionChannelsBridgeRequest('demo-plugin', method, {});
    assert.deepEqual(response, {
      ok: true,
      result: { pluginAccounts: [], customChannels: [] },
    });
  }
  assert.deepEqual(invocations, [
    {
      command: 'plugins_page_bridge_channels_list_quotas',
      args: { pluginId: 'demo-plugin' },
    },
    {
      command: 'plugins_page_bridge_channels_list_quotas',
      args: { pluginId: 'demo-plugin' },
    },
  ]);
});

test('extension channels bridge forwards reportQuota payloads', async () => {
  invocations.length = 0;
  const payload = {
    accountScope: true,
    ok: true,
    plan: 'Pro',
    items: [{ kind: 'balance', remaining: 10, unit: 'USD', display: '$10.00' }],
  };
  for (const method of ['channels.reportQuota', 'extension.channels.reportQuota']) {
    const response = await handleExtensionChannelsBridgeRequest('demo-plugin', method, {
      channelId: 'custom-deepseek',
      payload,
    });
    assert.equal(response?.ok, true);
    assert.equal(
      (response as { result?: { sourcePluginId?: string } }).result?.sourcePluginId,
      'demo-plugin',
    );
  }
  assert.equal(invocations.length, 2);
  assert.deepEqual(invocations[0], {
    command: 'plugins_page_bridge_channels_report_quota',
    args: {
      pluginId: 'demo-plugin',
      channelId: 'custom-deepseek',
      payload,
    },
  });
});

test('extension channels bridge validates reportQuota arguments', async () => {
  invocations.length = 0;
  const missingChannel = await handleExtensionChannelsBridgeRequest(
    'demo-plugin',
    'channels.reportQuota',
    { payload: { ok: true } },
  );
  assert.equal(missingChannel?.ok, false);
  const missingPayload = await handleExtensionChannelsBridgeRequest(
    'demo-plugin',
    'channels.reportQuota',
    { channelId: 'custom-deepseek', payload: [] },
  );
  assert.equal(missingPayload?.ok, false);
  assert.equal(invocations.length, 0);
});

test('extension channels bridge rejects unknown channels methods and ignores others', async () => {
  const unknown = await handleExtensionChannelsBridgeRequest(
    'demo-plugin',
    'extension.channels.unknown',
    {},
  );
  assert.deepEqual(unknown, {
    ok: false,
    error: 'unknown bridge method: extension.channels.unknown',
  });

  const unrelated = await handleExtensionChannelsBridgeRequest(
    'demo-plugin',
    'extension.tasks.list',
    {},
  );
  assert.equal(unrelated, null);
});
