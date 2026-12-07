/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { resolveEffectiveOfficialAccountQuota } from '../../../../../features/coding/agent_cli/utils/agentOfficialAccountQuota.ts';
import type {
  AgentOfficialAccount,
  AgentOfficialQuotaBucket,
} from '../../../../../services/pluginAgentsApi.ts';

const NOW_MS = Date.parse('2026-06-01T12:00:00.000Z');
const PAST = '2026-06-01T11:00:00.000Z';
const FUTURE = '2026-06-03T12:00:00.000Z';

const buildAccount = (
  overrides: Partial<AgentOfficialAccount> = {},
): AgentOfficialAccount => ({
  id: 'account-1',
  name: 'Account 1',
  isApplied: false,
  isVirtual: false,
  canRefresh: true,
  canLogin: true,
  ...overrides,
});

const buildBucket = (
  overrides: Partial<AgentOfficialQuotaBucket> = {},
): AgentOfficialQuotaBucket => ({
  id: 'gemini-5h',
  label: 'Gemini',
  family: 'gemini',
  window: '5h',
  remainingPercent: 0,
  resetAt: null,
  ...overrides,
});

test('an account without any quota publishes nothing', () => {
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount(), NOW_MS);

  assert.equal(quota.limit5hDisplay, undefined);
  assert.equal(quota.limitWeeklyDisplay, undefined);
  assert.equal(quota.hasLocallyRestored5h, false);
  assert.equal(quota.hasLocallyRestoredWeekly, false);
});

test('a passed 5h reset restores the window when the weekly cap is not exhausted', () => {
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount({
    quotaBuckets: [
      buildBucket({ remainingPercent: 0, resetAt: PAST }),
      buildBucket({
        id: 'gemini-weekly',
        window: 'weekly',
        remainingPercent: 50,
        resetAt: FUTURE,
      }),
    ],
  }), NOW_MS);

  assert.equal(quota.limit5hDisplay, 'Gemini 100%');
  assert.equal(quota.limitWeeklyDisplay, 'Gemini 50%');
  assert.equal(quota.hasLocallyRestored5h, true);
  assert.equal(quota.hasLocallyRestoredWeekly, false);
});

test('an active exhausted weekly cap keeps the 5h window at 0% after its reset', () => {
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount({
    quotaBuckets: [
      buildBucket({ remainingPercent: 0, resetAt: PAST }),
      buildBucket({
        id: 'gemini-weekly',
        window: 'weekly',
        remainingPercent: 0,
        resetAt: FUTURE,
      }),
    ],
  }), NOW_MS);

  assert.equal(quota.limit5hDisplay, 'Gemini 0%');
  assert.equal(quota.limitWeeklyDisplay, 'Gemini 0%');
  assert.equal(quota.hasLocallyRestored5h, false);
  assert.equal(quota.hasLocallyRestoredWeekly, false);
});

test('a passed weekly reset restores both the weekly and the blocked 5h window', () => {
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount({
    quotaBuckets: [
      buildBucket({ remainingPercent: 0, resetAt: PAST }),
      buildBucket({
        id: 'gemini-weekly',
        window: 'weekly',
        remainingPercent: 0,
        resetAt: PAST,
      }),
    ],
  }), NOW_MS);

  assert.equal(quota.limit5hDisplay, 'Gemini 100%');
  assert.equal(quota.limitWeeklyDisplay, 'Gemini 100%');
  assert.equal(quota.hasLocallyRestored5h, true);
  assert.equal(quota.hasLocallyRestoredWeekly, true);
});

test('a weekly reset unblocks a 0% 5h bucket that has no reset timestamp of its own', () => {
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount({
    quotaBuckets: [
      buildBucket({ remainingPercent: 0, resetAt: null }),
      buildBucket({
        id: 'gemini-weekly',
        window: 'weekly',
        remainingPercent: 0,
        resetAt: PAST,
      }),
    ],
  }), NOW_MS);

  assert.equal(quota.limit5hDisplay, 'Gemini 100%');
  assert.equal(quota.hasLocallyRestored5h, true);
});

test('the weekly cap only blocks its own family', () => {
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount({
    quotaBuckets: [
      buildBucket({ id: 'gemini-5h', family: 'gemini', remainingPercent: 0, resetAt: PAST }),
      buildBucket({
        id: 'gemini-weekly',
        family: 'gemini',
        window: 'weekly',
        remainingPercent: 0,
        resetAt: FUTURE,
      }),
      buildBucket({
        id: 'claude-5h',
        label: 'Claude',
        family: 'claude',
        remainingPercent: 0,
        resetAt: PAST,
      }),
      buildBucket({
        id: 'claude-weekly',
        label: 'Claude',
        family: 'claude',
        window: 'weekly',
        remainingPercent: 50,
        resetAt: FUTURE,
      }),
    ],
  }), NOW_MS);

  assert.equal(quota.limit5hDisplay, 'Gemini 0% · Claude 100%');
  assert.equal(quota.limitWeeklyDisplay, 'Gemini 0% · Claude 50%');
  assert.equal(quota.hasLocallyRestored5h, true);
  assert.equal(quota.hasLocallyRestoredWeekly, false);
});

