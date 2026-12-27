/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { ProxyProfile } from '../../../../../services/proxyPoolApi.ts';
import {
  CAPTCHA_PROXY_MODES,
  CAPTCHA_PROXY_PROTOCOLS,
  buildCaptchaProxyPatchSelection,
  filterCaptchaProxyProfiles,
  isCaptchaProxySelectionValid,
  normalizeCaptchaProxySelection,
} from '../../../../../features/coding/plugins/utils/captchaProxyHelpers.ts';

const profileFixture = (patch: Partial<ProxyProfile> = {}): ProxyProfile => ({
  id: 'proxy-1',
  name: 'Tokyo',
  protocol: 'http',
  host: '127.0.0.1',
  port: 7890,
  username: null,
  password: null,
  enabled: true,
  lastTest: null,
  createdAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
  ...patch,
});

test('CF captcha proxy selection only allows inherit, direct and profile over HTTP/HTTPS', () => {
  assert.deepEqual([...CAPTCHA_PROXY_MODES], ['inherit', 'direct', 'profile']);
  assert.deepEqual([...CAPTCHA_PROXY_PROTOCOLS], ['http', 'https']);
});

test('filterCaptchaProxyProfiles hides SOCKS5 and disabled profiles', () => {
  const profiles = [
    profileFixture({ id: 'http-on', protocol: 'http', enabled: true }),
    profileFixture({ id: 'https-on', protocol: 'https', enabled: true }),
    profileFixture({ id: 'socks-on', protocol: 'socks5', enabled: true }),
    profileFixture({ id: 'http-off', protocol: 'http', enabled: false }),
  ];

  assert.deepEqual(
    filterCaptchaProxyProfiles(profiles).map((profile) => profile.id),
    ['http-on', 'https-on'],
  );
});

test('normalizeCaptchaProxySelection maps unsupported or missing modes to inherit', () => {
  assert.deepEqual(normalizeCaptchaProxySelection(null), { mode: 'inherit', proxyId: null });
  assert.deepEqual(normalizeCaptchaProxySelection(undefined), { mode: 'inherit', proxyId: null });
  assert.deepEqual(normalizeCaptchaProxySelection({ mode: 'system' }), {
    mode: 'inherit',
    proxyId: null,
  });
  assert.deepEqual(
    normalizeCaptchaProxySelection({ mode: 'direct', proxyId: 'stale' }),
    { mode: 'direct', proxyId: null },
  );
  assert.deepEqual(
    normalizeCaptchaProxySelection({ mode: 'profile', proxyId: 'proxy-1' }),
    { mode: 'profile', proxyId: 'proxy-1' },
  );
});

test('isCaptchaProxySelectionValid requires a currently available HTTP/HTTPS profile', () => {
  const availableProfiles = [{ id: 'http-on' }, { id: 'https-on' }];

  assert.equal(isCaptchaProxySelectionValid({ mode: 'inherit' }, availableProfiles), true);
  assert.equal(isCaptchaProxySelectionValid({ mode: 'direct' }, availableProfiles), true);
  assert.equal(isCaptchaProxySelectionValid({ mode: 'system' }, availableProfiles), false);

  assert.equal(
    isCaptchaProxySelectionValid({ mode: 'profile', proxyId: 'http-on' }, availableProfiles),
    true,
  );
  assert.equal(
    isCaptchaProxySelectionValid({ mode: 'profile', proxyId: ' https-on ' }, availableProfiles),
    true,
  );
  assert.equal(
    isCaptchaProxySelectionValid({ mode: 'profile', proxyId: 'socks-on' }, availableProfiles),
    false,
  );
  assert.equal(
    isCaptchaProxySelectionValid({ mode: 'profile', proxyId: 'gone' }, availableProfiles),
    false,
  );
  assert.equal(
    isCaptchaProxySelectionValid({ mode: 'profile', proxyId: '' }, availableProfiles),
    false,
  );
  assert.equal(isCaptchaProxySelectionValid({ mode: 'profile' }, availableProfiles), false);
  assert.equal(isCaptchaProxySelectionValid({ mode: 'profile', proxyId: 'http-on' }, []), false);
});

test('buildCaptchaProxyPatchSelection drops stale profile ids outside profile mode', () => {
  assert.deepEqual(buildCaptchaProxyPatchSelection({ mode: 'inherit' }), {
    mode: 'inherit',
    proxyId: null,
  });
  assert.deepEqual(buildCaptchaProxyPatchSelection({ mode: 'direct', proxyId: 'stale' }), {
    mode: 'direct',
    proxyId: null,
  });
  assert.deepEqual(buildCaptchaProxyPatchSelection({ mode: 'profile', proxyId: ' proxy-1 ' }), {
    mode: 'profile',
    proxyId: 'proxy-1',
  });
  assert.deepEqual(buildCaptchaProxyPatchSelection({ mode: 'profile', proxyId: null }), {
    mode: 'profile',
    proxyId: null,
  });
});
