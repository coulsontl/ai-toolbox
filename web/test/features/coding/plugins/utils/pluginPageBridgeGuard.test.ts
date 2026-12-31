/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  describePluginPageBridgeError,
  isEarlyServiceHelloMessage,
  isPluginPageExtensionTaskBridgeAllowed,
  isProxiedPluginServiceUrl,
  MAX_PLUGIN_BRIDGE_EXTERNAL_URL_LENGTH,
  MAX_PLUGIN_PAGE_COPY_BYTES,
  readPluginPageBusySignal,
  resolvePluginPageFrameOriginPolicy,
  resolvePluginPageLoadDecision,
  resolvePluginPageServiceTarget,
  resolveTrustedServiceOrigin,
  shouldAcceptPluginPageBridgeMessage,
  shouldKeepHandshakeOnServiceLoad,
  validatePluginBridgeExternalUrl,
  validatePluginPageCopyText,
} from '../../../../../features/coding/plugins/utils/pluginPageBridgeGuard.ts';

const SERVICE_URL = 'http://127.0.0.1:3488';
const SERVICE_ORIGIN = 'http://127.0.0.1:3488';
const HOST_ORIGIN = 'http://tauri.localhost';
const OPAQUE_ORIGIN = 'null';
const BRIDGE_NONCE = 'frame-secret';
const PROXIED_SERVICE_URL = '_magpie/service/';
const PROXIED_SERVICE_PATH = '/_plugin/0123456789abcdef0123456789abcdef/_magpie/service/';
const HEADLESS_HOST_ORIGIN = 'http://panel.example.com:37123';

test('static page: only the first load stays on the trusted entry', () => {
  assert.equal(
    resolvePluginPageLoadDecision({ serviceUrl: null, loadCount: 1 }),
    'entry',
  );
  assert.equal(
    resolvePluginPageLoadDecision({ serviceUrl: null, loadCount: 2 }),
    'blocked',
  );
  assert.equal(
    resolvePluginPageLoadDecision({ serviceUrl: null, loadCount: 3 }),
    'blocked',
  );
});

test('static page: bridge messages must echo the entry nonce', () => {
  const guard = (messageNonce: unknown) =>
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: null,
      expectedServiceOrigin: null,
      eventOrigin: OPAQUE_ORIGIN,
      inServiceMode: false,
      bridgeNonce: BRIDGE_NONCE,
      messageNonce,
    });

  assert.equal(guard(undefined), false);
  assert.equal(guard(null), false);
  assert.equal(guard(''), false);
  assert.equal(guard('forged-nonce'), false);
  assert.equal(guard(BRIDGE_NONCE), true);
});

test('static page: an invalid service mode cannot weaken the guard', () => {
  const guard = (messageNonce: unknown, eventOrigin: string = OPAQUE_ORIGIN) =>
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: null,
      expectedServiceOrigin: null,
      eventOrigin,
      inServiceMode: true,
      bridgeNonce: BRIDGE_NONCE,
      messageNonce,
    });

  assert.equal(guard(undefined), false);
  assert.equal(guard('forged-nonce'), false);
  // Without a trusted service origin there is no origin to bind to.
  assert.equal(guard(BRIDGE_NONCE), false);
});

test('static page: a missing nonce never matches, even when both sides are empty', () => {
  assert.equal(
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: null,
      expectedServiceOrigin: null,
      eventOrigin: OPAQUE_ORIGIN,
      inServiceMode: false,
      bridgeNonce: '',
      messageNonce: '',
    }),
    false,
  );
});

test('service page: the first load is still the nonce-bearing static entry', () => {
  const guard = (messageNonce: unknown) =>
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: SERVICE_URL,
      expectedServiceOrigin: SERVICE_ORIGIN,
      eventOrigin: OPAQUE_ORIGIN,
      inServiceMode: false,
      bridgeNonce: BRIDGE_NONCE,
      messageNonce,
    });

  assert.equal(
    resolvePluginPageLoadDecision({ serviceUrl: SERVICE_URL, loadCount: 1 }),
    'entry',
  );
  assert.equal(guard(undefined), false);
  assert.equal(guard('forged-nonce'), false);
  assert.equal(guard(BRIDGE_NONCE), true);
});

