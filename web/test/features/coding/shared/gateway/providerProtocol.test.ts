import assert from 'node:assert/strict';
import test from 'node:test';

import {
  extractPluginProviderIdFromUrl,
  getPluginProviderRef,
  grokProviderNeedsGatewayProxy,
  isPluginBackedProvider,
  isPluginRoutedProvider,
  providerNeedsGatewayProxy,
} from '../../../../../features/coding/shared/gateway/providerProtocol.ts';

test('getPluginProviderRef reads the camelCase reference the backend writes', () => {
  const meta = {
    pluginProvider: {
      pluginSpec: '@magpie/plugin-antigravity',
      providerId: 'antigravity',
      accountKey: 'antigravity#work',
      accountStrategy: 'single',
    },
  };

  assert.deepEqual(getPluginProviderRef(meta), {
    pluginSpec: '@magpie/plugin-antigravity',
    providerId: 'antigravity',
    accountKey: 'antigravity#work',
    accountStrategy: 'single',
  });
});

test('getPluginProviderRef accepts snake_case and defaults the strategy', () => {
  const meta = {
    plugin_provider: {
      plugin_spec: 'plugin-zai',
      provider_id: 'zai',
    },
  };

  assert.deepEqual(getPluginProviderRef(meta), {
    pluginSpec: 'plugin-zai',
    providerId: 'zai',
    accountKey: null,
    accountStrategy: 'auto_rotate',
  });
});

test('getPluginProviderRef rejects a reference without both identities', () => {
  assert.equal(getPluginProviderRef(null), null);
  assert.equal(getPluginProviderRef({}), null);
  assert.equal(getPluginProviderRef({ pluginProvider: 'plugin-zai' }), null);
  assert.equal(
    getPluginProviderRef({ pluginProvider: { providerId: 'zai' } }),
    null,
  );
  assert.equal(
    getPluginProviderRef({ pluginProvider: { pluginSpec: 'plugin-zai' } }),
    null,
  );
});

test('isPluginBackedProvider is true only for a complete plugin reference', () => {
  assert.equal(isPluginBackedProvider({}), false);
  assert.equal(isPluginBackedProvider({ apiFormat: 'openai_chat' }), false);
  assert.equal(
    isPluginBackedProvider({
      pluginProvider: { pluginSpec: 'plugin-zai', providerId: 'zai' },
    }),
    true,
  );
});

test('extractPluginProviderIdFromUrl recognizes direct plugin endpoints', () => {
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:38271/plugin/zai/v1'),
    'zai',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://localhost:38271/plugin/zai'),
    'zai',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:38271/plugin/zai%2Dplus/v1/chat/completions'),
    'zai-plus',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('https://api.example.com/v1/plugin/zai'),
    null,
  );
  assert.equal(extractPluginProviderIdFromUrl('https://api.example.com/v1'), null);
  assert.equal(extractPluginProviderIdFromUrl('not a url'), null);
  assert.equal(extractPluginProviderIdFromUrl(''), null);
  assert.equal(extractPluginProviderIdFromUrl(null), null);
});

test('extractPluginProviderIdFromUrl rejects remote AI Toolbox instances', () => {
  for (const remoteUrl of [
    'http://192.0.2.10:37123/plugin/model-router',
    'http://192.0.2.10:37123/plugin/zai/v1',
    'http://198.51.100.8:37123/plugin/model-router/v1',
    'https://box.example.com/plugin/zai/v1',
    'http://192.0.2.10:37123/plugin/model-router##',
    '//192.0.2.10:37123/plugin/model-router',
  ]) {
    assert.equal(extractPluginProviderIdFromUrl(remoteUrl), null, remoteUrl);
  }
});

