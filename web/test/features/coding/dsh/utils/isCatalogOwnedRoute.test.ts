import assert from 'node:assert/strict';
import test from 'node:test';

import {
  getDshEffectiveApi,
  getDshEffectiveBaseUrl,
  isBuiltinProviderKey,
  isCatalogOwnedRoute,
  isCatalogOwnedSaveTarget,
} from '../../../../../features/coding/dsh/utils/providerConfig.ts';
import type { DshBuiltinProvider, DshRuntimeProviderView } from '../../../../../types/dsh.ts';

/**
 * Whether a route takes its name and protocol from the adapter catalog decides
 * two separate things: which fields the provider modal shows, and which fields
 * the save path writes. Both ask this function.
 *
 * The copy case is the regression this file exists for: copying a built-in
 * route used to keep the source's `isBuiltin`, so the modal hid 显示名称 /
 * API 类型 and the save deleted both — the copied route ended up with neither.
 */

const builtinRoute = {
  providerKey: 'deepseek-official',
  displayName: 'DeepSeek Official',
  credentialExists: false,
  modelIds: [],
  modelSource: 'builtin',
  isBuiltin: true,
  isDefault: false,
  warnings: [],
} as unknown as DshRuntimeProviderView;

const builtinBySourceOnly = {
  ...builtinRoute,
  providerKey: 'adapter-default',
  modelSource: 'builtin',
  isBuiltin: false,
} as unknown as DshRuntimeProviderView;

const customRoute = {
  providerKey: 'deepseek-custom',
  displayName: 'DeepSeek Custom',
  credentialExists: false,
  modelIds: ['deepseek-v4'],
  modelSource: 'explicit',
  isBuiltin: false,
  isDefault: false,
  warnings: [],
} as unknown as DshRuntimeProviderView;

test('a catalog-backed route is catalog-owned', () => {
  assert.equal(isCatalogOwnedRoute(builtinRoute, false), true);
});

test('a route named after the adapter default counts as catalog-backed', () => {
  assert.equal(isCatalogOwnedRoute(builtinBySourceOnly, false), true);
});

test('a custom route owns its name and protocol', () => {
  assert.equal(isCatalogOwnedRoute(customRoute, false), false);
});

test('copying a catalog-backed route produces a route that owns both fields', () => {
  assert.equal(isCatalogOwnedRoute(builtinRoute, true), false);
});

test('a brand-new route has nothing to inherit', () => {
  assert.equal(isCatalogOwnedRoute(undefined, false), false);
});

const builtinProviders = [
  {
    key: 'google',
    name: 'Google',
    api: 'google-generative-ai',
    baseUrl: 'https://generativelanguage.googleapis.com/v1beta',
    auth: 'api-key',
    hasBuiltinModels: true,
  },
] as DshBuiltinProvider[];

test('a new route key named after a catalog route is catalog-owned', () => {
  assert.equal(isBuiltinProviderKey('google', builtinProviders), true);
  assert.equal(isBuiltinProviderKey('my-relay', builtinProviders), false);
  assert.equal(isBuiltinProviderKey('', builtinProviders), false);
  assert.equal(isBuiltinProviderKey('google', undefined), false);
});

test('the edit and add forms share one catalog-owned decision', () => {
  // Add path: a catalog key keeps the adapter protocol.
  assert.equal(isCatalogOwnedSaveTarget(undefined, false, 'google', builtinProviders), true);
  assert.equal(isCatalogOwnedSaveTarget(undefined, false, 'my-relay', builtinProviders), false);
  // Editing a catalog route is catalog-owned; copying it is not (new key).
  assert.equal(isCatalogOwnedSaveTarget(builtinRoute, false, 'deepseek-official', builtinProviders), true);
  assert.equal(isCatalogOwnedSaveTarget(builtinRoute, true, 'deepseek-official_copy', builtinProviders), false);
  // A custom route always owns its name and protocol.
  assert.equal(isCatalogOwnedSaveTarget(customRoute, false, 'deepseek-custom', builtinProviders), false);
  // Without catalog metadata the add path cannot pretend a key is built in.
  assert.equal(isCatalogOwnedSaveTarget(undefined, false, 'google', undefined), false);
});

test('effective API prefers the route override and falls back to the catalog', () => {
  const catalogOwned = {
    ...customRoute,
    providerKey: 'google',
    api: undefined,
    catalogApi: 'google-generative-ai',
    provider: { apiKeyEnv: 'GOOGLE_API_KEY' },
  } as unknown as DshRuntimeProviderView;
  assert.equal(getDshEffectiveApi(catalogOwned), 'google-generative-ai');

  const overridden = {
    ...catalogOwned,
    api: 'openai-completions',
  } as unknown as DshRuntimeProviderView;
  assert.equal(getDshEffectiveApi(overridden), 'openai-completions');
});

test('effective base URL prefers the route override and falls back to the catalog', () => {
  const catalogOwned = {
    ...customRoute,
    providerKey: 'google',
    catalogBaseUrl: 'https://generativelanguage.googleapis.com/v1beta',
    provider: { apiKeyEnv: 'GOOGLE_API_KEY' },
  } as unknown as DshRuntimeProviderView;
  assert.equal(
    getDshEffectiveBaseUrl(catalogOwned),
    'https://generativelanguage.googleapis.com/v1beta',
  );

  const overridden = {
    ...catalogOwned,
    provider: { ...catalogOwned.provider, baseURL: 'https://proxy.example.com/v1' },
  } as unknown as DshRuntimeProviderView;
  assert.equal(getDshEffectiveBaseUrl(overridden), 'https://proxy.example.com/v1');
});