test('service page: later loads hand the iframe over to the loopback UI', () => {
  assert.equal(
    resolvePluginPageLoadDecision({ serviceUrl: SERVICE_URL, loadCount: 2 }),
    'service',
  );
  assert.equal(
    resolvePluginPageLoadDecision({ serviceUrl: SERVICE_URL, loadCount: 5 }),
    'service',
  );
});

test('service mode: nonce-less pagebridge messages from the service origin are accepted', () => {
  const guard = (messageNonce: unknown) =>
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: SERVICE_URL,
      expectedServiceOrigin: SERVICE_ORIGIN,
      eventOrigin: SERVICE_ORIGIN,
      inServiceMode: true,
      bridgeNonce: BRIDGE_NONCE,
      messageNonce,
    });

  assert.equal(guard(undefined), true);
  assert.equal(guard(null), true);
  assert.equal(guard(BRIDGE_NONCE), true);
  assert.equal(guard(''), false);
  assert.equal(guard('forged-nonce'), false);
});

test('service mode: every foreign event origin is rejected, nonce or not', () => {
  for (const eventOrigin of [OPAQUE_ORIGIN, 'http://127.0.0.1:3499', 'https://evil.example']) {
    const guard = (messageNonce: unknown) =>
      shouldAcceptPluginPageBridgeMessage({
        serviceUrl: SERVICE_URL,
        expectedServiceOrigin: SERVICE_ORIGIN,
        eventOrigin,
        inServiceMode: true,
        bridgeNonce: BRIDGE_NONCE,
        messageNonce,
      });

    assert.equal(guard(undefined), false, `${eventOrigin} must not send a nonce-less message`);
    assert.equal(guard(BRIDGE_NONCE), false, `${eventOrigin} must not send a nonce either`);
  }
});

test('service mode: an unresolved service origin trusts nothing', () => {
  assert.equal(
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: SERVICE_URL,
      expectedServiceOrigin: null,
      eventOrigin: SERVICE_ORIGIN,
      inServiceMode: true,
      bridgeNonce: BRIDGE_NONCE,
      messageNonce: undefined,
    }),
    false,
  );
});

test('service mode: extension task bridge is disabled', () => {
  assert.equal(isPluginPageExtensionTaskBridgeAllowed(false), true);
  assert.equal(isPluginPageExtensionTaskBridgeAllowed(true), false);
});

test('proxied service urls: relative and token-scoped paths resolve to an opaque target', () => {
  const proxiedTarget = {
    kind: 'proxied',
    eventOrigin: OPAQUE_ORIGIN,
    targetOrigin: '*',
    allowSameOrigin: false,
  };
  const uppercaseHexPath = '/_plugin/0123456789ABCDEF0123456789ABCDEF/_magpie/service/';

  assert.equal(isProxiedPluginServiceUrl(PROXIED_SERVICE_URL), true);
  assert.equal(isProxiedPluginServiceUrl(PROXIED_SERVICE_PATH), true);
  assert.equal(isProxiedPluginServiceUrl(uppercaseHexPath), true);
  assert.deepEqual(resolvePluginPageServiceTarget(PROXIED_SERVICE_URL, HEADLESS_HOST_ORIGIN), proxiedTarget);
  assert.deepEqual(resolvePluginPageServiceTarget(PROXIED_SERVICE_PATH, HOST_ORIGIN), proxiedTarget);
  assert.deepEqual(resolvePluginPageServiceTarget(uppercaseHexPath, HEADLESS_HOST_ORIGIN), proxiedTarget);
});

