import assert from 'node:assert/strict';
import test from 'node:test';

import type { ProxyProfile, ProxySelection } from '../../../../services/proxyPoolApi.ts';
import {
  encodeLoginProxyOverride,
  formatProxyAddress,
  formatProxySelectionBadge,
  parseProxyUrlInput,
  selectEnabledProxyProfiles,
  selectProxySelectionModes,
  type ProxySelectionBadgeLabels,
} from '../../../../features/settings/utils/proxyPoolHelpers.ts';

// Mirrors the real locale templates (`zh-CN.json` / `en-US.json`), which use
// i18next double-brace placeholders.
const badgeLabels: ProxySelectionBadgeLabels = {
  inherit: 'Follow channel',
  system: 'System proxy',
  direct: 'Direct',
  profile: '{{name}}',
  profileDisabled: '{{name}}（已停用）',
  profileMissing: 'Proxy unavailable',
};

// Legacy single-brace templates stay supported for backwards compatibility.
const legacyBadgeLabels: ProxySelectionBadgeLabels = {
  inherit: 'Follow channel',
  system: 'System proxy',
  direct: 'Direct',
  profile: 'Proxy: {name}',
  profileDisabled: 'Disabled: {name}',
  profileMissing: 'Missing: {id}',
};

const assertNoResidualBraces = (value: string) => {
  assert.ok(!/[{}]/.test(value), `unexpected residual braces in ${JSON.stringify(value)}`);
};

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

test('selectProxySelectionModes keeps canonical order and honors caller restrictions', () => {
  assert.deepEqual(selectProxySelectionModes(), ['inherit', 'system', 'direct', 'profile']);
  assert.deepEqual(
    selectProxySelectionModes(['profile', 'inherit', 'direct']),
    ['inherit', 'direct', 'profile'],
  );
  assert.deepEqual(selectProxySelectionModes(['inherit']), ['inherit']);
});

test('selectEnabledProxyProfiles filters disabled profiles and allowed protocols', () => {
  const profiles = [
    profileFixture({ id: 'http-on', protocol: 'http', enabled: true }),
    profileFixture({ id: 'https-on', protocol: 'https', enabled: true }),
    profileFixture({ id: 'socks-on', protocol: 'socks5', enabled: true }),
    profileFixture({ id: 'http-off', protocol: 'http', enabled: false }),
  ];

  assert.deepEqual(
    selectEnabledProxyProfiles(profiles).map((profile) => profile.id),
    ['http-on', 'https-on', 'socks-on'],
  );
  assert.deepEqual(
    selectEnabledProxyProfiles(profiles, ['http', 'https']).map((profile) => profile.id),
    ['http-on', 'https-on'],
  );
});

test('parseProxyUrlInput parses supported schemes and fills empty auth fields', () => {
  assert.deepEqual(parseProxyUrlInput('http://127.0.0.1:7890'), {
    protocol: 'http',
    host: '127.0.0.1',
    port: 7890,
    username: '',
    password: '',
  });
  assert.deepEqual(parseProxyUrlInput('  https://proxy.example.com:443  '), {
    protocol: 'https',
    host: 'proxy.example.com',
    port: 443,
    username: '',
    password: '',
  });
  assert.deepEqual(parseProxyUrlInput('socks5://[::1]:1080'), {
    protocol: 'socks5',
    host: '::1',
    port: 1080,
    username: '',
    password: '',
  });
  // `socks5h` is normalized to the stored `socks5` protocol.
  assert.deepEqual(parseProxyUrlInput('SOCKS5H://10.0.0.2:1080'), {
    protocol: 'socks5',
    host: '10.0.0.2',
    port: 1080,
    username: '',
    password: '',
  });
});

test('parseProxyUrlInput defaults protocol-less host:port input to http', () => {
  assert.deepEqual(parseProxyUrlInput('host.docker.internal:7890'), {
    protocol: 'http',
    host: 'host.docker.internal',
    port: 7890,
    username: '',
    password: '',
  });
  assert.deepEqual(parseProxyUrlInput('127.0.0.1:8080'), {
    protocol: 'http',
    host: '127.0.0.1',
    port: 8080,
    username: '',
    password: '',
  });
});

