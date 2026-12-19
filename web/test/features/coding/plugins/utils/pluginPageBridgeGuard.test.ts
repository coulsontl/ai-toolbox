/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  describePluginPageBridgeError,
  isEarlyServiceHelloMessage,
  isPluginPageExtensionTaskBridgeAllowed,
  MAX_PLUGIN_PAGE_COPY_BYTES,
  readPluginPageBusySignal,
  resolvePluginPageLoadDecision,
  resolveTrustedServiceOrigin,
  shouldAcceptPluginPageBridgeMessage,
  validatePluginPageCopyText,
} from '../../../../../features/coding/plugins/utils/pluginPageBridgeGuard.ts';

const SERVICE_URL = 'http://127.0.0.1:3488';
const SERVICE_ORIGIN = 'http://127.0.0.1:3488';
const HOST_ORIGIN = 'http://tauri.localhost';
const OPAQUE_ORIGIN = 'null';
const BRIDGE_NONCE = 'frame-secret';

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
  assert.equal(readPluginPageBusySignal({ event: 'theme', data: { wall: true } }), null);
  assert.equal(readPluginPageBusySignal({ method: 'hello', params: {} }), null);
});
