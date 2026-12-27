/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { handleExtensionNotifyBridgeRequest } from '../../../../../features/coding/plugins/utils/extensionNotifyBridge.ts';

interface Invocation {
  command: string;
  args: Record<string, unknown> | undefined;
}

const invocations: Invocation[] = [];
let nextResult: unknown = {
  sent: true,
  channels: ['desktop'],
  errors: [],
  reason: null,
};
let nextFailure: Error | null = null;

const fakeInvoke = async (
  command: string,
  args?: Record<string, unknown>,
): Promise<unknown> => {
  invocations.push({ command, args });
  if (nextFailure) {
    throw nextFailure;
  }
  return nextResult;
};

(globalThis as unknown as { window: unknown }).window = {
  __TAURI_INTERNALS__: { invoke: fakeInvoke },
};

test('extension notify bridge forwards title, body and data to the notify command', async () => {
  invocations.length = 0;
  nextFailure = null;
  const data = { source: 'checkin', count: 2 };
  const response = await handleExtensionNotifyBridgeRequest(
    'demo-plugin',
    'extension.notify.send',
    {
      title: '签到成功',
      body: '今日签到已完成',
      data,
    },
  );
  assert.deepEqual(response, {
    ok: true,
    result: {
      sent: true,
      channels: ['desktop'],
      errors: [],
      reason: null,
    },
  });
  assert.deepEqual(invocations, [
    {
      command: 'plugins_page_bridge_notify_send',
      args: {
        pluginId: 'demo-plugin',
        title: '签到成功',
        body: '今日签到已完成',
        data,
      },
    },
  ]);
});

test('extension notify bridge ignores non-string text and non-record data', async () => {
  invocations.length = 0;
  nextFailure = null;
  const response = await handleExtensionNotifyBridgeRequest(
    'demo-plugin',
    'extension.notify.send',
    {
      title: 42,
      body: null,
      data: ['not', 'a', 'record'],
    },
  );
  assert.equal(response?.ok, true);
  assert.deepEqual(invocations, [
    {
      command: 'plugins_page_bridge_notify_send',
      args: {
        pluginId: 'demo-plugin',
        title: undefined,
        body: undefined,
        data: undefined,
      },
    },
  ]);
});

test('extension notify bridge ignores other methods without invoking', async () => {
  invocations.length = 0;
  for (const method of [
    'notify.send',
    'extension.notify',
    'extension.notify.sendAll',
    'extension.gateway.summary',
  ]) {
    const response = await handleExtensionNotifyBridgeRequest('demo-plugin', method, {});
    assert.equal(response, null);
  }
  assert.equal(invocations.length, 0);
});

test('extension notify bridge surfaces backend rejections for the frame to report', async () => {
  invocations.length = 0;
  nextFailure = new Error('notification permission not declared');
  await assert.rejects(
    () => handleExtensionNotifyBridgeRequest('demo-plugin', 'extension.notify.send', {}),
    /notification permission not declared/,
  );
  nextFailure = null;
});
