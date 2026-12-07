/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  formatAgentAccountTimestamp,
  getAgentOfficialAccountDetailFields,
} from '../../../../../features/coding/agent_cli/utils/agentOfficialAccountDetails.ts';
import type { AgentOfficialAccount } from '../../../../../services/pluginAgentsApi.ts';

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

test('a file-snapshot account publishes no optional metadata rows', () => {
  // Third-party plugin CLIs driven by `officialAccounts.storage.kind = "file"`
  // carry only an identity; the modal must not draw a screen of "-" rows.
  assert.deepEqual(
    getAgentOfficialAccountDetailFields(buildAccount()),
    [],
  );
});

test('blank metadata is omitted instead of rendering an empty row', () => {
  assert.deepEqual(
    getAgentOfficialAccountDetailFields(buildAccount({
      projectId: '   ',
      planType: '',
      limit5hText: ' ',
      limit5hResetAt: '',
      limitWeeklyText: null,
      limitWeeklyResetAt: undefined,
      tokenExpiresAt: '  ',
    })),
    [],
  );
});

test('Antigravity metadata renders every published field in order', () => {
  const account = buildAccount({
    projectId: 'project-123',
    planType: 'PRO',
    limit5hText: '80% remaining',
    limit5hResetAt: '1700000000',
    limitWeeklyText: '50% remaining',
    limitWeeklyResetAt: '2026-01-02T03:04:05.000Z',
    tokenExpiresAt: '1700003600',
  });

  const fields = getAgentOfficialAccountDetailFields(account);

  assert.deepEqual(
    fields.map((field) => field.key),
    [
      'projectId',
      'planType',
      'limit5h',
      'limit5hResetAt',
      'limitWeekly',
      'limitWeeklyResetAt',
      'tokenExpiresAt',
    ],
  );
  assert.equal(fields[0].value, 'project-123');
  assert.equal(fields[1].value, 'PRO');
  assert.equal(fields[2].value, '80% remaining');
  assert.equal(fields[3].value, new Date(1700000000 * 1000).toLocaleString());
  assert.equal(fields[4].value, '50% remaining');
  assert.equal(
    fields[5].value,
    new Date('2026-01-02T03:04:05.000Z').toLocaleString(),
  );
  assert.equal(fields[6].value, new Date(1700003600 * 1000).toLocaleString());
});

test('timestamp formatting accepts epoch seconds and keeps unparseable text', () => {
  assert.equal(
    formatAgentAccountTimestamp('1700000000'),
    new Date(1700000000 * 1000).toLocaleString(),
  );
  assert.equal(formatAgentAccountTimestamp('not-a-timestamp'), 'not-a-timestamp');
});

test('the last quota refresh time follows the existing fields', () => {
  const fields = getAgentOfficialAccountDetailFields(buildAccount({
    lastLimitsFetchedAt: '1700003600',
  }));

  assert.deepEqual(fields.map((field) => field.key), ['lastLimitsFetchedAt']);
  assert.equal(fields[0].value, new Date(1700003600 * 1000).toLocaleString());
});

test('structured quota buckets format the limit rows', () => {
  const fields = getAgentOfficialAccountDetailFields(buildAccount({
    quotaBuckets: [
      {
        id: 'gemini-5h',
        label: 'Gemini',
        family: 'gemini',
        window: '5h',
        remainingPercent: 80,
        resetAt: null,
      },
      {
        id: 'gemini-weekly',
        label: 'Gemini',
        family: 'gemini',
        window: 'weekly',
        remainingPercent: 50,
        resetAt: null,
      },
    ],
  }));

  assert.deepEqual(fields.map((field) => field.key), ['limit5h', 'limitWeekly']);
  assert.equal(fields[0].value, 'Gemini 80%');
  assert.equal(fields[1].value, 'Gemini 50%');
});
