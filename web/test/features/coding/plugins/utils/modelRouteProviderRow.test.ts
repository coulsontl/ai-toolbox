/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';
import type {
  ModelRouteTarget,
  PluginModelRouteCard,
  PluginModelRouteRecord,
} from '../../../../../services/pluginsApi.ts';

import { buildModelRouterProviderRow } from '../../../../../features/coding/plugins/utils/modelRouteHelpers.ts';

const EMPTY_CARD: PluginModelRouteCard = {
  contextLimit: null,
  maxOutputTokens: null,
  toolCall: false,
  vision: false,
  reasoning: false,
  reasoningEfforts: [],
  temperature: true,
  inputModalities: ['text'],
  outputModalities: ['text'],
};

function makeTarget(overrides: Partial<ModelRouteTarget> = {}): ModelRouteTarget {
  return {
    id: 'target-1',
    pluginSpec: 'builtin:custom-channel',
    providerId: 'custom-channel',
    targetModel: 'upstream-model',
    priority: 0,
    weight: 100,
    enabled: true,
    ...overrides,
  };
}

function makeRoute(
  overrides: Partial<PluginModelRouteRecord> & { id: string },
): PluginModelRouteRecord {
  return {
    modelId: 'model-default',
    developer: 'other',
    displayName: '',
    modelType: 'chat',
    remark: '',
    modelCard: EMPTY_CARD,
    enabled: true,
    loadBalancerStrategy: 'default',
    stickyMode: 'default',
    targets: [makeTarget()],
    createdAt: '',
    updatedAt: '',
    ...overrides,
  };
}

test('buildModelRouterProviderRow returns null without routes', () => {
  assert.equal(buildModelRouterProviderRow('模型路由', []), null);
});

test('buildModelRouterProviderRow returns null when every route is disabled', () => {
  const routes = [
    makeRoute({ id: 'route-a', modelId: 'model-a', enabled: false }),
    makeRoute({ id: 'route-b', modelId: 'model-b', enabled: false }),
  ];
  assert.equal(buildModelRouterProviderRow('模型路由', routes), null);
});

test('buildModelRouterProviderRow returns null when every target is disabled', () => {
  const routes = [
    makeRoute({
      id: 'route-a',
      targets: [makeTarget({ enabled: false })],
    }),
    makeRoute({
      id: 'route-b',
      targets: [
        makeTarget({ id: 'target-2', enabled: false }),
        makeTarget({ id: 'target-3', enabled: false }),
      ],
    }),
  ];
  assert.equal(buildModelRouterProviderRow('模型路由', routes), null);
});

test('buildModelRouterProviderRow keeps enabled routes in order and maps models', () => {
  const routes = [
    makeRoute({
      id: 'route-a',
      modelId: 'claude-sonnet-4-6',
      displayName: '  Claude Sonnet  ',
      modelCard: { ...EMPTY_CARD, contextLimit: 200000, maxOutputTokens: 8192 },
    }),
    // Disabled route: never reaches the router, so it is not importable.
    makeRoute({ id: 'route-b', modelId: 'hidden-model', enabled: false }),
    makeRoute({
      id: 'route-c',
      modelId: 'gpt-5.1',
      displayName: '   ',
      modelCard: { ...EMPTY_CARD, reasoning: true, vision: true },
    }),
    makeRoute({
      id: 'route-d',
      modelId: 'gpt-5.1-mini',
      // One enabled target is enough even when a sibling rule is off.
      targets: [makeTarget({ id: 'target-2', enabled: false }), makeTarget({ id: 'target-3' })],
    }),
  ];

  const row = buildModelRouterProviderRow('模型路由', routes);
  assert.ok(row);
  assert.deepEqual(row.models.map((model) => model.id), [
    'claude-sonnet-4-6',
    'gpt-5.1',
    'gpt-5.1-mini',
  ]);
  assert.deepEqual(row.models.map((model) => model.name), [
    'Claude Sonnet',
    'gpt-5.1',
    'gpt-5.1-mini',
  ]);
  assert.deepEqual(row.models.map((model) => model.apiId), [
    'claude-sonnet-4-6',
    'gpt-5.1',
    'gpt-5.1-mini',
  ]);

  const [sonnet, gpt, mini] = row.models;
  assert.equal(sonnet.npm, '@ai-sdk/openai-compatible');
  assert.equal(sonnet.context, 200000);
  assert.equal(sonnet.output, 8192);
  assert.deepEqual(sonnet.inputs, ['text']);
  assert.deepEqual(sonnet.outputs, ['text']);
  assert.equal(sonnet.temperature, true);

  assert.equal(gpt.reasoning, true);
  assert.equal(gpt.image, true);
  assert.equal(gpt.context, 0);
  assert.equal(gpt.output, 0);

  assert.equal(mini.reasoning, false);
});

test('buildModelRouterProviderRow exposes the virtual router identity', () => {
  const row = buildModelRouterProviderRow('模型路由', [
    makeRoute({ id: 'route-a', modelId: 'model-a' }),
  ]);
  assert.ok(row);
  assert.equal(row.id, 'model-router');
  assert.equal(row.spec, 'builtin:model-router');
  assert.equal(row.name, '模型路由');
  assert.equal(row.signedIn, false);
  assert.deepEqual(row.accounts, []);
  assert.equal(row.models.length, 1);
});