test('proxied service urls: malformed, absolute and same-origin urls are rejected', () => {
  for (const invalid of [
    '../_magpie/service/',
    '_magpie/service',
    'https://evil.example/_magpie/service/',
    `${HEADLESS_HOST_ORIGIN}/_magpie/service/`,
    '/_plugin/short/_magpie/service/',
    '/_plugin/0123456789abcdef0123456789abcdef/_magpie/service',
    '/_plugin/0123456789abcdef0123456789abcdef/_magpie/other/',
    '/_plugin/gggggggggggggggggggggggggggggggg/_magpie/service/',
    '',
    null,
  ]) {
    assert.equal(isProxiedPluginServiceUrl(invalid), false, `${String(invalid)} must not be proxied`);
    assert.equal(
      resolvePluginPageServiceTarget(invalid, HEADLESS_HOST_ORIGIN),
      null,
      `${String(invalid)} must not resolve`,
    );
  }
  // A full URL is not the relative proxied service, and a same-origin URL is
  // never a trusted loopback service.
  assert.equal(resolvePluginPageServiceTarget(`${SERVICE_ORIGIN}/_magpie/service/`, SERVICE_ORIGIN), null);
  assert.equal(resolvePluginPageServiceTarget(SERVICE_URL, SERVICE_ORIGIN), null);
  assert.equal(resolvePluginPageServiceTarget('https://evil.example', HOST_ORIGIN), null);
});

test('loopback service urls keep their real origin and allow same-origin', () => {
  assert.deepEqual(resolvePluginPageServiceTarget(SERVICE_URL, HOST_ORIGIN), {
    kind: 'loopback',
    eventOrigin: SERVICE_ORIGIN,
    targetOrigin: SERVICE_ORIGIN,
    allowSameOrigin: true,
  });
  assert.deepEqual(resolvePluginPageServiceTarget('http://localhost:3488', HOST_ORIGIN), {
    kind: 'loopback',
    eventOrigin: 'http://localhost:3488',
    targetOrigin: 'http://localhost:3488',
    allowSameOrigin: true,
  });
});

test('untrusted service urls cannot turn later loads into service loads', () => {
  assert.equal(
    resolvePluginPageLoadDecision({
      serviceUrl: 'https://evil.example',
      loadCount: 2,
      hasTrustedService: false,
    }),
    'blocked',
  );
  assert.equal(
    resolvePluginPageLoadDecision({
      serviceUrl: SERVICE_URL,
      loadCount: 2,
      hasTrustedService: false,
    }),
    'blocked',
  );
  assert.equal(
    resolvePluginPageLoadDecision({
      serviceUrl: null,
      loadCount: 2,
      hasTrustedService: true,
    }),
    'blocked',
  );
  assert.equal(
    resolvePluginPageLoadDecision({
      serviceUrl: SERVICE_URL,
      loadCount: 2,
      hasTrustedService: true,
    }),
    'service',
  );
  assert.equal(
    resolvePluginPageLoadDecision({
      serviceUrl: PROXIED_SERVICE_URL,
      loadCount: 2,
      hasTrustedService: true,
    }),
    'service',
  );
});

test('proxied service page: the entry still must echo the nonce', () => {
  const guard = (messageNonce: unknown) =>
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: PROXIED_SERVICE_URL,
      expectedServiceOrigin: OPAQUE_ORIGIN,
      serviceMode: 'proxied',
      eventOrigin: OPAQUE_ORIGIN,
      inServiceMode: false,
      bridgeNonce: BRIDGE_NONCE,
      messageNonce,
    });

  assert.equal(guard(undefined), false);
  assert.equal(guard('forged-nonce'), false);
  assert.equal(guard(BRIDGE_NONCE), true);
});