test('extractPluginProviderIdFromUrl recognizes local loopback variants and relative paths', () => {
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:37123/plugin/model-router'),
    'model-router',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://localhost:37123/plugin/zai'),
    'zai',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://sub.localhost:37123/plugin/zai'),
    'zai',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://[::1]:37123/plugin/zai/v1'),
    'zai',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://[::]:37123/plugin/zai'),
    'zai',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://[::ffff:127.0.0.1]:37123/plugin/zai'),
    'zai',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://[::ffff:0.0.0.0]:37123/plugin/zai'),
    'zai',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://0.0.0.0:37123/plugin/zai/v1'),
    'zai',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://LOCALHOST.:37123/plugin/zai'),
    'zai',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:37123/plugin/model-router##'),
    'model-router',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('/plugin/model-router/v1'),
    'model-router',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('/plugin/zai?x=1#frag'),
    'zai',
  );
});

test('extractPluginProviderIdFromUrl filters invalid decoded provider ids', () => {
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:37123/plugin/zai%2Fplus/v1'),
    null,
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:37123/plugin/zai%5Cplus/v1'),
    null,
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:37123/plugin/%20/v1'),
    null,
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:37123/plugin/%2E%20/v1'),
    null,
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:37123/plugin/%E0%A4%A/v1'),
    null,
  );
});

test('extractPluginProviderIdFromUrl enforces options.gatewayPort for absolute URLs', () => {
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:37123/plugin/model-router', {
      gatewayPort: 37123,
    }),
    'model-router',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:47123/plugin/model-router', {
      gatewayPort: 37123,
    }),
    null,
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1/plugin/model-router', {
      gatewayPort: 80,
    }),
    'model-router',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('https://localhost/plugin/zai', {
      gatewayPort: 443,
    }),
    'zai',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('https://localhost/plugin/zai', {
      gatewayPort: 80,
    }),
    null,
  );
  // Relative paths carry no port, and an invalid gatewayPort is ignored.
  assert.equal(
    extractPluginProviderIdFromUrl('/plugin/model-router/v1', {
      gatewayPort: 37123,
    }),
    'model-router',
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:47123/plugin/zai', {
      gatewayPort: 0,
    }),
    'zai',
  );
});

test('remote endpoints are not plugin-routed or forced through the gateway', () => {
  const remoteModelRouter = {
    baseUrl: 'http://192.0.2.10:37123/plugin/model-router',
  };
  assert.equal(isPluginRoutedProvider(remoteModelRouter), false);
  assert.equal(
    providerNeedsGatewayProxy('gemini_native', 'gemini_native', remoteModelRouter),
    false,
  );
  assert.equal(
    grokProviderNeedsGatewayProxy('openai_chat', {
      baseUrl: 'http://192.0.2.10:37123/plugin/model-router/v1',
    }),
    false,
  );
  assert.equal(
    isPluginRoutedProvider({
      baseUrl: 'https://box.example.com/plugin/zai/v1',
    }),
    false,
  );
});

test('a plugin-backed provider always requires the gateway', () => {
  const pluginMeta = {
    pluginProvider: { pluginSpec: 'plugin-zai', providerId: 'zai' },
  };

  // The protocol matches natively, but the transport still lives in the plugin
  // bridge, so a direct config would point at an unreachable endpoint.
  assert.equal(
    providerNeedsGatewayProxy('openai_chat', 'openai_chat', { meta: pluginMeta }),
    true,
  );
  assert.equal(
    providerNeedsGatewayProxy('openai_chat', 'openai_chat', {
      baseUrl: 'http://127.0.0.1:38271/plugin/zai/v1',
    }),
    true,
  );
  assert.equal(
    providerNeedsGatewayProxy('openai_chat', 'openai_chat', {
      meta: { apiFormat: 'openai_chat' },
      baseUrl: 'https://api.example.com/v1',
    }),
    false,
  );
  assert.equal(
    providerNeedsGatewayProxy('openai_chat', 'anthropic_messages', null),
    true,
  );
});

test('grok still gates Gemini Native and now gates plugin routes', () => {
  assert.equal(grokProviderNeedsGatewayProxy('gemini_native'), true);
  assert.equal(grokProviderNeedsGatewayProxy('openai_chat'), false);
  assert.equal(
    grokProviderNeedsGatewayProxy('openai_chat', {
      baseUrl: 'http://127.0.0.1:38271/plugin/grok/v1',
    }),
    true,
  );
});

