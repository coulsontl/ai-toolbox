/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { buildAgentOfficialAccountRows } from '../../../../../features/coding/agent_cli/utils/agentOfficialAccountRows.ts';
import type { AgentOfficialAccount } from '../../../../../services/pluginAgentsApi.ts';

const translate = (key: string) => key;

const buildAccount = (
  overrides: Partial<AgentOfficialAccount> = {},
): AgentOfficialAccount => ({
  id: 'account-1',
  name: 'Account 1',
  isApplied: false,
  isVirtual: false,
  canRefresh: false,
  canLogin: false,
  ...overrides,
});

test('the virtual login row uses the generic local wording', () => {
  const [row] = buildAgentOfficialAccountRows(
    [buildAccount({ isVirtual: true, canRefresh: true })],
    translate,
  );

  assert.equal(row.label, 'agentCli.officialAccounts.local');
  assert.equal(row.kindTag, 'agentCli.officialAccounts.localTag');
  assert.equal(row.canSave, true);
  assert.equal(row.canRefresh, true);
});

test('an email account labels with the email and has no kind tag', () => {
  const [row] = buildAgentOfficialAccountRows(
    [buildAccount({ email: 'user@example.com' })],
    translate,
  );

  assert.equal(row.label, 'user@example.com');
  assert.equal(row.kindTag, undefined);
  assert.equal(row.canSave, false);
});

test('plan tiers map to tag colors', () => {
  const rows = buildAgentOfficialAccountRows([
    buildAccount({ id: 'ultra', planType: 'Ultra' }),
    buildAccount({ id: 'pro', planType: ' Pro ' }),
    buildAccount({ id: 'free', planType: 'Free' }),
    buildAccount({ id: 'none', planType: '  ' }),
  ], translate);

  assert.deepEqual(rows[0].planTag, { label: 'Ultra', color: 'purple' });
  assert.deepEqual(rows[1].planTag, { label: 'Pro', color: 'blue' });
  assert.deepEqual(rows[2].planTag, { label: 'Free' });
  assert.equal(rows[3].planTag, undefined);
});

test('quota lines prefer 5h + weekly, then the short label only without a 5h quota', () => {
  const rows = buildAgentOfficialAccountRows([
    buildAccount({ id: 'both', limit5hText: '80%', limitWeeklyText: '50%' }),
    buildAccount({
      id: 'weekly-missing',
      limit5hText: '80%',
      limitWeeklyText: '',
      limitShortLabel: '~2h',
    }),
    buildAccount({
      id: 'empty',
      limit5hText: '',
      limitWeeklyText: '',
      limitShortLabel: '~2h',
    }),
  ], translate);

  assert.deepEqual(rows[0].metaLines, ['5h: 80%', 'Weekly: 50%']);
  assert.deepEqual(rows[1].metaLines, ['5h: 80%']);
  assert.deepEqual(rows[2].metaLines, ['~2h']);
});

test('runtime state and last error pass through unchanged', () => {
  const [row] = buildAgentOfficialAccountRows(
    [buildAccount({ isApplied: true, lastError: 'refresh failed' })],
    translate,
  );

  assert.equal(row.isApplied, true);
  assert.equal(row.lastError, 'refresh failed');
});

test('a note is the first meta line and keeps the email as the label', () => {
  const [row] = buildAgentOfficialAccountRows(
    [buildAccount({ email: 'user@example.com', note: '  备用号  ' })],
    translate,
  );

  assert.equal(row.label, 'user@example.com');
  assert.deepEqual(row.metaLines, ['agentCli.officialAccounts.note: 备用号']);
});

test('an expired window adds the estimated-reset suffix', () => {
  const [row] = buildAgentOfficialAccountRows([
    buildAccount({
      quotaBuckets: [
        {
          id: 'gemini-5h',
          label: 'Gemini',
          family: 'gemini',
          window: '5h',
          remainingPercent: 0,
          resetAt: '2020-01-01T00:00:00.000Z',
        },
        {
          id: 'gemini-weekly',
          label: 'Gemini',
          family: 'gemini',
          window: 'weekly',
          remainingPercent: 50,
          resetAt: '2099-01-01T00:00:00.000Z',
        },
      ],
    }),
  ], translate);

  assert.deepEqual(row.metaLines, [
    '5h: Gemini 100% (agentCli.officialAccounts.estimatedReset)',
    'Weekly: Gemini 50%',
  ]);
});