test('proxied service mode: accepts only opaque-origin messages', () => {
  const guard = (eventOrigin: string, messageNonce: unknown) =>
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: PROXIED_SERVICE_URL,
      expectedServiceOrigin: OPAQUE_ORIGIN,
      serviceMode: 'proxied',
      eventOrigin,
      inServiceMode: true,
      bridgeNonce: BRIDGE_NONCE,
      messageNonce,
    });

  assert.equal(guard(OPAQUE_ORIGIN, undefined), true);
  assert.equal(guard(OPAQUE_ORIGIN, null), true);
  assert.equal(guard(OPAQUE_ORIGIN, BRIDGE_NONCE), true);
  assert.equal(guard(OPAQUE_ORIGIN, ''), false);
  assert.equal(guard(OPAQUE_ORIGIN, 'forged-nonce'), false);
  for (const eventOrigin of [HEADLESS_HOST_ORIGIN, SERVICE_ORIGIN, 'https://evil.example']) {
    assert.equal(guard(eventOrigin, undefined), false, `${eventOrigin} must not send a nonce-less message`);
    assert.equal(guard(eventOrigin, BRIDGE_NONCE), false, `${eventOrigin} must not send a nonce either`);
  }
  // A misconfigured proxied guard never falls back to trusting a real origin.
  assert.equal(
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: PROXIED_SERVICE_URL,
      expectedServiceOrigin: HEADLESS_HOST_ORIGIN,
      serviceMode: 'proxied',
      eventOrigin: HEADLESS_HOST_ORIGIN,
      inServiceMode: true,
      bridgeNonce: BRIDGE_NONCE,
      messageNonce: undefined,
    }),
    false,
  );
});

test('early service hello: proxied mode only trusts the opaque service document', () => {
  const base = {
    serviceUrl: PROXIED_SERVICE_URL,
    expectedServiceOrigin: OPAQUE_ORIGIN,
    serviceMode: 'proxied' as const,
    eventOrigin: OPAQUE_ORIGIN,
    entryHandshaken: true,
    inServiceMode: false,
    bridgeNonce: BRIDGE_NONCE,
    method: 'hello',
    messageNonce: undefined as unknown,
  };

  assert.equal(isEarlyServiceHelloMessage(base), true);
  assert.equal(isEarlyServiceHelloMessage({ ...base, messageNonce: null }), true);
  assert.equal(isEarlyServiceHelloMessage({ ...base, eventOrigin: HEADLESS_HOST_ORIGIN }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, eventOrigin: SERVICE_ORIGIN }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, eventOrigin: 'https://evil.example' }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, messageNonce: 'forged-nonce' }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, entryHandshaken: false }), false);
});

test('service load keeps the entry handshake only when the entry handshook and the service is trusted', () => {
  assert.equal(
    shouldKeepHandshakeOnServiceLoad({ entryHandshaken: true, hasTrustedService: true }),
    true,
  );
  assert.equal(
    shouldKeepHandshakeOnServiceLoad({ entryHandshaken: false, hasTrustedService: true }),
    false,
  );
  assert.equal(
    shouldKeepHandshakeOnServiceLoad({ entryHandshaken: true, hasTrustedService: false }),
    false,
  );
  assert.equal(
    shouldKeepHandshakeOnServiceLoad({ entryHandshaken: false, hasTrustedService: false }),
    false,
  );
});

test('trusted service origin: loopback http(s) urls resolve to their origin', () => {
  assert.equal(resolveTrustedServiceOrigin(SERVICE_URL, HOST_ORIGIN), SERVICE_ORIGIN);
  assert.equal(
    resolveTrustedServiceOrigin('http://localhost:3488', HOST_ORIGIN),
    'http://localhost:3488',
  );
  assert.equal(
    resolveTrustedServiceOrigin('http://[::1]:3488', HOST_ORIGIN),
    'http://[::1]:3488',
  );
  assert.equal(
    resolveTrustedServiceOrigin('https://127.0.0.1:4388', HOST_ORIGIN),
    'https://127.0.0.1:4388',
  );
  // Same host as the host window but a different port is still a distinct origin.
  assert.equal(
    resolveTrustedServiceOrigin(SERVICE_URL, 'http://127.0.0.1:3000'),
    SERVICE_ORIGIN,
  );
});