test('extractPluginProviderIdFromUrl recognizes root-compat model router endpoints on local hosts', () => {
  for (const localUrl of [
    'http://127.0.0.1:37123/',
    'http://127.0.0.1:37123',
    'http://127.0.0.1:37123/v1',
    'http://127.0.0.1:37123/v1/',
    'http://localhost:37123/v1beta',
    'http://[::1]:37123/v1',
    'http://0.0.0.0:37123/v1beta',
    '/v1',
    '/v1beta',
    '/',
  ]) {
    assert.equal(
      extractPluginProviderIdFromUrl(localUrl, { rootCompatEnabled: true }),
      'model-router',
      localUrl,
    );
  }

  // Root compat is opt-in: without it root paths are not model-router routes.
  for (const localUrl of [
    'http://127.0.0.1:37123/',
    'http://127.0.0.1:37123/v1',
    'http://127.0.0.1:37123/v1beta',
  ]) {
    assert.equal(extractPluginProviderIdFromUrl(localUrl), null, localUrl);
    assert.equal(
      extractPluginProviderIdFromUrl(localUrl, { rootCompatEnabled: false }),
      null,
      localUrl,
    );
  }
});

test('extractPluginProviderIdFromUrl root compat rejects remote hosts and non-root paths', () => {
  for (const remoteUrl of [
    'http://192.0.2.10:37123/v1',
    'http://192.0.2.10:37123/',
    'https://box.example.com/v1beta',
    'https://box.example.com/ai-toolbox/v1',
  ]) {
    assert.equal(
      extractPluginProviderIdFromUrl(remoteUrl, { rootCompatEnabled: true }),
      null,
      remoteUrl,
    );
  }
  for (const nonRootPath of [
    'http://127.0.0.1:37123/openai/v1',
    'http://127.0.0.1:37123/anthropic',
    'http://127.0.0.1:37123/v1/chat/completions',
    'http://127.0.0.1:37123/v1beta/models',
    'http://127.0.0.1:37123/other',
  ]) {
    assert.equal(
      extractPluginProviderIdFromUrl(nonRootPath, { rootCompatEnabled: true }),
      null,
      nonRootPath,
    );
  }
  // The gateway port check still applies in root compat mode.
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:47123/v1', {
      gatewayPort: 37123,
      rootCompatEnabled: true,
    }),
    null,
  );
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:37123/v1', {
      gatewayPort: 37123,
      rootCompatEnabled: true,
    }),
    'model-router',
  );
  // `/plugin/<id>` keeps precedence over root compat detection.
  assert.equal(
    extractPluginProviderIdFromUrl('http://127.0.0.1:37123/plugin/zai/v1', {
      rootCompatEnabled: true,
    }),
    'zai',
  );
});

test('root-compat local endpoints route through the gateway only when opted in', () => {
  const rootCompatSource = {
    baseUrl: 'http://127.0.0.1:37123/v1',
    rootCompatEnabled: true,
  };
  assert.equal(isPluginRoutedProvider(rootCompatSource), true);
  assert.equal(
    providerNeedsGatewayProxy('openai_chat', 'openai_chat', rootCompatSource),
    true,
  );
  assert.equal(grokProviderNeedsGatewayProxy('openai_chat', rootCompatSource), true);
  assert.equal(isPluginRoutedProvider({ baseUrl: 'http://127.0.0.1:37123/v1' }), false);
  assert.equal(
    providerNeedsGatewayProxy(
      'openai_chat',
      'openai_chat',
      { baseUrl: 'http://127.0.0.1:37123/v1' },
    ),
    false,
  );
  assert.equal(
    providerNeedsGatewayProxy(
      'openai_chat',
      'openai_chat',
      { baseUrl: 'http://127.0.0.1:37123/v1', rootCompatEnabled: true },
    ),
    true,
  );
  assert.equal(
    isPluginRoutedProvider({
      baseUrl: 'http://192.0.2.10:37123/v1',
      rootCompatEnabled: true,
    }),
    false,
  );
});
