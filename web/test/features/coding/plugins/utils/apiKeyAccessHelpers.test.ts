/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  DEFAULT_MANUAL_BAN_DURATION_MINUTES,
  GATEWAY_BAN_LIMITS,
  MANUAL_BAN_DURATION_OPTIONS,
  PANEL_LOGIN_BAN_LIMITS,
  computeExpiryIsoFromPreset,
  deriveApiKeyModelOptions,
  formatBanRemainingDuration,
  formatIsoToLocalDateTimeInput,
  formatIsoToLocalDisplay,
  formatUnixSecondsToLocalDateTime,
  getApiKeyExpiryStatus,
  isManualBanDurationOption,
  isValidIntegerInRange,
  isValidIpAddress,
  isValidIpv4,
  isValidIpv6,
  manualBanDurationToPayload,
  normalizeAllowedModels,
  parseIntegerInRange,
  parseIntegerInput,
  parseLocalDateTimeInputToIso,
  splitBanRemainingDuration,
  validateManualBanIp,
  type BanDurationTranslate,
} from '../../../../../features/coding/plugins/utils/apiKeyAccessHelpers.ts';

const DAY_MS = 24 * 60 * 60 * 1000;
const NOW_ISO = '2026-01-10T08:00:00.000Z';
const NOW_MS = Date.parse(NOW_ISO);

test('computeExpiryIsoFromPreset adds the preset duration from a fixed clock', () => {
  assert.equal(computeExpiryIsoFromPreset('1d', NOW_MS), new Date(NOW_MS + DAY_MS).toISOString());
  assert.equal(computeExpiryIsoFromPreset('7d', NOW_MS), new Date(NOW_MS + 7 * DAY_MS).toISOString());
  assert.equal(computeExpiryIsoFromPreset('30d', NOW_MS), new Date(NOW_MS + 30 * DAY_MS).toISOString());
  assert.equal(computeExpiryIsoFromPreset('90d', NOW_MS), new Date(NOW_MS + 90 * DAY_MS).toISOString());
  assert.equal(computeExpiryIsoFromPreset('never', NOW_MS), '');
  assert.equal(computeExpiryIsoFromPreset('custom', NOW_MS), '');
});

test('local datetime input conversion round-trips and rejects invalid values', () => {
  const local = '2026-03-04T05:06';
  const iso = parseLocalDateTimeInputToIso(local);
  assert.equal(iso, new Date(2026, 2, 4, 5, 6, 0, 0).toISOString());
  assert.equal(formatIsoToLocalDateTimeInput(iso), local);
  assert.equal(formatIsoToLocalDisplay(iso), '2026-03-04 05:06');
  assert.equal(formatIsoToLocalDateTimeInput(null), '');
  assert.equal(formatIsoToLocalDateTimeInput('not-a-date'), '');
  assert.equal(parseLocalDateTimeInputToIso(''), '');
  assert.equal(parseLocalDateTimeInputToIso('2026-03-04 05:06'), '');
  assert.equal(parseLocalDateTimeInputToIso('2026-02-30T10:00'), '');
  assert.equal(parseLocalDateTimeInputToIso('2026-03-04T24:00'), '');
});

test('getApiKeyExpiryStatus classifies missing, active, expiring soon and expired keys', () => {
  assert.deepEqual(getApiKeyExpiryStatus(undefined, NOW_MS), { state: 'never' });
  assert.deepEqual(getApiKeyExpiryStatus(null, NOW_MS), { state: 'never' });
  assert.deepEqual(getApiKeyExpiryStatus('bad', NOW_MS), { state: 'never' });

  const expired = getApiKeyExpiryStatus('2026-01-10T07:59:59.000Z', NOW_MS);
  assert.equal(expired.state, 'expired');
  assert.equal(expired.remainingMs, 0);

  const exactlyDay = getApiKeyExpiryStatus(new Date(NOW_MS + DAY_MS).toISOString(), NOW_MS);
  assert.equal(exactlyDay.state, 'expiring_soon');
  assert.equal(exactlyDay.remainingMs, DAY_MS);

  const nearExpiry = getApiKeyExpiryStatus(new Date(NOW_MS + 60_000).toISOString(), NOW_MS);
  assert.equal(nearExpiry.state, 'expiring_soon');
  assert.equal(nearExpiry.remainingMs, 60_000);

  const active = getApiKeyExpiryStatus(new Date(NOW_MS + DAY_MS + 1).toISOString(), NOW_MS);
  assert.equal(active.state, 'active');
  assert.equal(active.remainingMs, DAY_MS + 1);
});