test('parseProxyUrlInput decodes credentials and ignores path/query/fragment', () => {
  assert.deepEqual(
    parseProxyUrlInput('http://alice:p%40ss%3A1@proxy.example.com:8080/api?x=1#top'),
    {
      protocol: 'http',
      host: 'proxy.example.com',
      port: 8080,
      username: 'alice',
      password: 'p@ss:1',
    },
  );
  assert.deepEqual(parseProxyUrlInput('socks5://alice@10.0.0.1:1080'), {
    protocol: 'socks5',
    host: '10.0.0.1',
    port: 1080,
    username: 'alice',
    password: '',
  });
  // A literal colon inside the password stays part of the password.
  assert.deepEqual(parseProxyUrlInput('http://user:pa:ss@[2001:db8::1]:3128'), {
    protocol: 'http',
    host: '2001:db8::1',
    port: 3128,
    username: 'user',
    password: 'pa:ss',
  });
  // Malformed percent escapes fall back to the raw text.
  assert.deepEqual(parseProxyUrlInput('http://user:%E0%A4%A@127.0.0.1:80'), {
    protocol: 'http',
    host: '127.0.0.1',
    port: 80,
    username: 'user',
    password: '%E0%A4%A',
  });
});

test('parseProxyUrlInput rejects malformed or unsupported input', () => {
  const invalidInputs = [
    '',
    '   ',
    'http://',
    'http://:7890',
    'ftp://127.0.0.1:21',
    'ws://127.0.0.1:7890',
    '127.0.0.1',
    ':7890',
    '127.0.0.1:0',
    '127.0.0.1:65536',
    '127.0.0.1:abc',
    '127.0.0.1:78901',
    '[::1]7890',
    '[::1:7890',
    '::1:7890',
    'host name:7890',
    'http://[::1]:',
  ];
  for (const raw of invalidInputs) {
    assert.equal(parseProxyUrlInput(raw), null, `expected null for ${JSON.stringify(raw)}`);
  }
});

test('formatProxyAddress wraps IPv6 literals in brackets and trims host whitespace', () => {
  assert.equal(formatProxyAddress({ host: '127.0.0.1', port: 7890 }), '127.0.0.1:7890');
  assert.equal(formatProxyAddress({ host: ' proxy.local ', port: 8080 }), 'proxy.local:8080');
  assert.equal(formatProxyAddress({ host: '::1', port: 1080 }), '[::1]:1080');
  assert.equal(formatProxyAddress({ host: '[2001:db8::1]', port: 3128 }), '[2001:db8::1]:3128');
});

test('encodeLoginProxyOverride maps selections to login command strings', () => {
  assert.equal(encodeLoginProxyOverride(undefined), null);
  assert.equal(encodeLoginProxyOverride(null), null);
  assert.equal(encodeLoginProxyOverride({ mode: 'inherit' }), null);
  assert.equal(encodeLoginProxyOverride({ mode: 'inherit', proxyId: 'proxy-1' }), null);
  assert.equal(encodeLoginProxyOverride({ mode: 'direct' }), 'direct');
  assert.equal(encodeLoginProxyOverride({ mode: 'system' }), 'system');
  assert.equal(encodeLoginProxyOverride({ mode: 'profile', proxyId: 'proxy-1' }), 'profile:proxy-1');
  assert.equal(
    encodeLoginProxyOverride({ mode: 'profile', proxyId: '  proxy-2  ' }),
    'profile:proxy-2',
  );
  assert.equal(encodeLoginProxyOverride({ mode: 'profile', proxyId: '' }), null);
  assert.equal(encodeLoginProxyOverride({ mode: 'profile', proxyId: '   ' }), null);
  assert.equal(encodeLoginProxyOverride({ mode: 'profile', proxyId: null }), null);
  assert.equal(encodeLoginProxyOverride({ mode: 'profile' }), null);
});