test('trusted service origin: non-loopback, same-as-host and non-http urls are rejected', () => {
  assert.equal(resolveTrustedServiceOrigin('http://192.168.1.5:3488', HOST_ORIGIN), null);
  assert.equal(resolveTrustedServiceOrigin('https://evil.example', HOST_ORIGIN), null);
  assert.equal(resolveTrustedServiceOrigin(SERVICE_URL, SERVICE_ORIGIN), null);
  assert.equal(resolveTrustedServiceOrigin('tauri://localhost', HOST_ORIGIN), null);
  assert.equal(resolveTrustedServiceOrigin('file:///tmp/index.html', HOST_ORIGIN), null);
  assert.equal(resolveTrustedServiceOrigin('not a url', HOST_ORIGIN), null);
  assert.equal(resolveTrustedServiceOrigin(null, HOST_ORIGIN), null);
  assert.equal(resolveTrustedServiceOrigin('', HOST_ORIGIN), null);
});

test('early service hello: adopted only after the static entry handshake', () => {
  const guard = (overrides: Partial<Parameters<typeof isEarlyServiceHelloMessage>[0]>) =>
    isEarlyServiceHelloMessage({
      serviceUrl: SERVICE_URL,
      expectedServiceOrigin: SERVICE_ORIGIN,
      eventOrigin: SERVICE_ORIGIN,
      entryHandshaken: true,
      inServiceMode: false,
      bridgeNonce: BRIDGE_NONCE,
      method: 'hello',
      messageNonce: undefined,
      ...overrides,
    });

  assert.equal(guard({}), true);
  assert.equal(guard({ messageNonce: null }), true);
});

test('early service hello: static pages, foreign origins and other methods never trigger it', () => {
  const base = {
    serviceUrl: SERVICE_URL,
    expectedServiceOrigin: SERVICE_ORIGIN,
    eventOrigin: SERVICE_ORIGIN,
    entryHandshaken: true,
    inServiceMode: false,
    bridgeNonce: BRIDGE_NONCE,
    method: 'hello',
    messageNonce: undefined as unknown,
  };

  assert.equal(isEarlyServiceHelloMessage({ ...base, serviceUrl: null }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, expectedServiceOrigin: null }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, entryHandshaken: false }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, inServiceMode: true }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, method: 'options.get' }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, method: 'size' }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, messageNonce: '' }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, messageNonce: 'forged-nonce' }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, messageNonce: BRIDGE_NONCE }), false);
  assert.equal(isEarlyServiceHelloMessage({ ...base, bridgeNonce: '' }), false);
});

test('early service hello: opaque and foreign event origins are rejected', () => {
  const base = {
    serviceUrl: SERVICE_URL,
    expectedServiceOrigin: SERVICE_ORIGIN,
    eventOrigin: SERVICE_ORIGIN,
    entryHandshaken: true,
    inServiceMode: false,
    bridgeNonce: BRIDGE_NONCE,
    method: 'hello',
    messageNonce: undefined as unknown,
  };

  assert.equal(isEarlyServiceHelloMessage({ ...base, eventOrigin: OPAQUE_ORIGIN }), false);
  assert.equal(
    isEarlyServiceHelloMessage({ ...base, eventOrigin: 'http://127.0.0.1:3499' }),
    false,
  );
  assert.equal(
    isEarlyServiceHelloMessage({ ...base, eventOrigin: 'https://evil.example' }),
    false,
  );
});