test('normalizeAllowedModels trims, drops blanks and de-duplicates case-insensitively', () => {
  assert.deepEqual(
    normalizeAllowedModels(['  gpt-4o ', '', 'GPT-4O', 'claude-*', 'claude-*', '   ']),
    ['gpt-4o', 'claude-*'],
  );
  assert.deepEqual(normalizeAllowedModels([]), []);
});

test('deriveApiKeyModelOptions merges routes and channel models without duplicates', () => {
  assert.deepEqual(
    deriveApiKeyModelOptions(
      ['model-router-a', 'gpt-4o'],
      [['gpt-4o', 'claude-sonnet-4'], ['GPT-4O', ' deepseek-chat ']],
    ),
    ['model-router-a', 'gpt-4o', 'claude-sonnet-4', 'deepseek-chat'],
  );
});

test('splitBanRemainingDuration rounds up and clamps invalid values', () => {
  assert.deepEqual(splitBanRemainingDuration(3661), {
    hours: 1,
    minutes: 1,
    seconds: 1,
    totalSeconds: 3661,
  });
  assert.deepEqual(splitBanRemainingDuration(1.2), {
    hours: 0,
    minutes: 0,
    seconds: 2,
    totalSeconds: 2,
  });
  assert.deepEqual(splitBanRemainingDuration(-5), {
    hours: 0,
    minutes: 0,
    seconds: 0,
    totalSeconds: 0,
  });
  assert.deepEqual(splitBanRemainingDuration(Number.NaN), {
    hours: 0,
    minutes: 0,
    seconds: 0,
    totalSeconds: 0,
  });
});

test('formatBanRemainingDuration formats with and without a translator', () => {
  const calls: Array<{ key: string; options?: Record<string, unknown> }> = [];
  const fakeT: BanDurationTranslate = (key, options) => {
    calls.push({ key, options });
    return `${key}:${JSON.stringify(options ?? {})}`;
  };

  assert.equal(formatBanRemainingDuration(0), 'Expired');
  assert.equal(formatBanRemainingDuration(42), '42s');
  assert.equal(formatBanRemainingDuration(90), '1m 30s');
  assert.equal(formatBanRemainingDuration(3660), '1h 1m');
  assert.equal(formatBanRemainingDuration(null), 'Permanent');
  assert.equal(formatBanRemainingDuration(undefined), 'Permanent');
  assert.equal(formatBanRemainingDuration(null, fakeT), 'plugins.apiKeys.ipBans.permanent:{}');

  formatBanRemainingDuration(0, fakeT);
  formatBanRemainingDuration(42, fakeT);
  formatBanRemainingDuration(90, fakeT);
  formatBanRemainingDuration(3660, fakeT);
  assert.deepEqual(calls, [
    { key: 'plugins.apiKeys.ipBans.permanent', options: undefined },
    { key: 'plugins.apiKeys.ipBans.expired', options: undefined },
    { key: 'plugins.apiKeys.ipBans.durationSeconds', options: { seconds: 42 } },
    { key: 'plugins.apiKeys.ipBans.durationMinutesSeconds', options: { minutes: 1, seconds: 30 } },
    { key: 'plugins.apiKeys.ipBans.durationHoursMinutes', options: { hours: 1, minutes: 1 } },
  ]);
});

test('manual ban duration options expose presets and map 0 to a permanent payload', () => {
  assert.deepEqual(MANUAL_BAN_DURATION_OPTIONS, [15, 60, 360, 1440, 10080, 0]);
  assert.equal(DEFAULT_MANUAL_BAN_DURATION_MINUTES, 60);
  assert.equal(isManualBanDurationOption(15), true);
  assert.equal(isManualBanDurationOption(0), true);
  assert.equal(isManualBanDurationOption(30), false);
  assert.equal(manualBanDurationToPayload(0), null);
  assert.equal(manualBanDurationToPayload(60), 60);
  assert.equal(manualBanDurationToPayload(10080), 10080);
});