test('formatProxySelectionBadge formats non-profile selections and tolerate nullish values', () => {
  const profiles = [profileFixture()];
  assert.equal(formatProxySelectionBadge(null, profiles, badgeLabels), 'Follow channel');
  assert.equal(formatProxySelectionBadge(undefined, profiles, badgeLabels), 'Follow channel');
  assert.equal(
    formatProxySelectionBadge({ mode: 'inherit' }, profiles, badgeLabels),
    'Follow channel',
  );
  assert.equal(
    formatProxySelectionBadge({ mode: 'system' }, profiles, badgeLabels),
    'System proxy',
  );
  assert.equal(
    formatProxySelectionBadge({ mode: 'direct' }, profiles, badgeLabels),
    'Direct',
  );
});

test('formatProxySelectionBadge resolves profile names and handles deleted, disabled and unnamed profiles', () => {
  const profiles = [
    profileFixture({ id: 'proxy-1', name: '  Tokyo  ', enabled: true }),
    profileFixture({ id: 'proxy-2', name: 'Osaka', enabled: false }),
    profileFixture({ id: 'proxy-3', name: '   ', enabled: true }),
  ];

  const enabledBadge = formatProxySelectionBadge(
    { mode: 'profile', proxyId: 'proxy-1' },
    profiles,
    badgeLabels,
  );
  assert.equal(enabledBadge, 'Tokyo');
  assertNoResidualBraces(enabledBadge);

  const disabledBadge = formatProxySelectionBadge(
    { mode: 'profile', proxyId: 'proxy-2' },
    profiles,
    badgeLabels,
  );
  assert.equal(disabledBadge, 'Osaka（已停用）');
  assertNoResidualBraces(disabledBadge);

  // A profile without a display name falls back to its id.
  const unnamedBadge = formatProxySelectionBadge(
    { mode: 'profile', proxyId: 'proxy-3' },
    profiles,
    badgeLabels,
  );
  assert.equal(unnamedBadge, 'proxy-3');
  assertNoResidualBraces(unnamedBadge);

  // Deleted profile.
  assert.equal(
    formatProxySelectionBadge({ mode: 'profile', proxyId: 'gone' }, profiles, badgeLabels),
    'Proxy unavailable',
  );
  // Profile mode with a missing/empty id.
  assert.equal(
    formatProxySelectionBadge({ mode: 'profile', proxyId: null }, profiles, badgeLabels),
    'Proxy unavailable',
  );
  assert.equal(
    formatProxySelectionBadge({ mode: 'profile' } as ProxySelection, profiles, badgeLabels),
    'Proxy unavailable',
  );
  // Unknown modes degrade to the inherit label rather than crashing.
  assert.equal(
    formatProxySelectionBadge({ mode: 'unknown' as ProxySelection['mode'] }, profiles, badgeLabels),
    'Follow channel',
  );
});

test('formatProxySelectionBadge supports double-brace id templates', () => {
  const labels: ProxySelectionBadgeLabels = {
    ...badgeLabels,
    profileMissing: 'Missing: {{ id }}',
  };
  const badge = formatProxySelectionBadge({ mode: 'profile', proxyId: 'gone' }, [], labels);
  assert.equal(badge, 'Missing: gone');
  assertNoResidualBraces(badge);
});

test('formatProxySelectionBadge keeps legacy single-brace templates working', () => {
  const profiles = [
    profileFixture({ id: 'proxy-1', name: 'Tokyo', enabled: true }),
    profileFixture({ id: 'proxy-2', name: 'Osaka', enabled: false }),
  ];
  const cases: Array<[ProxySelection, string]> = [
    [{ mode: 'profile', proxyId: 'proxy-1' }, 'Proxy: Tokyo'],
    [{ mode: 'profile', proxyId: 'proxy-2' }, 'Disabled: Osaka'],
    [{ mode: 'profile', proxyId: 'gone' }, 'Missing: gone'],
  ];
  for (const [selection, expected] of cases) {
    const badge = formatProxySelectionBadge(selection, profiles, legacyBadgeLabels);
    assert.equal(badge, expected);
    assertNoResidualBraces(badge);
  }
});
