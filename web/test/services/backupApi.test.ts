import assert from 'node:assert/strict';
import test from 'node:test';

import { parsePluginConflictError } from '../../services/backupApi.ts';

const conflictPayload = {
  type: 'pluginConflict',
  message: 'Local plugin content is newer than the backup',
  suggestion: 'settings.backupSettings.pluginConflict.noticeTitle',
  sessionToken: 'restore-session-1',
  conflicts: [
    {
      kind: 'local_plugin',
      id: 'local-1',
      name: 'Local echo plugin',
      sourceType: 'local',
      localVersion: '1.2.0',
      backupVersion: '1.1.0',
      localModifiedMs: 1_700_000_000_000,
      backupModifiedMs: 1_600_000_000_000,
      targetPath: '~/.ai-toolbox/plugins/local-echo',
    },
    {
      kind: 'plugin_auth',
      id: 'auth-1',
      name: 'Account credentials',
      sourceType: 'data',
    },
  ],
};

test('plugin conflict payload is parsed with its session token and conflicts', () => {
  const parsed = parsePluginConflictError(JSON.stringify(conflictPayload));

  assert.ok(parsed);
  assert.equal(parsed.sessionToken, 'restore-session-1');
  assert.equal(parsed.conflicts.length, 2);
  assert.equal(parsed.conflicts[0].kind, 'local_plugin');
  assert.equal(parsed.conflicts[0].targetPath, '~/.ai-toolbox/plugins/local-echo');
  assert.equal(parsed.conflicts[1].kind, 'plugin_auth');
});

test('plugin conflict parsing accepts an object payload and drops malformed entries', () => {
  const parsed = parsePluginConflictError({
    ...conflictPayload,
    conflicts: [conflictPayload.conflicts[0], { id: 'missing-kind' }, 'not-an-object'],
  });

  assert.ok(parsed);
  assert.equal(parsed.conflicts.length, 1);
  assert.equal(parsed.conflicts[0].id, 'local-1');
});

test('non-conflict restore errors are left to the existing handlers', () => {
  assert.equal(
    parsePluginConflictError(JSON.stringify({ type: 'passwordRequired', suggestion: 'x' })),
    null,
  );
  assert.equal(parsePluginConflictError('plain text error'), null);
});

test('a conflict payload without a resumable session token is a generic failure', () => {
  assert.equal(
    parsePluginConflictError(JSON.stringify({ ...conflictPayload, sessionToken: '' })),
    null,
  );
  assert.equal(
    parsePluginConflictError(JSON.stringify({ ...conflictPayload, sessionToken: undefined })),
    null,
  );
});