test('epoch-second reset timestamps are understood', () => {
  const pastSeconds = String(Math.floor(Date.parse(PAST) / 1000));
  const futureSeconds = String(Math.floor(Date.parse(FUTURE) / 1000));
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount({
    quotaBuckets: [
      buildBucket({ remainingPercent: 0, resetAt: pastSeconds }),
      buildBucket({
        id: 'gemini-weekly',
        window: 'weekly',
        remainingPercent: 40,
        resetAt: futureSeconds,
      }),
    ],
  }), NOW_MS);

  assert.equal(quota.limit5hDisplay, 'Gemini 100%');
  assert.equal(quota.hasLocallyRestored5h, true);
});

test('legacy fields: an expired 5h reset is restored when weekly is not exhausted', () => {
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount({
    limit5hText: 'Gemini 0% · Claude 100%',
    limit5hResetAt: String(Math.floor(Date.parse(PAST) / 1000)),
    limitWeeklyText: 'Gemini 50%',
    limitWeeklyResetAt: String(Math.floor(Date.parse(FUTURE) / 1000)),
  }), NOW_MS);

  assert.equal(quota.limit5hDisplay, '100%');
  assert.equal(quota.limitWeeklyDisplay, 'Gemini 50%');
  assert.equal(quota.hasLocallyRestored5h, true);
  assert.equal(quota.hasLocallyRestoredWeekly, false);
});

test('legacy fields: an unexpired 0% weekly cap blocks the expired 5h window', () => {
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount({
    limit5hText: 'Gemini 0%',
    limit5hResetAt: String(Math.floor(Date.parse(PAST) / 1000)),
    limitWeeklyText: 'Gemini 0%',
    limitWeeklyResetAt: String(Math.floor(Date.parse(FUTURE) / 1000)),
  }), NOW_MS);

  assert.equal(quota.limit5hDisplay, 'Gemini 0%');
  assert.equal(quota.limitWeeklyDisplay, 'Gemini 0%');
  assert.equal(quota.hasLocallyRestored5h, false);
  assert.equal(quota.hasLocallyRestoredWeekly, false);
});

test('legacy fields: an expired weekly reset restores both windows', () => {
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount({
    limit5hText: 'Gemini 0%',
    limit5hResetAt: String(Math.floor(Date.parse(PAST) / 1000)),
    limitWeeklyText: 'Gemini 0%',
    limitWeeklyResetAt: String(Math.floor(Date.parse(PAST) / 1000)),
  }), NOW_MS);

  assert.equal(quota.limit5hDisplay, '100%');
  assert.equal(quota.limitWeeklyDisplay, '100%');
  assert.equal(quota.hasLocallyRestored5h, true);
  assert.equal(quota.hasLocallyRestoredWeekly, true);
});

test('legacy fields without a passed reset keep their original text', () => {
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount({
    limit5hText: 'Gemini 80%',
    limitWeeklyText: 'Gemini 50%',
  }), NOW_MS);

  assert.equal(quota.limit5hDisplay, 'Gemini 80%');
  assert.equal(quota.limitWeeklyDisplay, 'Gemini 50%');
  assert.equal(quota.hasLocallyRestored5h, false);
  assert.equal(quota.hasLocallyRestoredWeekly, false);
});

test('epoch-zero timestamps and already-full buckets are never marked as locally restored', () => {
  const quota = resolveEffectiveOfficialAccountQuota(buildAccount({
    quotaBuckets: [
      buildBucket({
        id: 'gemini-5h',
        label: 'Gemini',
        family: 'gemini',
        window: '5h',
        remainingPercent: 55,
        resetAt: FUTURE,
      }),
      buildBucket({
        id: '3p-5h',
        label: 'Claude',
        family: 'claude',
        window: '5h',
        remainingPercent: 100,
        resetAt: '1970-01-01T00:00:00Z',
      }),
      buildBucket({
        id: 'gemini-weekly',
        label: 'Gemini',
        family: 'gemini',
        window: 'weekly',
        remainingPercent: 100,
        resetAt: PAST,
      }),
    ],
  }), NOW_MS);

  assert.equal(quota.limit5hDisplay, 'Gemini 55% · Claude 100%');
  assert.equal(quota.limitWeeklyDisplay, 'Gemini 100%');
  assert.equal(quota.hasLocallyRestored5h, false);
  assert.equal(quota.hasLocallyRestoredWeekly, false);
});
