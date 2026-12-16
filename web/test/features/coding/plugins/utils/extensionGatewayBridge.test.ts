/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { handleExtensionGatewayBridgeRequest } from '../../../../../features/coding/plugins/utils/extensionGatewayBridge.ts';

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
  if (command === 'plugins_page_bridge_gateway_stats') {
    return { action: args?.action ?? null };
  }
  throw new Error(`unexpected command: ${command}`);
};

(globalThis as unknown as { window: unknown }).window = {
  __TAURI_INTERNALS__: { invoke: fakeInvoke },
};

test('extension gateway bridge forwards all read-only stats actions with params intact', async () => {
  invocations.length = 0;
  const actions = [
    'summary',
    'trends',
    'providerStats',
    'modelStats',
    'projectStats',
    'summaryByCli',
  ];
  for (const action of actions) {
    const params = {
      cliKey: 'claudecode',
      startDate: 1000,
      endDate: 2000,
      extraField: { nested: true },
    };
    const response = await handleExtensionGatewayBridgeRequest(
      'widget-plugin',
      `extension.gateway.${action}`,
      params,
    );
    assert.deepEqual(response, {
      ok: true,
      result: { action },
    });
  }
  assert.equal(invocations.length, actions.length);
  invocations.forEach((invocation, index) => {
    assert.deepEqual(invocation, {
      command: 'plugins_page_bridge_gateway_stats',
      args: {
        pluginId: 'widget-plugin',
        action: actions[index],
        params: {
          cliKey: 'claudecode',
          startDate: 1000,
          endDate: 2000,
          extraField: { nested: true },
        },
      },
    });
  });
});

test('extension gateway bridge sends null params for tools', async () => {
  invocations.length = 0;
  const response = await handleExtensionGatewayBridgeRequest(
    'widget-plugin',
    'extension.gateway.tools',
    { unexpected: 'ignored' },
  );
  assert.deepEqual(response, { ok: true, result: { action: 'tools' } });
  assert.deepEqual(invocations, [
    {
      command: 'plugins_page_bridge_gateway_stats',
      args: {
        pluginId: 'widget-plugin',
        action: 'tools',
        params: null,
      },
    },
  ]);
});

test('extension gateway bridge rejects unknown gateway actions without invoking', async () => {
  invocations.length = 0;
  const response = await handleExtensionGatewayBridgeRequest(
    'widget-plugin',
    'extension.gateway.secrets',
    {},
  );
  assert.deepEqual(response, {
    ok: false,
    error: 'unknown bridge method: extension.gateway.secrets',
  });
  assert.equal(invocations.length, 0);
});

test('extension gateway bridge ignores methods outside the gateway prefix', async () => {
  invocations.length = 0;
  for (const method of [
    'extension.channels.listQuotas',
    'channels.listQuotas',
    'extension.gateway',
    'gateway.summary',
    'extension.tasks.list',
  ]) {
    const response = await handleExtensionGatewayBridgeRequest(
      'widget-plugin',
      method,
      {},
    );
    assert.equal(response, null);
  }
  assert.equal(invocations.length, 0);
});