test('early service hello: the adopted mode then accepts its nonce-less hello', () => {
  const guardInput = {
    serviceUrl: SERVICE_URL,
    expectedServiceOrigin: SERVICE_ORIGIN,
    eventOrigin: SERVICE_ORIGIN,
    entryHandshaken: true,
    inServiceMode: false,
    bridgeNonce: BRIDGE_NONCE,
    method: 'hello',
    messageNonce: undefined as unknown,
  };
  assert.equal(isEarlyServiceHelloMessage(guardInput), true);
  // PluginPageFrame flips service mode before the normal message guard runs.
  assert.equal(
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: guardInput.serviceUrl,
      expectedServiceOrigin: guardInput.expectedServiceOrigin,
      eventOrigin: guardInput.eventOrigin,
      inServiceMode: true,
      bridgeNonce: guardInput.bridgeNonce,
      messageNonce: guardInput.messageNonce,
    }),
    true,
  );
});

test('bridge errors expose the options_too_large code from a backend string prefix', () => {
  assert.deepEqual(
    describePluginPageBridgeError(
      'options_too_large: Plugin options are 1048577 bytes of compact JSON; at most 1 MiB is allowed',
      'fallback',
    ),
    {
      message: 'Plugin options are 1048577 bytes of compact JSON; at most 1 MiB is allowed',
      code: 'options_too_large',
    },
  );
  assert.deepEqual(
    describePluginPageBridgeError({ code: 'options_too_large' }, 'fallback'),
    { message: 'Plugin options can be at most 1 MiB of JSON', code: 'options_too_large' },
  );
  assert.deepEqual(
    describePluginPageBridgeError(new Error('Plugin is disabled'), 'fallback'),
    { message: 'Plugin is disabled' },
  );
  assert.deepEqual(describePluginPageBridgeError(null, 'fallback'), { message: 'fallback' });
});

test('text.copy payloads must be strings of at most 2 MiB of UTF-8', () => {
  assert.deepEqual(validatePluginPageCopyText(undefined), {
    ok: false,
    error: 'text.copy requires a string',
  });
  assert.deepEqual(validatePluginPageCopyText(42), {
    ok: false,
    error: 'text.copy requires a string',
  });
  assert.deepEqual(validatePluginPageCopyText(''), { ok: true, text: '' });

  const exact = 'a'.repeat(MAX_PLUGIN_PAGE_COPY_BYTES);
  assert.deepEqual(validatePluginPageCopyText(exact), { ok: true, text: exact });
  assert.deepEqual(validatePluginPageCopyText(`${exact}a`), {
    ok: false,
    error: 'text.copy text exceeds 2 MiB',
  });
  // Multi-byte characters count in UTF-8 bytes, not UTF-16 code units.
  const multibyte = 'é'.repeat(MAX_PLUGIN_PAGE_COPY_BYTES / 2 + 1);
  assert.equal(validatePluginPageCopyText(multibyte).ok, false);
});

test('busy signals are read from event/data and method/params shapes', () => {
  assert.equal(readPluginPageBusySignal({ event: 'busy', data: { busy: true } }), true);
  assert.equal(readPluginPageBusySignal({ event: 'busy', data: { busy: false } }), false);
  assert.equal(readPluginPageBusySignal({ event: 'busy', data: {} }), false);
  assert.equal(
    readPluginPageBusySignal({ method: 'busy', params: { busy: true } }),
    true,
  );
  assert.equal(
    readPluginPageBusySignal({ method: 'busy', params: { busy: 0 } }),
    false,
  );
  const upstreamBusyMessage = { magpie: 1, method: 'busy', params: { busy: true } };
  assert.equal(readPluginPageBusySignal(upstreamBusyMessage), true);
  const bridgeBusyMessage = { magpie: 1, event: 'busy', data: { busy: true } };
  assert.equal(readPluginPageBusySignal(bridgeBusyMessage), true);
  assert.equal(readPluginPageBusySignal({ method: 'busy', params: null }), false);
  assert.equal(readPluginPageBusySignal({ event: 'busy', data: null }), false);
  assert.equal(readPluginPageBusySignal({ event: 'theme', data: { wall: true } }), null);
  assert.equal(readPluginPageBusySignal({ method: 'hello', params: {} }), null);
  assert.equal(
    readPluginPageBusySignal({ method: 'url.open', params: { url: 'https://example.com' } }),
    null,
  );
});

