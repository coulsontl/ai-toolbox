/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { groupAgentDiagnostics } from '../../../../../features/coding/agent_cli/utils/agentDiagnostics.ts';
import type {
  AgentDiagnosticNotice,
  AgentOfficialAccountsMode,
} from '../../../../../services/pluginAgentsApi.ts';

const buildNotice = (
  level: AgentDiagnosticNotice['level'],
  code: string,
): AgentDiagnosticNotice => ({
  level,
  code,
  title: code,
  message: code,
});

const diagnostics: AgentDiagnosticNotice[] = [
  buildNotice('info', 'gateway_mode_restart'),
  buildNotice('warning', 'google_login_conflict'),
  buildNotice('warning', 'env_override'),
  buildNotice('error', 'broken_config'),
];

test('none mode keeps the google login conflict with the other warnings', () => {
  const groups = groupAgentDiagnostics(diagnostics, 'none');

  assert.deepEqual(
    groups.warnings.map((notice) => notice.code),
    ['google_login_conflict', 'env_override'],
  );
  assert.deepEqual(
    groups.errors.map((notice) => notice.code),
    ['broken_config'],
  );
});

test('detect mode hides the google login conflict owned by the official-account card', () => {
  const groups = groupAgentDiagnostics(diagnostics, 'detect');

  assert.deepEqual(
    groups.warnings.map((notice) => notice.code),
    ['env_override'],
  );
  assert.deepEqual(
    groups.errors.map((notice) => notice.code),
    ['broken_config'],
  );
});

test('managed mode hides the google login conflict owned by the official-account card', () => {
  const groups = groupAgentDiagnostics(diagnostics, 'managed');

  assert.deepEqual(
    groups.warnings.map((notice) => notice.code),
    ['env_override'],
  );
  assert.deepEqual(
    groups.errors.map((notice) => notice.code),
    ['broken_config'],
  );
});

test('info diagnostics never reach the page-level groups', () => {
  for (const mode of ['none', 'detect', 'managed'] as AgentOfficialAccountsMode[]) {
    const groups = groupAgentDiagnostics(diagnostics, mode);
    assert.equal(groups.warnings.some((notice) => notice.level !== 'warning'), false);
    assert.equal(groups.errors.some((notice) => notice.level !== 'error'), false);
  }
});
