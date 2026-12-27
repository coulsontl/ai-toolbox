/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  getPluginPagePolicy,
  savePluginPagePolicy,
  sendPluginPageNotification,
} from '../../services/pluginsApi.ts';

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
  if (command === 'plugins_page_bridge_notify_send') {
    return { sent: true, channels: ['desktop'], errors: [], reason: null };
  }
  return {
    pluginId: String(args?.pluginId ?? ''),
    pageCsp: {
      scriptSrc: ['https://cdn.example.com'],
      connectSrc: [],
      imgSrc: [],
      frameSrc: [],
    },
    hasDeclaredPageCsp: true,
    allowExternalCsp: true,
    allowSameOrigin: false,
    effectiveAllowSameOrigin: false,
    isolatedOrigin: true,
    isolatedOriginReason: null,
  };
};

(globalThis as unknown as { window: unknown }).window = {
  __TAURI_INTERNALS__: { invoke: fakeInvoke },
};

test('page policy RPC wrappers invoke the agreed command names and payloads', async () => {
  invocations.length = 0;
  const view = await getPluginPagePolicy('demo-plugin');
  assert.equal(view.pluginId, 'demo-plugin');
  assert.equal(view.hasDeclaredPageCsp, true);

  const saved = await savePluginPagePolicy('demo-plugin', {
    allowExternalCsp: false,
    allowSameOrigin: true,
  });
  assert.equal(saved.pluginId, 'demo-plugin');

  const notify = await sendPluginPageNotification('demo-plugin', '标题', '正文', { k: 1 });
  assert.equal(notify.sent, true);

  assert.deepEqual(invocations, [
    {
      command: 'plugins_get_page_policy',
      args: { pluginId: 'demo-plugin' },
    },
    {
      command: 'plugins_save_page_policy',
      args: {
        pluginId: 'demo-plugin',
        patch: { allowExternalCsp: false, allowSameOrigin: true },
      },
    },
    {
      command: 'plugins_page_bridge_notify_send',
      args: {
        pluginId: 'demo-plugin',
        title: '标题',
        body: '正文',
        data: { k: 1 },
      },
    },
  ]);
});