test('IP validators accept IPv4, IPv6 and compressed forms and reject malformed values', () => {
  for (const valid of ['203.0.113.10', '127.0.0.1', '0.0.0.0', '255.255.255.255']) {
    assert.equal(isValidIpv4(valid), true, `expected IPv4 ${valid}`);
  }
  for (const invalid of ['256.1.1.1', '1.2.3', '1.2.3.4.5', '01.2.3.4', 'a.b.c.d', '']) {
    assert.equal(isValidIpv4(invalid), false, `expected invalid IPv4 ${invalid}`);
  }
  for (const valid of ['::1', '::', '2001:db8::1', 'fe80::', '1:2:3:4:5:6:7:8', '::ffff:192.168.1.1']) {
    assert.equal(isValidIpv6(valid), true, `expected IPv6 ${valid}`);
  }
  for (const invalid of ['1::2::3', '1:2:3:4:5:6:7', '1:2:3:4:5:6:7:8:9', ':::1', 'zzzz::1', '']) {
    assert.equal(isValidIpv6(invalid), false, `expected invalid IPv6 ${invalid}`);
  }
  assert.equal(isValidIpAddress(' 203.0.113.10 '), true);
  assert.equal(isValidIpAddress('::1'), true);
  assert.equal(isValidIpAddress('not-an-ip'), false);

  assert.equal(validateManualBanIp(''), 'required');
  assert.equal(validateManualBanIp('   '), 'required');
  assert.equal(validateManualBanIp('203.0.113.10'), null);
  assert.equal(validateManualBanIp('::1'), null);
  assert.equal(validateManualBanIp('999.1.1.1'), 'invalid');
});

test('integer parsing and range validation share backend limits', () => {
  assert.equal(parseIntegerInput(' 42 '), 42);
  assert.equal(parseIntegerInput('0'), 0);
  assert.equal(parseIntegerInput(''), null);
  assert.equal(parseIntegerInput('1.5'), null);
  assert.equal(parseIntegerInput('-1'), null);
  assert.equal(parseIntegerInput('abc'), null);

  assert.equal(isValidIntegerInRange(5, 1, 100), true);
  assert.equal(isValidIntegerInRange(1, 1, 100), true);
  assert.equal(isValidIntegerInRange(100, 1, 100), true);
  assert.equal(isValidIntegerInRange(101, 1, 100), false);
  assert.equal(isValidIntegerInRange(0, 1, 100), false);
  assert.equal(isValidIntegerInRange(1.5, 1, 100), false);
  assert.equal(isValidIntegerInRange(null, 1, 100), false);

  assert.equal(parseIntegerInRange('5', 1, 100), 5);
  assert.equal(parseIntegerInRange('0', 1, 100), null);
  assert.equal(parseIntegerInRange('', 1, 100), null);

  assert.deepEqual(PANEL_LOGIN_BAN_LIMITS, {
    failureThreshold: { min: 1, max: 100 },
    baseBanMinutes: { min: 1, max: 1440 },
  });
  assert.deepEqual(GATEWAY_BAN_LIMITS, {
    threshold: { min: 1, max: 10000 },
    windowSecs: { min: 10, max: 86400 },
    banMinutes: { min: 1, max: 43200 },
  });
});

test('formatUnixSecondsToLocalDateTime formats valid seconds and blanks invalid input', () => {
  const unixSeconds = new Date(2026, 4, 6, 7, 8, 9).getTime() / 1000;
  assert.equal(formatUnixSecondsToLocalDateTime(unixSeconds), '2026-05-06 07:08');
  assert.equal(formatUnixSecondsToLocalDateTime(0), '');
  assert.equal(formatUnixSecondsToLocalDateTime(-1), '');
  assert.equal(formatUnixSecondsToLocalDateTime(Number.NaN), '');
});