test('external url validation: http(s) urls outside the host origin normalize to href', () => {
  assert.equal(
    validatePluginBridgeExternalUrl(' https://example.com/a/../docs?x=1#top ', HOST_ORIGIN),
    'https://example.com/docs?x=1#top',
  );
  assert.equal(
    validatePluginBridgeExternalUrl('http://example.com:8080/path', HOST_ORIGIN),
    'http://example.com:8080/path',
  );
  // Same hostname on another port is still a distinct origin.
  assert.equal(
    validatePluginBridgeExternalUrl('http://tauri.localhost:8080/x', 'http://tauri.localhost'),
    'http://tauri.localhost:8080/x',
  );
  // A loopback service page may open its own service origin externally.
  assert.equal(
    validatePluginBridgeExternalUrl('http://127.0.0.1:3498/page', HOST_ORIGIN),
    'http://127.0.0.1:3498/page',
  );
  const prefix = 'https://example.com/';
  const exact = `${prefix}${'a'.repeat(MAX_PLUGIN_BRIDGE_EXTERNAL_URL_LENGTH - prefix.length)}`;
  assert.equal(exact.length, MAX_PLUGIN_BRIDGE_EXTERNAL_URL_LENGTH);
  assert.equal(validatePluginBridgeExternalUrl(exact, HOST_ORIGIN), exact);
});

test('external url validation: rejects non-strings, oversized, non-http, credentialed and host-origin urls', () => {
  for (const invalid of [
    undefined,
    null,
    42,
    {},
    '',
    '   ',
    'example.com/path',
    '/relative/path',
    'https://',
    'ftp://example.com/file',
    'file:///etc/passwd',
    'javascript:alert(1)',
    'data:text/html,hi',
    'tauri://localhost',
    'https://user:pass@example.com/',
    'https://user@example.com/',
    `${HOST_ORIGIN}/plugins/page/demo`,
    `https://example.com/${'a'.repeat(MAX_PLUGIN_BRIDGE_EXTERNAL_URL_LENGTH)}`,
  ]) {
    assert.equal(
      validatePluginBridgeExternalUrl(invalid, HOST_ORIGIN),
      null,
      `${String(invalid)} must be rejected`,
    );
  }
});

const PANEL_ORIGIN = 'http://203.0.113.3:37123';
const ISOLATED_ORIGIN = 'http://203.0.113.3:37124';
const ISOLATED_PAGE_URL = `${ISOLATED_ORIGIN}/_plugin/0123456789abcdef0123456789abcdef/index.html`;
const OPAQUE_FRAME_POLICY = {
  allowSameOrigin: false,
  eventOrigin: OPAQUE_ORIGIN,
  targetOrigin: '*',
};

test('frame origin policy: isolated allow-same-origin pins event and target origin', () => {
  assert.deepEqual(
    resolvePluginPageFrameOriginPolicy({
      sessionUrl: ISOLATED_PAGE_URL,
      allowSameOrigin: true,
      hostOrigin: PANEL_ORIGIN,
    }),
    {
      allowSameOrigin: true,
      eventOrigin: ISOLATED_ORIGIN,
      targetOrigin: ISOLATED_ORIGIN,
    },
  );
  // Desktop loopback page server on a distinct origin from the Tauri window.
  assert.deepEqual(
    resolvePluginPageFrameOriginPolicy({
      sessionUrl: 'http://127.0.0.1:37124/_plugin/token/index.html',
      allowSameOrigin: true,
      hostOrigin: 'http://tauri.localhost',
    }),
    {
      allowSameOrigin: true,
      eventOrigin: 'http://127.0.0.1:37124',
      targetOrigin: 'http://127.0.0.1:37124',
    },
  );
  // A relative URL is resolved against the host origin, so an isolated origin
  // host is never misread as same-origin and a same-origin host stays opaque.
  assert.deepEqual(
    resolvePluginPageFrameOriginPolicy({
      sessionUrl: '/_plugin/token/index.html',
      allowSameOrigin: true,
      hostOrigin: PANEL_ORIGIN,
    }),
    OPAQUE_FRAME_POLICY,
  );
});

test('frame origin policy: same-origin, relative and non-http urls never grant allow-same-origin', () => {
  for (const sessionUrl of [
    `${PANEL_ORIGIN}/_plugin/token/index.html`,
    '/_plugin/token/index.html',
    '../_plugin/token/index.html',
    'file:///tmp/index.html',
    'javascript:alert(1)',
    'data:text/html,hi',
    'tauri://localhost/_plugin/token/index.html',
    '',
    '   ',
    null,
    undefined,
  ]) {
    assert.deepEqual(
      resolvePluginPageFrameOriginPolicy({
        sessionUrl,
        allowSameOrigin: true,
        hostOrigin: PANEL_ORIGIN,
      }),
      OPAQUE_FRAME_POLICY,
      `${String(sessionUrl)} must stay opaque`,
    );
  }
  assert.deepEqual(
    resolvePluginPageFrameOriginPolicy({
      sessionUrl: '/_plugin/token/index.html',
      allowSameOrigin: true,
      hostOrigin: 'http://tauri.localhost',
    }),
    OPAQUE_FRAME_POLICY,
  );
});

test('frame origin policy: the backend flag must be true to grant allow-same-origin', () => {
  assert.deepEqual(
    resolvePluginPageFrameOriginPolicy({
      sessionUrl: ISOLATED_PAGE_URL,
      hostOrigin: PANEL_ORIGIN,
    }),
    OPAQUE_FRAME_POLICY,
  );
  assert.deepEqual(
    resolvePluginPageFrameOriginPolicy({
      sessionUrl: ISOLATED_PAGE_URL,
      allowSameOrigin: false,
      hostOrigin: PANEL_ORIGIN,
    }),
    OPAQUE_FRAME_POLICY,
  );
});

test('static page with isolated allow-same-origin must send the pinned event origin', () => {
  const guard = (eventOrigin: string, messageNonce: unknown) =>
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: null,
      expectedServiceOrigin: null,
      expectedEntryOrigin: ISOLATED_ORIGIN,
      eventOrigin,
      inServiceMode: false,
      bridgeNonce: BRIDGE_NONCE,
      messageNonce,
    });

  assert.equal(guard(ISOLATED_ORIGIN, BRIDGE_NONCE), true);
  assert.equal(guard(OPAQUE_ORIGIN, BRIDGE_NONCE), false);
  assert.equal(guard('https://evil.example', BRIDGE_NONCE), false);
  assert.equal(guard(PANEL_ORIGIN, BRIDGE_NONCE), false);
  assert.equal(guard(ISOLATED_ORIGIN, 'forged-nonce'), false);
  assert.equal(guard(ISOLATED_ORIGIN, undefined), false);
});

test('static page legacy opaque policy keeps nonce-only origin handling', () => {
  const guard = (eventOrigin: string, messageNonce: unknown) =>
    shouldAcceptPluginPageBridgeMessage({
      serviceUrl: null,
      expectedServiceOrigin: null,
      expectedEntryOrigin: null,
      eventOrigin,
      inServiceMode: false,
      bridgeNonce: BRIDGE_NONCE,
      messageNonce,
    });

  assert.equal(guard(OPAQUE_ORIGIN, BRIDGE_NONCE), true);
  assert.equal(guard(ISOLATED_ORIGIN, BRIDGE_NONCE), true);
  assert.equal(guard(ISOLATED_ORIGIN, 'forged-nonce'), false);
});
